//! Taking exceptions: frames and the stacked PC.

use super::ea::Ea;
use super::exceptions::{
    write_format8_frame, write_frame_32_bit, write_group0_frame, write_group12_frame,
    write_interrupt_frame, write_short_frame, Exception, Trapped,
};
use super::sr::StatusRegister;
use super::{Cpu, CpuHalt, CpuVariant, FpuVariant, Model};
use crate::bus::{Bus, BusError, BusErrorKind, FunctionCode};
impl<M: Model> Cpu<M> {
    /// Take `exception`. A bus or address error on the way to its handler is
    /// taken in its place, unless it was one of those itself.
    pub(super) fn raise_exception(
        &mut self,
        bus: &mut impl Bus,
        exception: Exception,
    ) -> Result<(), CpuHalt> {
        let result = self.try_exception(bus, exception, None).or_else(|kind| {
            if exception.uses_group0_frame() {
                return Err(kind);
            }
            self.try_exception(bus, Exception::from_bus_error(kind), Some(exception))
        });
        result.map_err(|_| {
            self.halted = true;
            self.attention = true;
            CpuHalt::DoubleFault
        })
    }

    /// Take `exception`, which came up while `interrupted` was being taken if
    /// there is one. Fails with the kind of the access that failed, which is in
    /// `self.fault`.
    pub(super) fn try_exception(
        &mut self,
        bus: &mut impl Bus,
        exception: Exception,
        interrupted: Option<Exception>,
    ) -> Result<(), BusErrorKind> {
        let old_sr = self.registers.sr.bits();
        let old_pc = self.registers.pc;
        let vector = match exception {
            // The 68000 acknowledges an interrupt with part of its frame written.
            Exception::Interrupt { .. } if self.is_68000() => 0,
            // A bus that returns a vector overrides autovectoring.
            Exception::Interrupt { level } => bus.interrupt_ack(level).unwrap_or(24 + level),
            _ => exception.vector(),
        };
        self.fault.not_instruction =
            interrupted.is_some_and(|interrupted| !interrupted.completes_instruction());
        let stacked_pc = match exception {
            // These frames point at the instruction itself. A Mac trap
            // dispatcher reads the trap word through the stacked A-line PC, and
            // an FPU emulator reads the instruction through the F-line one.
            Exception::FpuTrap { .. }
            | Exception::FormatError
            | Exception::LineA
            | Exception::LineF => self.instruction_pc,
            // The 68000 vectors have the divide's own address here; the manual
            // gives the 68020 the next instruction's.
            Exception::ZeroDivide if self.is_68000() => self.instruction_pc,
            Exception::BusError | Exception::AddressError if self.is_32_bit() => {
                self.instruction_pc
            }
            Exception::BusError | Exception::AddressError => match interrupted {
                // The address the vector came from.
                Some(_) if self.fault.instruction => self.vector_address,
                Some(_) => old_pc,
                None => {
                    if self.current_ir & 0xF1C0 == 0x3100 && !self.fault.read && self.exact() {
                        // A MOVE.W to -(An) ends with its write, and the next
                        // instruction has taken its place by then.
                        self.fault.instruction_register = self.prefetch.ir;
                    }
                    self.faulted_pc(old_pc)
                }
            },
            _ => old_pc,
        };

        self.registers.enter_supervisor();
        self.now.locked = false;
        let prefetches = match exception {
            Exception::Trapv => true,
            Exception::Chk => !self.is_68000(),
            _ => false,
        };
        if prefetches {
            self.prefetch_during_internal(bus)?;
        }
        if !self.is_32_bit() {
            // What passes before the first word is stacked; it varies by
            // exception class.
            let delay = match exception {
                Exception::AddressError if self.is_68000() => 12,
                Exception::BusError if self.is_68000() => 8,
                Exception::Interrupt { .. } if self.is_68000() => 6,
                Exception::Interrupt { .. } => 12,
                Exception::ZeroDivide | Exception::Trapv => 0,
                _ => 4,
            };
            self.idle(bus, delay);
        }
        let sp = self.registers.a[7];
        let vector = self
            .write_frame(bus, exception, vector, old_sr, stacked_pc)
            .map_err(|error| {
                let address = error.address.unwrap_or(sp);
                self.record_fault(address, false, FunctionCode::SUPERVISOR_DATA, 2);
                error.kind
            })?;
        if !self.is_32_bit() {
            // Four clocks for each word of the frame.
            self.charge(sp.wrapping_sub(self.registers.a[7]) * 2);
        }

        let mut sr = self.registers.sr;
        sr.clear_trace();
        if let Exception::Interrupt { level } = exception {
            sr.set_interrupt_mask(level);
            if sr.master() {
                // The handler runs on the interrupt stack, above a frame whose
                // SR sends its RTE back to the one on the master stack.
                sr = StatusRegister::from_bits(sr.bits() & !StatusRegister::M);
                self.registers.set_sr(sr);
                let sp = self.registers.a[7];
                let old_sr = old_sr | StatusRegister::S;
                let written = match self.mmu_kind() {
                    Some(_) => {
                        let bus = &mut self.paged_bus(bus);
                        write_short_frame(bus, sp, old_sr, stacked_pc, vector, true)
                    }
                    None => write_short_frame(bus, sp, old_sr, stacked_pc, vector, true),
                };
                self.registers.a[7] = written.map_err(|error| {
                    let address = error.address.unwrap_or(sp);
                    self.record_fault(address, false, FunctionCode::SUPERVISOR_DATA, 2);
                    error.kind
                })?;
            }
        }
        self.registers.sr = sr;

        let base = if self.is_68000() { 0 } else { self.control.vbr };
        self.vector_address = base.wrapping_add(u32::from(vector) << 2);
        self.registers.pc = self.read32(bus, FunctionCode::SUPERVISOR_DATA, self.vector_address)?;
        self.prefetch.clear();
        self.prefetch_next = self.registers.pc;
        self.extension_pending = false;
        if self.is_32_bit() {
            self.charge(34);
        } else {
            self.charge(8);
        }
        if self.registers.pc & 1 != 0 {
            let target = self.registers.pc;
            self.record_odd_target(target);
            return Err(BusErrorKind::Address);
        }
        if self.exact() {
            self.prefetch_handler(bus)?;
        } else if self.pipelined() {
            self.finish_exception(bus, exception, old_sr & StatusRegister::M != 0);
        } else if !self.is_32_bit() {
            // The same time, less that of a word which this model has charged
            // for already if it fetched an opcode in this step: the handler's
            // second word is fetched when it is run.
            let after_opcode = !matches!(
                exception,
                Exception::Interrupt { .. } | Exception::Trace | Exception::Trapv
            );
            self.charge(if after_opcode { 6 } else { 10 });
        }
        Ok(())
    }

