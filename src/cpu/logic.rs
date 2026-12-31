//! `AND`, `OR`, `EOR`, `NOT` and their immediate forms.

use crate::bus::Bus;

use super::ea::{Ea, EaTarget};
use super::{flags, Cpu, ExecError, Model, Size};

/// The three symmetric bitwise operations.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum LogicOp {
    And,
    Or,
    Eor,
}

impl LogicOp {
    const fn apply(self, a: u32, b: u32) -> u32 {
        match self {
            Self::And => a & b,
            Self::Or => a | b,
            Self::Eor => a ^ b,
        }
    }
}

const fn data_size(opmode: u16) -> Size {
    match opmode & 3 {
        0 => Size::Byte,
        1 => Size::Word,
        _ => Size::Long,
    }
}

impl<M: Model> Cpu<M> {
    /// `AND <ea>,Dn` / `AND Dn,<ea>`.
    #[inline(never)]
    pub(super) fn execute_and(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<(), ExecError> {
        self.execute_logic_group(bus, opcode, LogicOp::And)
    }

    /// `OR <ea>,Dn` / `OR Dn,<ea>`.
    #[inline(never)]
    pub(super) fn execute_or(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<(), ExecError> {
        self.execute_logic_group(bus, opcode, LogicOp::Or)
    }

    /// `EOR Dn,<ea>` (the other `$B` opcodes are `CMP`/`CMPM`).
    #[inline(never)]
    pub(super) fn execute_eor(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<(), ExecError> {
        let opmode = (opcode >> 6) & 7;
        if !(4..=6).contains(&opmode) {
            return Err(ExecError::Illegal);
        }
        self.execute_logic_group(bus, opcode, LogicOp::Eor)
    }

    /// `NOT <ea>`.
    #[inline(never)]
    pub(super) fn execute_not(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<(), ExecError> {
        let size = data_size((opcode >> 6) & 3);
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        if !ea.is_data_alterable() {
            return Err(ExecError::Illegal);
        }
        self.logic_to_ea(bus, ea, size, 0, LogicOp::Eor, true)
    }

    /// `ORI`/`ANDI`/`EORI #imm,<ea>`.
    #[inline(never)]
    pub(super) fn execute_immediate_logic(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
        op: LogicOp,
    ) -> Result<(), ExecError> {
        if opcode == 0x003C || opcode == 0x007C {
            return self.execute_immediate_special(bus, opcode, LogicOp::Or);
        }
        if opcode == 0x023C || opcode == 0x027C {
            return self.execute_immediate_special(bus, opcode, LogicOp::And);
        }
        if opcode == 0x0A3C || opcode == 0x0A7C {
            return self.execute_immediate_special(bus, opcode, LogicOp::Eor);
        }

        let size = match (opcode >> 6) & 3 {
            0 => Size::Byte,
            1 => Size::Word,
            2 => Size::Long,
            _ => return Err(ExecError::Illegal),
        };
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        if !ea.is_data_alterable() {
            return Err(ExecError::Illegal);
        }
        let immediate = match size {
            Size::Byte => u32::from(self.fetch_word(bus)? & 0x00FF),
            Size::Word => u32::from(self.fetch_word(bus)?),
            Size::Long => self.fetch_long(bus)?,
        };
        self.logic_to_ea(bus, ea, size, immediate, op, false)
    }

    #[inline(never)]
    fn execute_logic_group(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
        op: LogicOp,
    ) -> Result<(), ExecError> {
        let opmode = (opcode >> 6) & 7;
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        let register = ((opcode >> 9) & 7) as usize;

        match opmode {
            // <op> <ea>,Dn
            0..=2 => {
                let size = data_size(opmode);
                if !ea.is_data() {
                    return Err(ExecError::Illegal);
                }
                let source = self.ea_read(bus, ea, size)?;
                let destination = self.registers.d[register];
                let result = op.apply(destination, source);
                let ccr = flags::logic_flags(result, size, self.registers.sr.ccr());
                self.registers.d[register] = (destination & !size.mask()) | (result & size.mask());
                self.registers.sr.set_ccr(ccr);
                if matches!(size, Size::Long) {
                    let cycles = if matches!(ea, Ea::Dn(_) | Ea::An(_) | Ea::Imm) {
                        4
                    } else {
                        2
                    };
                    self.idle_after_prefetch(bus, cycles)?;
                }
                Ok(())
            }
            // <op> Dn,<ea>
            4..=6 => {
                let size = data_size(opmode);
                // Only EOR has Dn,Dn here: AND and OR have it above, as
                // <ea>,Dn, and leave these opcodes to ABCD, EXG and others.
                if !ea.is_data_alterable() || (op != LogicOp::Eor && matches!(ea, Ea::Dn(_))) {
                    return Err(ExecError::Illegal);
                }
                let source = self.registers.d[register];
                self.logic_to_ea(bus, ea, size, source, op, false)
            }
            _ => Err(ExecError::Illegal),
        }
    }

    /// Apply `destination = destination <op> value` to an EA.
    ///
    /// `negate` is used by `NOT`, which computes `!destination` instead.
    fn logic_to_ea(
        &mut self,
        bus: &mut impl Bus,
        ea: Ea,
        size: Size,
        value: u32,
        op: LogicOp,
        negate: bool,
    ) -> Result<(), ExecError> {
        let target = self.ea_begin(bus, ea, size)?;
        match target {
            EaTarget::DataRegister(register) => {
                let destination = self.registers.d[register as usize];
                let result = if negate {
                    !destination
                } else {
                    op.apply(destination, value)
                };
                let ccr = flags::logic_flags(result, size, self.registers.sr.ccr());
                self.registers.d[register as usize] =
                    (destination & !size.mask()) | (result & size.mask());
                self.registers.sr.set_ccr(ccr);
                if matches!(size, Size::Long) {
                    let cycles = if negate { 2 } else { 4 };
                    self.idle_after_prefetch(bus, cycles)?;
                }
            }
            EaTarget::AddressRegister(_) => return Err(ExecError::Illegal),
            EaTarget::Memory { address, .. } => {
                let destination = match self.read_sized(bus, address, size) {
                    Ok(value) => value,
                    Err(error) => {
                        self.ea_abandon(target, size, error);
                        return Err(error.into());
                    }
                };
                let result = if negate {
                    !destination
                } else {
                    op.apply(destination, value)
                };
                let ccr = flags::logic_flags(result, size, self.registers.sr.ccr());
                self.registers.sr.set_ccr(ccr);
                self.prefetch_during_internal(bus)?;
                let written = self.write_rmw(bus, address, size, result);
                self.ea_end(target);
                written?;
            }
        }
        Ok(())
    }

    #[inline(never)]
    fn execute_immediate_special(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
        op: LogicOp,
    ) -> Result<(), ExecError> {
        let to_sr = opcode & 0x0040 != 0;
        if to_sr && !self.registers.sr.supervisor() {
            return Err(ExecError::Privilege);
        }
        let immediate = self.fetch_word(bus)?;
        if to_sr {
            // The first refill runs in the old mode, before SR changes.
            self.flush_extension_prefetch(bus)?;
            let old_bits = self.registers.sr.bits();
            let new_bits = op.apply(u32::from(old_bits), u32::from(immediate)) as u16;
            self.registers.set_sr(self.implemented_sr(new_bits));
        } else {
            let mut ccr = self.registers.sr.ccr();
            let bits = op.apply(u32::from(ccr.bits()), u32::from(immediate as u8)) as u8;
            ccr = super::sr::Ccr::from_bits(bits);
            self.registers.sr.set_ccr(ccr);
        }
        self.flush_extension_prefetch(bus)?;
        self.idle(bus, 8);
        self.restart_prefetch_discard(bus, 0)?;
        Ok(())
    }
}
