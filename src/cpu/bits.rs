//! Bit test and bit manipulation instructions.

use crate::bus::Bus;

use super::ea::{Ea, EaTarget};
use super::{Cpu, ExecError, Model, Size};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BitOp {
    Test,
    Change,
    Clear,
    Set,
}

impl BitOp {
    const fn decode(bits: u16) -> Self {
        match bits & 3 {
            0 => Self::Test,
            1 => Self::Change,
            2 => Self::Clear,
            _ => Self::Set,
        }
    }

    const fn apply(self, value: u32, mask: u32) -> u32 {
        match self {
            Self::Test => value,
            Self::Change => value ^ mask,
            Self::Clear => value & !mask,
            Self::Set => value | mask,
        }
    }
}

impl<M: Model> Cpu<M> {
    /// Decode and execute `BTST`/`BCHG`/`BCLR`/`BSET`.
    #[inline(never)]
    pub(super) fn execute_bit(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<(), ExecError> {
        let dynamic = opcode & 0x0100 != 0;
        let operation = BitOp::decode(opcode >> 6);
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        let bit = if dynamic {
            self.registers.d[((opcode >> 9) & 7) as usize]
        } else {
            u32::from(self.fetch_word(bus)?)
        };

        if matches!(ea, Ea::Imm) {
            // Only BTST Dn,#data may test the immediate word.
            if operation != BitOp::Test || !dynamic {
                return Err(ExecError::Illegal);
            }
            let value = u32::from(self.fetch_word(bus)?);
            let original = value & (1u32 << (bit & 7)) != 0;
            let mut ccr = self.registers.sr.ccr();
            ccr.set_z(!original);
            self.registers.sr.set_ccr(ccr);
            self.idle_after_prefetch(bus, 2)?;
            return Ok(());
        }

        match ea {
            Ea::Dn(register) => {
                let value = self.registers.d[register as usize];
                let mask = 1u32 << (bit & 31);
                let original = value & mask != 0;
                self.registers.d[register as usize] = operation.apply(value, mask);
                let mut ccr = self.registers.sr.ccr();
                ccr.set_z(!original);
                self.registers.sr.set_ccr(ccr);
                let base = match operation {
                    BitOp::Test | BitOp::Change | BitOp::Set => 2,
                    BitOp::Clear => 4,
                };
                let high_bit = operation != BitOp::Test && bit & 31 >= 16;
                self.idle_after_prefetch(bus, base + if high_bit { 2 } else { 0 })?;
                Ok(())
            }
            Ea::An(_) | Ea::Imm => Err(ExecError::Illegal),
            Ea::PcDisp16 | Ea::PcIndex if operation != BitOp::Test => Err(ExecError::Illegal),
            _ => {
                let target = self.ea_begin(bus, ea, Size::Byte)?;
                let address = match target {
                    EaTarget::Memory { address, .. } => address,
                    _ => return Err(ExecError::Illegal),
                };
                let value = match self.read_sized(bus, address, Size::Byte) {
                    Ok(value) => value,
                    Err(error) => {
                        self.ea_abandon(target, Size::Byte, error);
                        return Err(error.into());
                    }
                };
                let mask = 1u32 << (bit & 7);
                let original = value & mask != 0;
                let mut ccr = self.registers.sr.ccr();
                ccr.set_z(!original);
                self.registers.sr.set_ccr(ccr);
                let result = operation.apply(value, mask);
                if operation == BitOp::Test {
                    self.ea_end(target);
                    return Ok(());
                }
                self.prefetch_during_internal(bus)?;
                let written = self.write_sized(bus, address, Size::Byte, result);
                self.ea_end(target);
                written?;
                Ok(())
            }
        }
    }
}