    /// Write the frame for `exception` on the active stack, and return its
    /// vector: the same, but for an interrupt that the bus had yet to answer.
    pub(super) fn write_frame(
        &mut self,
        bus: &mut impl Bus,
        exception: Exception,
        vector: u8,
        old_sr: u16,
        stacked_pc: u32,
    ) -> Result<u8, BusError> {
        let sp = self.registers.a[7];
        let faulted = exception.uses_group0_frame();
        let fault = self.fault;
        self.registers.a[7] = match (self.variant(), exception) {
            (CpuVariant::Mc68000, _) if sp & 1 != 0 => {
                return Err(BusError::address(sp.wrapping_sub(2)));
            }
            (CpuVariant::Mc68000, _) if faulted => {
                write_group0_frame(bus, sp, old_sr, stacked_pc, fault)?
            }
            (CpuVariant::Mc68000, Exception::Interrupt { level }) => {
                let mut acknowledged = 0;
                let sp = write_interrupt_frame(bus, sp, old_sr, stacked_pc, |bus| {
                    acknowledged = bus.interrupt_ack(level).unwrap_or(24 + level);
                    // The acknowledge cycle, and as long again.
                    self.idle(bus, 8);
                })?;
                self.registers.a[7] = sp;
                return Ok(acknowledged);
            }
            (CpuVariant::Mc68000, _) => write_group12_frame(bus, sp, old_sr, stacked_pc)?,
            (CpuVariant::Mc68010, _) if faulted => {
                write_format8_frame(bus, sp, old_sr, stacked_pc, vector, fault)?
            }
            (CpuVariant::Mc68010, _) => {
                write_short_frame(bus, sp, old_sr, stacked_pc, vector, false)?
            }
            (variant, _) => {
                let trapped = Trapped {
                    variant,
                    no_fpu: self.config.fpu == FpuVariant::None,
                    exception,
                    vector,
                    sr: old_sr,
                    pc: stacked_pc,
                    instruction: self.instruction_pc,
                    fault,
                };
                match self.mmu_kind() {
                    Some(_) => write_frame_32_bit(&mut self.paged_bus(bus), sp, trapped)?,
                    None => write_frame_32_bit(bus, sp, trapped)?,
                }
            }
        };
        Ok(vector)
    }

