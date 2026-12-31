//! Control-flow instructions: branches, jumps, subroutine calls, traps and
//! the `LINK`/`UNLK` frame helpers.

use crate::bus::Bus;

use super::ea::{Ea, EaTarget};
use super::exceptions::Exception;
use super::registers::Registers;
use super::sr::Ccr;
use super::{Cpu, ExecError, FpuVariant, Model, Size};

/// Evaluate a 68000 condition code.
#[inline]
pub(super) fn condition(code: u8, ccr: Ccr) -> bool {
    match code & 0x0F {
        0x0 => true,                             // T
        0x1 => false,                            // F
        0x2 => !ccr.c() && !ccr.z(),             // HI
        0x3 => ccr.c() || ccr.z(),               // LS
        0x4 => !ccr.c(),                         // CC
        0x5 => ccr.c(),                          // CS
        0x6 => !ccr.z(),                         // NE
        0x7 => ccr.z(),                          // EQ
        0x8 => !ccr.v(),                         // VC
        0x9 => ccr.v(),                          // VS
        0xA => !ccr.n(),                         // PL
        0xB => ccr.n(),                          // MI
        0xC => ccr.n() == ccr.v(),               // GE
        0xD => ccr.n() != ccr.v(),               // LT
        0xE => !ccr.z() && (ccr.n() == ccr.v()), // GT
        _ => ccr.z() || (ccr.n() != ccr.v()),    // LE
    }
}

impl<M: Model> Cpu<M> {
    /// `Bcc`, `BRA` and `BSR`.
    #[inline(never)]
    pub(super) fn execute_branch(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        let code = ((opcode >> 8) & 0x0F) as u8;
        let base = self.registers.pc;
        let displacement = (opcode & 0x00FF) as u8 as i8;
        if displacement == -1 && self.is_32_bit() {
            // $FF selects a 32-bit displacement; before the 68020 it is -1.
            let target = base.wrapping_add(self.fetch_long(bus)?);
            return self.branch_target(bus, code, self.registers.pc, target);
        }
        if displacement != 0 {
            let target = base.wrapping_add(displacement as i32 as u32);
            return self.branch_target(bus, code, base, target);
        }

        let word = self.fetch_word(bus)?;
        let target = base.wrapping_add(word as i16 as i32 as u32);
        self.branch_target(bus, code, self.registers.pc, target)
    }

    #[inline]
    fn branch_target(
        &mut self,
        bus: &mut impl Bus,
        code: u8,
        return_address: u32,
        target: u32,
    ) -> Result<(), ExecError> {
        if code == 1 {
            self.check_target(target)?;
            // BSR: the branch delay precedes the return-address push.
            self.idle(bus, 2);
            self.push_long(bus, return_address)?;
            self.registers.pc = target;
            self.restart_prefetch_discard(bus, 0)?;
            Ok(())
        } else if condition(code, self.registers.sr.ccr()) {
            self.check_target(target)?;
            self.registers.pc = target;
            self.restart_prefetch_discard(bus, 2)?;
            Ok(())
        } else {
            self.idle(bus, 4);
            Ok(())
        }
    }

    /// `DBcc Dn,disp16`.
    #[inline(never)]
    pub(super) fn execute_dbcc(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        let code = ((opcode >> 8) & 0x0F) as u8;
        let register = (opcode & 7) as usize;
        let base = self.registers.pc;
        let displacement = self.fetch_word(bus)? as i16 as i32 as u32;
        if condition(code, self.registers.sr.ccr()) {
            self.idle(bus, 4);
            return Ok(());
        }
        self.note_counted();
        let counter = (self.registers.d[register] as u16).wrapping_sub(1);
        let target = base.wrapping_add(displacement);
        if target & 1 != 0 && !self.is_32_bit() {
            // The 68000 reads from the target before it looks at the counter.
            self.now.flow_changed = true;
            self.idle(bus, 2);
            self.record_odd_target(target);
            return Err(ExecError::Exception(Exception::AddressError));
        }
        if counter != 0xFFFF {
            self.check_target(target)?;
        }
        self.registers.d[register] =
            (self.registers.d[register] & 0xFFFF_0000) | u32::from(counter);
        if counter != 0xFFFF {
            self.registers.pc = target;
            self.restart_prefetch_discard(bus, 2)?;
        } else {
            self.idle(bus, 4);
        }
        Ok(())
    }

