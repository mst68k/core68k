//! Single-operand data operations, `MOVEQ` and status-register moves.

use crate::bus::{AccessSize, Bus, BusErrorKind};

use super::ea::{increment, Ea, EaTarget};
use super::exceptions::Exception;
use super::pipeline::{CLEAR, CLEAR_ENTRY};
use super::sr::Ccr;
use super::{flags, Cpu, CpuVariant, ExecError, Model, Size};

const fn data_size(opmode: u16) -> Size {
    match opmode & 3 {
        0 => Size::Byte,
        1 => Size::Word,
        _ => Size::Long,
    }
}

impl<M: Model> Cpu<M> {
    /// `NEG <ea>` (`with_extend = false`) or `NEGX <ea>`.
    #[inline(never)]
    pub(super) fn execute_neg(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
        with_extend: bool,
    ) -> Result<(), ExecError> {
        let size = data_size((opcode >> 6) & 3);
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        if !ea.is_data_alterable() {
            return Err(ExecError::Illegal);
        }
        let target = self.ea_begin(bus, ea, size)?;
        let calculate = |value: u32, prior: Ccr| {
            let extend = if with_extend { u32::from(prior.x()) } else { 0 };
            let ccr = if with_extend {
                flags::negx_flags(value, size, prior)
            } else {
                flags::sub_flags(0, value, size, false)
            };
            (ccr, 0u32.wrapping_sub(value).wrapping_sub(extend))
        };

        match target {
            EaTarget::DataRegister(register) => {
                let value = self.registers.d[register as usize];
                let (ccr, result) = calculate(value, self.registers.sr.ccr());
                self.registers.d[register as usize] =
                    (value & !size.mask()) | (result & size.mask());
                self.registers.sr.set_ccr(ccr);
                if matches!(size, Size::Long) {
                    self.idle_after_prefetch(bus, 2)?;
                }
            }
            EaTarget::Memory { address, .. } => {
                let value = match self.read_sized(bus, address, size) {
                    Ok(value) => value,
                    Err(error) => {
                        self.ea_abandon(target, size, error);
                        return Err(error.into());
                    }
                };
                let (ccr, result) = calculate(value, self.registers.sr.ccr());
                self.registers.sr.set_ccr(ccr);
                self.prefetch_during_internal(bus)?;
                let written = self.write_rmw(bus, address, size, result);
                self.ea_end(target);
                written?;
            }
            EaTarget::AddressRegister(_) => return Err(ExecError::Illegal),
        }
        Ok(())
    }