    /// The error of the access that has just failed.
    pub(super) fn access_error(&self, kind: BusErrorKind) -> BusError {
        BusError {
            kind,
            address: Some(self.fault.address),
        }
    }

    /// The PC that a 68000 or 68010 stacks when an access of the current
    /// instruction fails, with the PC at `pc`.
    ///
    /// It is the address of the word that the prefetch had got to. The manual
    /// promises only that it is "in the vicinity of the instruction".
    #[cold]
    pub(super) fn faulted_pc(&self, pc: u32) -> u32 {
        let start = self.instruction_pc;
        if self.fault.instruction {
            return self.faulted_fetch_pc(pc);
        }
        let opcode = self.current_ir;
        let mode = |field: u16| match field & 0x3F {
            0x3C => None,
            field => Ea::decode((field >> 3) as u8, (field & 7) as u8),
        };
        let source = mode(opcode);
        let line = opcode >> 12;
        if matches!(line, 1..=3) && !self.fault.read {
            return match mode((opcode >> 3) & 0x38 | (opcode >> 9) & 7) {
                Some(Ea::AbsL) if self.now.source_was_memory => pc.wrapping_sub(2),
                Some(Ea::AbsL | Ea::AbsW | Ea::Disp16(_) | Ea::Index(_)) => pc,
                _ => pc.wrapping_add(2),
            };
        }
        let movem = opcode & 0xFB80 == 0x4880;
        if movem && matches!(source, Some(Ea::Index(_) | Ea::PcIndex)) && self.is_68000() {
            return start.wrapping_add(4);
        }
        let two_predecrements = matches!(line, 0x9 | 0xD) && opcode & 0x0138 == 0x0108;
        let compare_memory = opcode & 0xF138 == 0xB108;
        // LINK, UNLK, and PEA unless its operand is absolute.
        let stack = matches!(opcode & 0xFFF8, 0x4E50 | 0x4E58)
            || opcode & 0xFFC0 == 0x4840 && !matches!(source, Some(Ea::AbsW | Ea::AbsL));
        if opcode & 0xFF00 == 0x6100 {
            return start.wrapping_add(2);
        }
        if opcode & 0xFF80 == 0x4E80 {
            return pc;
        }
        if movem || two_predecrements || compare_memory || stack {
            return pc.wrapping_add(2);
        }
        let long = match line {
            0x2 => true,
            0x3 => false,
            // CHK.W
            0x4 if opcode & 0x01C0 == 0x0180 => false,
            0x8 | 0xC if opcode & 0xC0 == 0xC0 => false,
            0x9 | 0xB | 0xD if opcode & 0xC0 == 0xC0 => opcode & 0x0100 != 0,
            _ => opcode & 0xC0 == 0x80,
        };
        match source {
            Some(Ea::Disp16(_) | Ea::Index(_) | Ea::PcDisp16 | Ea::PcIndex) => pc.wrapping_sub(2),
            Some(Ea::PreDec(_)) if !long && self.is_68000() => pc.wrapping_add(2),
            _ => pc,
        }
    }

    /// [`Cpu::faulted_pc`] for an instruction fetch.
    pub(super) fn faulted_fetch_pc(&self, pc: u32) -> u32 {
        let start = self.instruction_pc;
        if pc == start {
            // It was the instruction's own first word.
            return pc;
        }
        match self.current_ir {
            // BSR has loaded the PC already; JSR still has the address it will
            // push.
            0x6100..=0x61FF => pc,
            opcode @ 0x4E80..=0x4EBF => match Ea::decode((opcode >> 3) as u8 & 7, opcode as u8 & 7)
            {
                Some(Ea::Indirect(_)) => start.wrapping_add(2),
                Some(Ea::AbsL) => start.wrapping_add(6),
                _ => start.wrapping_add(4),
            },
            _ if self.now.flow_changed => start.wrapping_add(2),
            // The next word of the instruction stream.
            _ => self.fault.address.wrapping_sub(2),
        }
    }
}