    /// `Scc <ea>`.
    #[inline(never)]
    pub(super) fn execute_scc(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<(), ExecError> {
        let code = ((opcode >> 8) & 0x0F) as u8;
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        if matches!(ea, Ea::PcDisp16 | Ea::PcIndex | Ea::Imm) {
            return Err(ExecError::Illegal);
        }
        let truth = condition(code, self.registers.sr.ccr());
        let value = if truth { 0xFF } else { 0x00 };

        if let Ea::Dn(register) = ea {
            let register = &mut self.registers.d[register as usize];
            *register = (*register & 0xFFFF_FF00) | value;
            if truth {
                self.idle_after_prefetch(bus, 2)?;
            }
            return Ok(());
        }

        // Memory form: read, prefetch during the internal cycle, then write.
        let target = self.ea_begin(bus, ea, Size::Byte)?;
        let address = match target {
            EaTarget::Memory { address, .. } => address,
            _ => return Err(ExecError::Illegal),
        };
        if let Err(error) = self.read_before_write(bus, address, Size::Byte) {
            self.ea_abandon(target, Size::Byte, error);
            return Err(error.into());
        }
        self.prefetch_during_internal(bus)?;
        let written = self.write_sized(bus, address, Size::Byte, value);
        self.ea_end(target);
        written?;
        Ok(())
    }

    /// `TRAP #n`.
    #[inline(never)]
    pub(super) fn execute_trap(&mut self, opcode: u16) -> Result<(), ExecError> {
        Err(ExecError::Exception(Exception::Trap {
            number: (opcode & 0x0F) as u8,
        }))
    }

    /// `TRAPV`.
    #[inline(never)]
    pub(super) fn execute_trapv(&mut self) -> Result<(), ExecError> {
        if self.registers.sr.ccr().v() {
            Err(ExecError::Exception(Exception::Trapv))
        } else {
            Ok(())
        }
    }

    /// `LINK An,#disp`.
    #[inline(never)]
    pub(super) fn execute_link(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        let register = (opcode & 7) as usize;
        let displacement = self.fetch_word(bus)? as i16 as i32 as u32;
        // The extension refill runs before the frame is pushed.
        self.flush_extension_prefetch(bus)?;
        self.link(bus, register)?;
        self.registers.a[7] = self.registers.a[7].wrapping_add(displacement);
        Ok(())
    }

    /// `LINK.L An,#disp32`.
    #[inline(never)]
    pub(super) fn execute_link_long(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        if !self.is_32_bit() {
            return Err(ExecError::Illegal);
        }
        let register = (opcode & 7) as usize;
        let high = self.fetch_word(bus)?;
        let low = self.fetch_word(bus)?;
        let displacement = u32::from(high) << 16 | u32::from(low);
        self.link(bus, register)?;
        self.registers.a[7] = self.registers.a[7].wrapping_add(displacement);
        Ok(())
    }

    /// Push `An` and point it at where it went. `LINK A7` pushes the SP as it
    /// was: M68000PRM has `An` read before the SP changes.
    fn link(&mut self, bus: &mut impl Bus, register: usize) -> Result<(), ExecError> {
        let value = self.registers.a[register];
        let sp = self.registers.a[7].wrapping_sub(4);
        let fc = self.data_fc();
        let written = self.write32(bus, fc, sp, value);
        if written.is_ok() {
            self.registers.a[7] = sp;
            self.charge(8);
        }
        // The 68000 has loaded An by the time the push fails.
        self.registers.a[register] = sp;
        Ok(written?)
    }

    /// `UNLK An`.
    #[inline(never)]
    pub(super) fn execute_unlk(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        let register = (opcode & 7) as usize;
        let frame = self.registers.a[register];
        let value = self.read32_internal(bus, frame)?;
        self.registers.a[7] = frame.wrapping_add(4);
        self.registers.a[register] = value;
        Ok(())
    }

    /// `JMP <ea>`.
    #[inline(never)]
    pub(super) fn execute_jmp(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<(), ExecError> {
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        if matches!(ea, Ea::Index(_) | Ea::PcIndex) {
            // The index computation and the branch delay form one N6 period.
            self.now.index_idle = 6;
        }
        let address = self.control_address(bus, ea)?;
        let idle = match ea {
            Ea::Index(_) | Ea::PcIndex => 0,
            Ea::Disp16(_) | Ea::AbsW | Ea::PcDisp16 => 2,
            _ => 0,
        };
        self.check_target(address)?;
        self.registers.pc = address;
        self.restart_prefetch_discard(bus, idle)?;
        Ok(())
    }

    /// `JSR <ea>`.
    #[inline(never)]
    pub(super) fn execute_jsr(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<(), ExecError> {
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        if matches!(ea, Ea::Index(_) | Ea::PcIndex) {
            self.now.index_idle = 6;
        }
        let idle = match ea {
            Ea::Index(_) | Ea::PcIndex => 0,
            Ea::Disp16(_) | Ea::AbsW | Ea::PcDisp16 => 2,
            _ => 0,
        };
        let address = self.control_address(bus, ea)?;
        self.check_target(address)?;
        let return_address = self.registers.pc;
        self.idle(bus, idle);
        if !self.exact() && (self.is_32_bit() || address & 1 == 0) {
            self.push_long(bus, return_address)?;
            self.registers.pc = address;
            self.now.flow_changed = true;
            return Ok(());
        }

        if !self.is_32_bit() && address & 1 != 0 {
            // The 68000 faults on the target fetch before pushing the
            // return address for JSR.
            self.registers.pc = address;
            self.prefetch.clear();
            self.prefetch_next = address;
            self.extension_pending = false;
            return Ok(());
        }

        // Hardware fetches the target's first word, pushes the return
        // address, then fetches the second word.
        self.prefetch.clear();
        self.prefetch_next = address;
        self.extension_pending = false;
        self.fetch_prefetch_word(bus)?;
        self.push_long(bus, return_address)?;
        self.fetch_prefetch_word(bus)?;
        self.registers.pc = address;
        self.now.fill_suppressed = true;
        Ok(())
    }

    /// `RTD #displacement`.
    #[inline(never)]
    pub(super) fn execute_rtd(&mut self, bus: &mut impl Bus) -> Result<(), ExecError> {
        if self.is_68000() {
            return Err(ExecError::Illegal);
        }
        let displacement = self.fetch_word(bus)? as i16 as i32 as u32;
        self.registers.pc = self.pop_target(bus)?;
        self.registers.a[7] = self.registers.a[7].wrapping_add(displacement);
        self.restart_prefetch_discard(bus, 0)?;
        Ok(())
    }

    /// `TRAPcc` (68020 integer form).
    #[inline(never)]
    pub(super) fn execute_trapcc(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        let code = ((opcode >> 8) & 0x0F) as u8;
        match opcode & 7 {
            2 => {
                let _ = self.fetch_word(bus)?;
            }
            3 => {
                let _ = self.fetch_long(bus)?;
            }
            _ => {}
        }
        if condition(code, self.registers.sr.ccr()) {
            return Err(ExecError::Exception(Exception::Trapv));
        }
        Ok(())
    }

    /// `RTS`.
    #[inline(never)]
    pub(super) fn execute_rts(&mut self, bus: &mut impl Bus) -> Result<(), ExecError> {
        self.registers.pc = self.pop_target(bus)?;
        self.restart_prefetch_discard(bus, 0)?;
        Ok(())
    }

    /// `RTR`.
    #[inline(never)]
    pub(super) fn execute_rtr(&mut self, bus: &mut impl Bus) -> Result<(), ExecError> {
        let sp = self.registers.a[7];
        let ccr = self.read16_internal(bus, sp)?;
        let pc = self.read32_internal(bus, sp.wrapping_add(2))?;
        self.check_target(pc)?;
        // Unlike RTE there is no format word, on any variant.
        self.registers.a[7] = sp.wrapping_add(6);
        self.registers.sr.set_ccr(Ccr::from_bits(ccr as u8));
        self.registers.pc = pc;
        self.restart_prefetch_discard(bus, 0)?;
        Ok(())
    }

    /// `RTE` (privileged).
    #[inline(never)]
    pub(super) fn execute_rte(&mut self, bus: &mut impl Bus) -> Result<(), ExecError> {
        if !self.registers.sr.supervisor() {
            return Err(ExecError::Privilege);
        }
        if self.is_68000() {
            return self.return_from_frame(bus, 6);
        }
        let before = self.registers;
        // A throwaway frame only supplies the SR that selects the stack holding
        // the real one. The processor never builds two in a row; the limit
        // keeps a stack full of them from hanging the host.
        for _ in 0..4 {
            let sp = self.registers.a[7];
            let format = self.read16_internal(bus, sp.wrapping_add(6))? >> 12;
            let size = match (format, self.is_32_bit()) {
                (0, _) => 8,
                (1, true) => {
                    let sr = self.read16_internal(bus, sp)?;
                    self.registers.a[7] = sp.wrapping_add(8);
                    self.registers.set_sr(self.implemented_sr(sr));
                    continue;
                }
                (2, true) => 12,
                (8, false) => 58,
                // The 68040 has its own: an FPU exception after a store, the
                // 68LC040's missing FPU, and an access error.
                (3, _) if self.is_68040() => 12,
                (4, _) if self.is_68040() && self.config.fpu == FpuVariant::None => 16,
                (7, _) if self.is_68040() => 60,
                (9, true) if !self.is_68040() => 20,
                (10, true) if !self.is_68040() => 32,
                (11, true) if !self.is_68040() => {
                    let version = self.read16_internal(bus, sp.wrapping_add(0x36))? >> 12;
                    if version != 0 {
                        break;
                    }
                    92
                }
                _ => break,
            };
            self.return_from_frame(bus, size)?;
            return self.check_landing(&before);
        }
        Err(ExecError::Exception(Exception::FormatError))
    }

    /// Load the SR and PC from the frame on the active stack and drop `size`
    /// bytes. After a bus error this runs the interrupted instruction again
    /// from its start: there is no half-finished state to go back into.
    fn return_from_frame(&mut self, bus: &mut impl Bus, size: u32) -> Result<(), ExecError> {
        let sp = self.registers.a[7];
        let sr = self.read16_internal(bus, sp)?;
        let pc_high = self.read16_internal(bus, sp.wrapping_add(2))?;
        let pc_low = self.read16_internal(bus, sp.wrapping_add(4))?;
        self.registers.a[7] = sp.wrapping_add(size);
        self.registers.set_sr(self.implemented_sr(sr));
        self.registers.pc = u32::from(pc_high) << 16 | u32::from(pc_low);
        self.restart_prefetch_discard(bus, 0)?;
        Ok(())
    }

    /// `CHK <ea>,Dn`.
    #[inline(never)]
    pub(super) fn execute_chk(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<(), ExecError> {
        // Size field, bits 8-7: 11 is word, 10 is long (68020 and later).
        let size = if opcode & 0x0080 != 0 {
            Size::Word
        } else if self.is_32_bit() {
            Size::Long
        } else {
            return Err(ExecError::Illegal);
        };
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        if !ea.is_data() {
            return Err(ExecError::Illegal);
        }
        let bound = self.ea_read(bus, ea, size)?;
        let register = ((opcode >> 9) & 7) as usize;
        let value = self.registers.d[register] & size.mask();
        let signed_value = size.sign_extend(value) as i32;
        let signed_bound = size.sign_extend(bound) as i32;
        let trap = signed_value < 0 || signed_value > signed_bound;
        // CHK keeps X. M68000PRM defines only N, and that only for a trap: set
        // if the value is negative, clear if it is above the bound.
        let mut ccr = self.registers.sr.ccr();
        if trap || !self.is_32_bit() {
            ccr.set_n(signed_value < 0);
        }
        ccr.set_z(value == 0 && !self.is_32_bit());
        ccr.set_v(false);
        ccr.set_c(false);
        self.registers.sr.set_ccr(ccr);
        self.flush_extension_prefetch(bus)?;
        if trap {
            // The 68000 subtracts the value from the bound first, and a result
            // with its sign bit set traps at once, overflow or not.
            let above =
                signed_value > signed_bound || bound.wrapping_sub(value) & size.sign_bit() != 0;
            self.idle(bus, if above { 4 } else { 6 });
            return Err(ExecError::Exception(Exception::Chk));
        }
        self.idle(bus, 6);
        Ok(())
    }

    fn control_address(&mut self, bus: &mut impl Bus, ea: Ea) -> Result<u32, ExecError> {
        if matches!(
            ea,
            Ea::Dn(_) | Ea::An(_) | Ea::PostInc(_) | Ea::PreDec(_) | Ea::Imm
        ) {
            return Err(ExecError::Illegal);
        }
        match self.ea_begin(bus, ea, Size::Long)? {
            super::ea::EaTarget::Memory { address, .. } => Ok(address),
            _ => Err(ExecError::Illegal),
        }
    }

    pub(super) fn push_long(&mut self, bus: &mut impl Bus, value: u32) -> Result<(), ExecError> {
        let sp = self.registers.a[7].wrapping_sub(4);
        self.registers.a[7] = sp;
        let fc = self.data_fc();
        self.write32(bus, fc, sp, value)?;
        self.charge(8);
        Ok(())
    }

    /// Refuse to go on at `target` if it is odd. The 68020 resumes from where
    /// the instruction began, so call this before changing any register.
    #[inline]
    pub(super) fn check_target(&mut self, target: u32) -> Result<(), ExecError> {
        if target & 1 != 0 && self.is_32_bit() {
            return Err(self.odd_target(target));
        }
        Ok(())
    }

    /// [`Cpu::check_target`] for an instruction that has loaded the PC and
    /// others already: `before` is how they were.
    pub(super) fn check_landing(&mut self, before: &Registers) -> Result<(), ExecError> {
        let target = self.registers.pc;
        if target & 1 != 0 && self.is_32_bit() {
            let error = self.odd_target(target);
            self.registers = *before;
            self.registers.pc = self.instruction_pc;
            return Err(error);
        }
        Ok(())
    }

    #[cold]
    fn odd_target(&mut self, target: u32) -> ExecError {
        self.record_odd_target(target);
        self.registers.pc = self.instruction_pc;
        ExecError::Exception(Exception::AddressError)
    }

    /// Pop the address to go on at.
    #[inline]
    fn pop_target(&mut self, bus: &mut impl Bus) -> Result<u32, ExecError> {
        let sp = self.registers.a[7];
        let target = self.read32_internal(bus, sp)?;
        self.check_target(target)?;
        self.registers.a[7] = sp.wrapping_add(4);
        Ok(target)
    }

    fn read16_internal(&mut self, bus: &mut impl Bus, address: u32) -> Result<u16, ExecError> {
        let fc = self.data_fc();
        let value = self.read16(bus, fc, address)?;
        self.charge(4);
        Ok(value)
    }

    fn read32_internal(&mut self, bus: &mut impl Bus, address: u32) -> Result<u32, ExecError> {
        if self.is_32_bit() {
            let fc = self.data_fc();
            let value = self.read32(bus, fc, address)?;
            self.charge(8);
            return Ok(value);
        }
        let high = self.read16_internal(bus, address)?;
        let low = self.read16_internal(bus, address.wrapping_add(2))?;
        Ok(u32::from(high) << 16 | u32::from(low))
    }
}