    /// `CLR <ea>`.
    #[inline(never)]
    pub(super) fn execute_clr(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<(), ExecError> {
        let size = data_size((opcode >> 6) & 3);
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        if matches!(ea, Ea::An(_) | Ea::PcDisp16 | Ea::PcIndex | Ea::Imm) {
            return Err(ExecError::Illegal);
        }
        let target = self.ea_begin(bus, ea, size)?;
        let ccr = flags::logic_flags(0, size, self.registers.sr.ccr());
        match target {
            EaTarget::DataRegister(register) => {
                self.registers.d[register as usize] &= !size.mask();
                self.registers.sr.set_ccr(ccr);
                if matches!(size, Size::Long) {
                    self.idle_after_prefetch(bus, 2)?;
                }
            }
            EaTarget::Memory { address, .. } => {
                let read = self.read_before_write(bus, address, size);
                if let Err(error) = read {
                    self.ea_abandon(target, size, error);
                    return Err(error.into());
                }
                self.registers.sr.set_ccr(ccr);
                self.prefetch_during_internal(bus)?;
                let written = self.write_rmw(bus, address, size, 0);
                self.ea_end(target);
                written?;
            }
            EaTarget::AddressRegister(_) => return Err(ExecError::Illegal),
        }
        Ok(())
    }

    /// `TST <ea>`.
    #[inline(never)]
    pub(super) fn execute_tst(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<(), ExecError> {
        let size = data_size((opcode >> 6) & 3);
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        // The 68020 added An (not as a byte), immediate and PC-relative.
        let allowed = match ea {
            Ea::An(_) => self.is_32_bit() && !matches!(size, Size::Byte),
            Ea::Imm | Ea::PcDisp16 | Ea::PcIndex => self.is_32_bit(),
            _ => true,
        };
        if !allowed {
            return Err(ExecError::Illegal);
        }
        let value = self.ea_read(bus, ea, size)?;
        let ccr = flags::logic_flags(value, size, self.registers.sr.ccr());
        self.registers.sr.set_ccr(ccr);
        Ok(())
    }

    /// `SWAP Dn`.
    #[inline(never)]
    pub(super) fn execute_swap(&mut self, opcode: u16) -> Result<(), ExecError> {
        let register = (opcode & 7) as usize;
        let value = self.registers.d[register].rotate_left(16);
        self.registers.d[register] = value;
        let ccr = flags::logic_flags(value, Size::Long, self.registers.sr.ccr());
        self.registers.sr.set_ccr(ccr);
        Ok(())
    }

    /// `EXT.W Dn`, `EXT.L Dn` (and `EXTB.L Dn` on the 68020).
    #[inline(never)]
    pub(super) fn execute_ext(
        &mut self,
        _bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        let register = (opcode & 7) as usize;
        let value = self.registers.d[register];
        let (result, size) = match opcode & 0xFFC0 {
            0x4880 => (
                (value as u8 as i8 as i16 as u16) as u32 | (value & 0xFFFF_0000),
                Size::Word,
            ),
            0x48C0 => ((value as u16 as i16 as i32) as u32, Size::Long),
            0x49C0 => {
                if !self.is_32_bit() {
                    return Err(ExecError::Illegal);
                }
                ((value as u8 as i8 as i32) as u32, Size::Long)
            }
            _ => return Err(ExecError::Illegal),
        };
        self.registers.d[register] = result;
        let ccr = flags::logic_flags(result, size, self.registers.sr.ccr());
        self.registers.sr.set_ccr(ccr);
        Ok(())
    }

    /// `MOVEQ #imm,Dn`.
    #[inline(never)]
    pub(super) fn execute_moveq(&mut self, opcode: u16) -> Result<(), ExecError> {
        if opcode & 0x0100 != 0 {
            return Err(ExecError::Illegal);
        }
        let register = ((opcode >> 9) & 7) as usize;
        let value = (opcode & 0x00FF) as u8 as i8 as i32 as u32;
        self.registers.d[register] = value;
        let ccr = flags::logic_flags(value, Size::Long, self.registers.sr.ccr());
        self.registers.sr.set_ccr(ccr);
        Ok(())
    }

    /// `MOVE SR,<ea>`.
    #[inline(never)]
    pub(super) fn execute_move_from_sr(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        if !ea.is_data_alterable() {
            return Err(ExecError::Illegal);
        }
        // Privileged from the 68010 onward; the 68000 allows it in user mode.
        if !self.is_68000() && !self.registers.sr.supervisor() {
            return Err(ExecError::Privilege);
        }
        let value = u32::from(self.registers.sr.bits());
        let target = self.ea_begin(bus, ea, Size::Word)?;
        match target {
            EaTarget::DataRegister(register) => {
                let register = &mut self.registers.d[register as usize];
                *register = (*register & 0xFFFF_0000) | value;
                self.idle_after_prefetch(bus, 2)?;
            }
            EaTarget::AddressRegister(_) => return Err(ExecError::Illegal),
            EaTarget::Memory { address, .. } => {
                // (An)+ is committed even if the read faults.
                let read = self.read_before_write(bus, address, Size::Word);
                if let Err(error) = read {
                    self.ea_abandon(target, Size::Word, error);
                    return Err(error.into());
                }
                self.ea_end(target);
                self.prefetch_during_internal(bus)?;
                self.write_sized(bus, address, Size::Word, value)?;
            }
        }
        Ok(())
    }

    /// `MOVE CCR,<ea>` (68010+).
    #[inline(never)]
    pub(super) fn execute_move_from_ccr(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        if self.is_68000() || matches!(ea, Ea::PcDisp16 | Ea::PcIndex | Ea::Imm) {
            return Err(ExecError::Illegal);
        }
        let value = u32::from(self.registers.sr.ccr().bits());
        let target = self.ea_begin(bus, ea, Size::Word)?;
        match target {
            EaTarget::DataRegister(register) => {
                let register = &mut self.registers.d[register as usize];
                *register = (*register & 0xFFFF_0000) | value;
                self.idle_after_prefetch(bus, 2)?;
            }
            EaTarget::AddressRegister(_) => return Err(ExecError::Illegal),
            EaTarget::Memory { address, .. } => {
                self.ea_end(target);
                self.write_sized(bus, address, Size::Word, value)?;
            }
        }
        Ok(())
    }

    /// `MOVE <ea>,CCR`.
    #[inline(never)]
    pub(super) fn execute_move_to_ccr(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        if matches!(ea, Ea::An(_)) {
            return Err(ExecError::Illegal);
        }
        let value = self.ea_read(bus, ea, Size::Word)?;
        self.registers.sr.set_ccr(Ccr::from_bits(value as u8));
        self.flush_extension_prefetch(bus)?;
        self.idle(bus, 4);
        self.restart_prefetch_discard(bus, 0)?;
        Ok(())
    }

    /// `MOVE <ea>,SR` (privileged).
    #[inline(never)]
    pub(super) fn execute_move_to_sr(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        if !ea.is_data() {
            return Err(ExecError::Illegal);
        }
        if !self.registers.sr.supervisor() {
            return Err(ExecError::Privilege);
        }
        let value = self.ea_read(bus, ea, Size::Word)? as u16;
        // Any owed operand refill runs in the old mode before SR changes.
        self.flush_extension_prefetch(bus)?;
        self.registers.set_sr(self.implemented_sr(value));
        self.restart_prefetch(bus, 4)?;
        Ok(())
    }

    /// `MOVE An,USP` / `MOVE USP,An` (privileged).
    #[inline(never)]
    pub(super) fn execute_move_usp(&mut self, opcode: u16) -> Result<(), ExecError> {
        if !self.registers.sr.supervisor() {
            return Err(ExecError::Privilege);
        }
        self.synchronize();
        let register = (opcode & 7) as usize;
        if opcode & 0x0008 == 0 {
            self.registers.usp = self.registers.a[register];
        } else {
            self.registers.a[register] = self.registers.usp;
        }
        Ok(())
    }
}

impl<M: Model> Cpu<M> {
    /// `$4E`-line system instructions.
    #[inline(never)]
    pub(super) fn execute_system(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        match opcode {
            0x4E70 => {
                // RESET is privileged and only pulses the external reset line.
                if !self.registers.sr.supervisor() {
                    return Err(ExecError::Privilege);
                }
                bus.reset_asserted();
                self.idle(bus, 4);
                self.idle(bus, 124);
                Ok(())
            }
            0x4E71 => {
                // NOP
                self.synchronize();
                Ok(())
            }
            0x4E74 => self.execute_rtd(bus),
            0x4E7A | 0x4E7B => self.execute_movec(bus, opcode),
            0x4E72 => self.execute_stop(bus),
            0x4E73 => self.execute_rte(bus),
            0x4E75 => self.execute_rts(bus),
            0x4E76 => self.execute_trapv(),
            0x4E77 => self.execute_rtr(bus),
            _ if opcode & 0xFFF0 == 0x4E40 => self.execute_trap(opcode),
            _ if opcode & 0xFFF8 == 0x4E50 => self.execute_link(bus, opcode),
            _ if opcode & 0xFFF8 == 0x4E58 => self.execute_unlk(bus, opcode),
            _ if opcode & 0xFFF0 == 0x4E60 => self.execute_move_usp(opcode),
            _ if opcode & 0xFFC0 == 0x4E80 => self.execute_jsr(bus, opcode),
            _ if opcode & 0xFFC0 == 0x4EC0 => self.execute_jmp(bus, opcode),
            _ => Err(ExecError::Illegal),
        }
    }
}

impl<M: Model> Cpu<M> {
    /// `PEA <ea>`.
    #[inline(never)]
    pub(super) fn execute_pea(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<(), ExecError> {
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        if matches!(
            ea,
            Ea::Dn(_) | Ea::An(_) | Ea::PostInc(_) | Ea::PreDec(_) | Ea::Imm
        ) {
            return Err(ExecError::Illegal);
        }
        let address = match self.ea_begin(bus, ea, Size::Long)? {
            EaTarget::Memory { address, .. } => address,
            _ => return Err(ExecError::Illegal),
        };
        // PEA's prefetch schedule depends on the addressing mode.
        let indexed = matches!(ea, Ea::Index(_) | Ea::PcIndex);
        if self.exact() {
            self.fetch_prefetch_word(bus)?;
        }
        if indexed {
            self.idle(bus, 2);
        }
        if self.exact() && (indexed || matches!(ea, Ea::Disp16(_) | Ea::PcDisp16)) {
            self.fetch_prefetch_word(bus)?;
        }
        self.push_long(bus, address)?;
        Ok(())
    }

    /// `TAS <ea>`.
    #[inline(never)]
    pub(super) fn execute_tas(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<(), ExecError> {
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        if matches!(ea, Ea::An(_) | Ea::PcDisp16 | Ea::PcIndex | Ea::Imm) {
            return Err(ExecError::Illegal);
        }
        let target = self.ea_begin(bus, ea, Size::Byte)?;
        let set_flags = |cpu: &mut Self, value: u8| {
            let mut ccr = cpu.registers.sr.ccr();
            ccr.set_n(value & 0x80 != 0);
            ccr.set_z(value == 0);
            ccr.set_v(false);
            ccr.set_c(false);
            cpu.registers.sr.set_ccr(ccr);
        };
        match target {
            EaTarget::DataRegister(register) => {
                let value = self.registers.d[register as usize] as u8;
                set_flags(self, value);
                let register = &mut self.registers.d[register as usize];
                *register = (*register & 0xFFFF_FF00) | u32::from(value | 0x80);
            }
            EaTarget::Memory { address, .. } => {
                self.flush_extension_prefetch(bus)?;
                let address = address & self.address_mask();
                let fc = self.data_fc();
                if self.pipelined() {
                    self.note_access(bus, address, AccessSize::Byte, fc, true);
                    self.note_access(bus, address, AccessSize::Byte, fc, false);
                }
                self.now.locked = true;
                let value = if self.paged() {
                    self.paged_bus(bus).test_and_set(address, fc)
                } else {
                    bus.tas(address, fc)
                };
                let value = value.map_err(|error| {
                    self.record_fault(address, true, fc, 1);
                    error.kind
                })?;
                self.charge(10);
                set_flags(self, value);
                self.ea_end(target);
            }
            EaTarget::AddressRegister(_) => return Err(ExecError::Illegal),
        }
        Ok(())
    }
}

impl<M: Model> Cpu<M> {
    /// `CMP <ea>,Dn`.
    #[inline(never)]
    pub(super) fn execute_cmp(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<(), ExecError> {
        let opmode = (opcode >> 6) & 7;
        let size = match opmode {
            0 => Size::Byte,
            1 => Size::Word,
            2 => Size::Long,
            _ => return Err(ExecError::Illegal),
        };
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        if matches!(size, Size::Byte) && matches!(ea, Ea::An(_)) {
            return Err(ExecError::Illegal);
        }
        let source = self.ea_read(bus, ea, size)?;
        let destination = self.registers.d[((opcode >> 9) & 7) as usize];
        let ccr = flags::cmp_flags(destination, source, size, self.registers.sr.ccr());
        self.registers.sr.set_ccr(ccr);
        if matches!(size, Size::Long) {
            self.idle_after_prefetch(bus, 2)?;
        }
        Ok(())
    }

    /// `CMPA <ea>,An`.
    #[inline(never)]
    pub(super) fn execute_cmpa(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        let size = if (opcode >> 6) & 7 == 3 {
            Size::Word
        } else {
            Size::Long
        };
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        let source = self.ea_read(bus, ea, size)?;
        let source = size.sign_extend(source);
        let destination = self.registers.a[((opcode >> 9) & 7) as usize];
        let ccr = flags::cmp_flags(destination, source, Size::Long, self.registers.sr.ccr());
        self.registers.sr.set_ccr(ccr);
        self.idle_after_prefetch(bus, 2)?;
        Ok(())
    }

    /// `EXG`.
    #[inline(never)]
    pub(super) fn execute_exg(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<(), ExecError> {
        let x = ((opcode >> 9) & 7) as usize;
        let y = (opcode & 7) as usize;
        match opcode & 0xF1F8 {
            0xC140 => {
                self.registers.d.swap(x, y);
            }
            0xC148 => {
                self.registers.a.swap(x, y);
            }
            0xC188 => {
                core::mem::swap(&mut self.registers.d[x], &mut self.registers.a[y]);
            }
            _ => return Err(ExecError::Illegal),
        }
        self.idle_after_prefetch(bus, 2)?;
        Ok(())
    }

    /// `LEA <ea>,An`.
    #[inline(never)]
    pub(super) fn execute_lea(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<(), ExecError> {
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        if matches!(
            ea,
            Ea::Dn(_) | Ea::An(_) | Ea::PostInc(_) | Ea::PreDec(_) | Ea::Imm
        ) {
            return Err(ExecError::Illegal);
        }
        let address = match self.ea_begin(bus, ea, Size::Long)? {
            EaTarget::Memory { address, .. } => address,
            _ => return Err(ExecError::Illegal),
        };
        self.registers.a[((opcode >> 9) & 7) as usize] = address;
        if matches!(ea, Ea::Index(_) | Ea::PcIndex) {
            self.flush_extension_prefetch(bus)?;
            self.idle(bus, 2);
        }
        Ok(())
    }
}

impl<M: Model> Cpu<M> {
    /// `CMPI #imm,<ea>`.
    #[inline(never)]
    pub(super) fn execute_cmpi(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        let size = match (opcode >> 6) & 3 {
            0 => Size::Byte,
            1 => Size::Word,
            2 => Size::Long,
            _ => return Err(ExecError::Illegal),
        };
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        // The 68020 added the PC-relative destinations.
        let allowed = match ea {
            Ea::An(_) | Ea::Imm => false,
            Ea::PcDisp16 | Ea::PcIndex => self.is_32_bit(),
            _ => true,
        };
        if !allowed {
            return Err(ExecError::Illegal);
        }
        let immediate = match size {
            Size::Byte => u32::from(self.fetch_word(bus)? & 0x00FF),
            Size::Word => u32::from(self.fetch_word(bus)?),
            Size::Long => self.fetch_long(bus)?,
        };
        let destination = self.ea_read(bus, ea, size)?;
        let ccr = flags::cmp_flags(destination, immediate, size, self.registers.sr.ccr());
        self.registers.sr.set_ccr(ccr);
        if matches!(size, Size::Long) && matches!(ea, Ea::Dn(_)) {
            self.idle_after_prefetch(bus, 2)?;
        }
        Ok(())
    }
}

impl<M: Model> Cpu<M> {
    /// `CMPM (Ay)+,(Ax)+`.
    #[inline(never)]
    pub(super) fn execute_cmpm(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        let size = match (opcode >> 6) & 3 {
            0 => Size::Byte,
            1 => Size::Word,
            2 => Size::Long,
            _ => return Err(ExecError::Illegal),
        };
        let source_register = ((opcode >> 9) & 7) as usize;
        let destination_register = (opcode & 7) as usize;

        // The first pointer commits even if the second access fails.
        let destination_address = self.registers.a[destination_register];
        self.registers.a[destination_register] =
            destination_address.wrapping_add(increment(destination_register as u8, size));
        let destination = match self.read_sized(bus, destination_address, size) {
            Ok(value) => value,
            Err(error) => {
                if error == BusErrorKind::Address && (self.is_68000() || matches!(size, Size::Long))
                {
                    // A long's has moved halfway.
                    let moved = if matches!(size, Size::Long) { 2 } else { 0 };
                    self.registers.a[destination_register] =
                        destination_address.wrapping_add(moved);
                }
                return Err(error.into());
            }
        };

        let source_address = self.registers.a[source_register];
        self.registers.a[source_register] =
            source_address.wrapping_add(increment(source_register as u8, size));
        let source = match self.read_sized(bus, source_address, size) {
            Ok(value) => value,
            Err(error) => {
                if self.is_68000() {
                    self.registers.a[source_register] = source_address;
                }
                return Err(error.into());
            }
        };

        // CMPM computes source - destination.
        let ccr = flags::cmp_flags(source, destination, size, self.registers.sr.ccr());
        self.registers.sr.set_ccr(ccr);
        Ok(())
    }
}

impl<M: Model> Cpu<M> {
    /// `STOP #imm`: load the status register and stop until an interrupt.
    #[inline(never)]
    pub(super) fn execute_stop(&mut self, bus: &mut impl Bus) -> Result<(), ExecError> {
        if !self.registers.sr.supervisor() {
            return Err(ExecError::Privilege);
        }
        let value = self.fetch_word(bus)?;
        // A traced STOP loads the SR and goes straight to the trace exception.
        self.stopped = !self.registers.sr.trace();
        self.attention |= self.stopped;
        self.now.flow_changed = true;
        self.registers.set_sr(self.implemented_sr(value));
        Ok(())
    }
}

impl<M: Model> Cpu<M> {
    /// `MOVEC`.
    #[inline(never)]
    pub(super) fn execute_movec(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        if self.is_68000() {
            return Err(ExecError::Illegal);
        }
        if !self.registers.sr.supervisor() {
            return Err(ExecError::Privilege);
        }
        let specification = self.fetch_word(bus)?;
        let general_is_address = specification & 0x8000 != 0;
        let general = ((specification >> 12) & 7) as usize;
        let control = specification & 0x0FFF;
        let to_control = opcode & 1 != 0;
        self.synchronize();

        if to_control {
            let value = if general_is_address {
                self.registers.a[general]
            } else {
                self.registers.d[general]
            };
            self.write_control_register(control, value)
        } else {
            let value = self.read_control_register(control)?;
            if general_is_address {
                self.registers.a[general] = value;
            } else {
                self.registers.d[general] = value;
            }
            Ok(())
        }
    }

    /// The stack pointer `MOVEC` names: A7 while it is the active one.
    fn stack_pointer(&mut self, master: bool) -> &mut u32 {
        let sr = self.registers.sr;
        if sr.supervisor() && sr.master() == master {
            &mut self.registers.a[7]
        } else if master {
            &mut self.registers.msp
        } else {
            &mut self.registers.isp
        }
    }

    /// Whether this processor has the control register: the 68010 has only
    /// `SFC`, `DFC`, `USP` and `VBR`, and the 68040 has no `CAAR`. The 68030's
    /// MMU has instructions of its own.
    fn has_control_register(&self, control: u16) -> bool {
        match control {
            0x000 | 0x001 | 0x800 | 0x801 => true,
            0x002 | 0x803 | 0x804 => self.is_32_bit(),
            0x802 => self.is_32_bit() && !self.is_68040(),
            0x003..=0x007 | 0x805..=0x807 => self.is_68040(),
            _ => false,
        }
    }

    fn read_control_register(&mut self, control: u16) -> Result<u32, ExecError> {
        if !self.has_control_register(control) {
            return Err(ExecError::Illegal);
        }
        let mmu = &self.mmu.registers;
        Ok(match control {
            0x000 => u32::from(self.control.sfc),
            0x001 => u32::from(self.control.dfc),
            0x002 => self.control.cacr,
            0x003 => mmu.tc,
            0x004 | 0x005 => mmu.instruction_transparent[usize::from(control & 1)],
            0x006 | 0x007 => mmu.data_transparent[usize::from(control & 1)],
            0x800 => self.registers.usp,
            0x801 => self.control.vbr,
            0x802 => self.control.caar,
            0x805 => mmu.status,
            0x806 => mmu.user_root as u32,
            0x807 => mmu.supervisor_root as u32,
            _ => *self.stack_pointer(control == 0x803),
        })
    }

    fn write_control_register(&mut self, control: u16, value: u32) -> Result<(), ExecError> {
        if !self.has_control_register(control) {
            return Err(ExecError::Illegal);
        }
        // What a 68040's transparent translation register has, and a root pointer.
        const BLOCK: u32 = 0xFFFF_E364;
        const ROOT: u32 = 0xFFFF_FE00;
        let variant = self.variant();
        let has_modelled_cache = self.is_68020();
        let mmu = &mut self.mmu.registers;
        match control {
            // Three bits are implemented.
            0x000 => self.control.sfc = value as u8 & 7,
            0x001 => self.control.dfc = value as u8 & 7,
            0x002 => {
                // What enables, freezes and sets a mode stays; the bits that
                // clear read as zero.
                self.control.cacr = value
                    & match variant {
                        CpuVariant::Mc68040 | CpuVariant::Mc68EC040 => 0x8000_8000,
                        CpuVariant::Mc68030 | CpuVariant::Mc68EC030 => 0x3313,
                        _ => 3,
                    };
                if !has_modelled_cache {
                    // Only the cache of the 68020 and 68EC020 is.
                } else if value & CLEAR != 0 {
                    self.pipeline.cache.clear();
                } else if value & CLEAR_ENTRY != 0 {
                    self.pipeline.cache.clear_entry(self.control.caar);
                }
            }
            0x003 => mmu.tc = value & 0xC000,
            0x004 | 0x005 => {
                mmu.instruction_transparent[usize::from(control & 1)] = value & BLOCK;
            }
            0x006 | 0x007 => mmu.data_transparent[usize::from(control & 1)] = value & BLOCK,
            0x805 => mmu.status = value,
            0x806 => mmu.user_root = (value & ROOT).into(),
            0x807 => mmu.supervisor_root = (value & ROOT).into(),
            0x800 => self.registers.usp = value,
            0x801 => self.control.vbr = value,
            0x802 => self.control.caar = value,
            _ => *self.stack_pointer(control == 0x803) = value,
        }
        Ok(())
    }
}

impl<M: Model> Cpu<M> {
    /// `CHK2 <ea>,Rn` / `CMP2 <ea>,Rn`.
    #[inline(never)]
    pub(super) fn execute_chk2_cmp2(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        if !self.is_32_bit() {
            return Err(ExecError::Illegal);
        }
        let size = match (opcode >> 9) & 3 {
            0 => Size::Byte,
            1 => Size::Word,
            2 => Size::Long,
            _ => return Err(ExecError::Illegal),
        };
        let extension = self.fetch_word(bus)?;
        let address_register = extension & 0x8000 != 0;
        let register = ((extension >> 12) & 7) as usize;
        let check = extension & 0x0800 != 0;
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        if matches!(
            ea,
            Ea::Dn(_) | Ea::An(_) | Ea::PostInc(_) | Ea::PreDec(_) | Ea::Imm
        ) {
            return Err(ExecError::Illegal);
        }
        let target = self.ea_begin(bus, ea, size)?;
        let address = match target {
            EaTarget::Memory { address, .. } => address,
            _ => return Err(ExecError::Illegal),
        };
        let lower = self.read_sized(bus, address, size)?;
        let upper = self.read_sized(bus, address.wrapping_add(size.bytes()), size)?;
        self.ea_end(target);

        let raw = if address_register {
            self.registers.a[register]
        } else {
            self.registers.d[register]
        };
        // An address register is compared whole, with sign-extended bounds; a
        // data register only in its low part.
        let (mask, lower, upper) = if address_register {
            (u32::MAX, size.sign_extend(lower), size.sign_extend(upper))
        } else {
            (size.mask(), lower, upper)
        };

        // The bounds may be a signed or an unsigned pair, and the instruction
        // does not say which. Distances above the lower bound, taken modulo
        // the operand size, give the right answer for both.
        let above_lower = |value: u32| value.wrapping_sub(lower) & mask;
        let out_of_bounds = above_lower(raw) > above_lower(upper);
        let equal = above_lower(raw) == 0 || above_lower(raw) == above_lower(upper);
        let mut ccr = self.registers.sr.ccr();
        ccr.set_z(equal);
        ccr.set_c(out_of_bounds);
        self.registers.sr.set_ccr(ccr);

        if check && out_of_bounds {
            return Err(ExecError::Exception(Exception::Chk));
        }
        Ok(())
    }
}

impl<M: Model> Cpu<M> {
    /// `MOVES.<size> <ea>,Rn` / `MOVES.<size> Rn,<ea>` (68010+).
    #[inline(never)]
    pub(super) fn execute_moves(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        if self.is_68000() {
            return Err(ExecError::Illegal);
        }
        let size = match (opcode >> 6) & 3 {
            0 => Size::Byte,
            1 => Size::Word,
            2 => Size::Long,
            _ => return Err(ExecError::Illegal),
        };
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        // Only memory alterable modes. An opcode that is not MOVES is illegal
        // in either mode; only MOVES itself is privileged.
        if !ea.is_data_alterable() || matches!(ea, Ea::Dn(_)) {
            return Err(ExecError::Illegal);
        }
        if !self.registers.sr.supervisor() {
            return Err(ExecError::Privilege);
        }
        let argument = self.fetch_word(bus)?;
        let register = ((argument >> 12) & 7) as usize;
        let address_register = argument & 0x8000 != 0;
        let to_memory = argument & 0x0800 != 0;
        self.synchronize();

        let target = self.ea_begin(bus, ea, size)?;
        let address = match target {
            EaTarget::Memory { address, .. } => address,
            _ => return Err(ExecError::Illegal),
        };
        // The increment comes before the transfer: MOVES An,(An)+ stores the
        // incremented value (M68000PRM, MOVES), and MOVES (An)+,An loads An.
        self.ea_end(target);

        if to_memory {
            let value = if address_register {
                self.registers.a[register]
            } else {
                self.registers.d[register]
            };
            let fc = self.alternate_space(self.control.dfc);
            self.write_sized_fc(bus, address, size, value, fc)?;
        } else {
            let fc = self.alternate_space(self.control.sfc);
            let value = self.read_sized_fc(bus, address, size, fc)?;
            if address_register {
                self.registers.a[register] = size.sign_extend(value);
            } else {
                let destination = &mut self.registers.d[register];
                *destination = (*destination & !size.mask()) | (value & size.mask());
            }
        }
        Ok(())
    }

    /// The function code with which `MOVES` makes its access. The 68040 takes the
    /// program spaces for the data spaces (M68040UM 3.2.5).
    fn alternate_space(&self, code: u8) -> crate::bus::FunctionCode {
        crate::bus::FunctionCode(match code & 7 {
            code @ (2 | 6) if self.is_68040() => code ^ 3,
            code => code,
        })
    }

    fn read_sized_fc(
        &mut self,
        bus: &mut impl Bus,
        address: u32,
        size: Size,
        fc: crate::bus::FunctionCode,
    ) -> Result<u32, crate::bus::BusErrorKind> {
        match size {
            Size::Byte => {
                let value = self.read8(bus, fc, address)?;
                self.charge(4);
                Ok(u32::from(value))
            }
            Size::Word => {
                let value = self.read16(bus, fc, address)?;
                self.charge(4);
                Ok(u32::from(value))
            }
            Size::Long => {
                let value = self.read32(bus, fc, address)?;
                self.charge(8);
                Ok(value)
            }
        }
    }

    fn write_sized_fc(
        &mut self,
        bus: &mut impl Bus,
        address: u32,
        size: Size,
        value: u32,
        fc: crate::bus::FunctionCode,
    ) -> Result<(), crate::bus::BusErrorKind> {
        match size {
            Size::Byte => {
                self.write8(bus, fc, address, value as u8)?;
                self.charge(4);
            }
            Size::Word => {
                self.write16(bus, fc, address, value as u16)?;
                self.charge(4);
            }
            Size::Long => {
                self.write32(bus, fc, address, value)?;
                self.charge(8);
            }
        }
        Ok(())
    }
}
