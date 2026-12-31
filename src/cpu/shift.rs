//! Shift and rotate instructions (`ASd`, `LSd`, `ROXd`, `ROd`).

use crate::bus::Bus;

use super::ea::{Ea, EaTarget};
use super::sr::Ccr;
use super::{Cpu, ExecError, Model, Size};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ShiftKind {
    Arithmetic,
    Logical,
    RotateExtend,
    Rotate,
}

/// Apply one shift/rotate and return the truncated result plus flags.
///
/// Follows Table 3-18 of the programmer's reference manual, including the
/// special count-zero rules: `C` is cleared for `ASd`/`LSd`/`ROd`, `C = X`
/// for `ROXd`, `X` is preserved, and `N`/`Z` are always set from the result.
fn shift_value(
    kind: ShiftKind,
    left: bool,
    size: Size,
    count: u32,
    value: u32,
    prior: Ccr,
) -> (u32, Ccr) {
    let mask = size.mask();
    let sign = size.sign_bit();
    let mut result = value & mask;
    let mut extend = prior.x();
    let mut carry = false;
    let mut overflow = false;

    if count == 0 {
        let zero_carry = matches!(kind, ShiftKind::RotateExtend) && extend;
        let ccr = Ccr::from_flags(
            prior.x(),
            result & sign != 0,
            result == 0,
            false,
            zero_carry,
        );
        return (result, ccr);
    }

    for _ in 0..count {
        match (kind, left) {
            (ShiftKind::Arithmetic, true) => {
                carry = result & sign != 0;
                result = (result << 1) & mask;
                if (result & sign != 0) != carry {
                    overflow = true;
                }
                extend = carry;
            }
            (ShiftKind::Arithmetic, false) => {
                carry = result & 1 != 0;
                result = (result >> 1) | (result & sign);
                extend = carry;
            }
            (ShiftKind::Logical, true) => {
                carry = result & sign != 0;
                result = (result << 1) & mask;
                extend = carry;
            }
            (ShiftKind::Logical, false) => {
                carry = result & 1 != 0;
                result >>= 1;
                extend = carry;
            }
            (ShiftKind::RotateExtend, true) => {
                carry = result & sign != 0;
                result = ((result << 1) & mask) | u32::from(extend);
                extend = carry;
            }
            (ShiftKind::RotateExtend, false) => {
                carry = result & 1 != 0;
                result = (result >> 1) | if extend { sign } else { 0 };
                extend = carry;
            }
            (ShiftKind::Rotate, true) => {
                carry = result & sign != 0;
                result = ((result << 1) & mask) | u32::from(carry);
            }
            (ShiftKind::Rotate, false) => {
                carry = result & 1 != 0;
                result = (result >> 1) | if carry { sign } else { 0 };
            }
        }
    }

    let extend_out = if matches!(kind, ShiftKind::Rotate) {
        prior.x()
    } else {
        extend
    };
    let ccr = Ccr::from_flags(extend_out, result & sign != 0, result == 0, overflow, carry);
    (result, ccr)
}

impl<M: Model> Cpu<M> {
    /// Decode and execute any `$E`-line shift/rotate instruction.
    #[inline(never)]
    pub(super) fn execute_shift(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        if opcode & 0x00C0 == 0x00C0 {
            // Memory form (word only).
            let kind = match (opcode >> 9) & 3 {
                0 => ShiftKind::Arithmetic,
                1 => ShiftKind::Logical,
                2 => ShiftKind::RotateExtend,
                _ => ShiftKind::Rotate,
            };
            let left = opcode & 0x0100 != 0;
            let ea = Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8)
                .ok_or(ExecError::Illegal)?;
            if matches!(
                ea,
                Ea::Dn(_) | Ea::An(_) | Ea::PcDisp16 | Ea::PcIndex | Ea::Imm
            ) {
                return Err(ExecError::Illegal);
            }
            self.shift_memory(bus, ea, kind, left)
        } else {
            let count_register = ((opcode >> 9) & 7) as usize;
            let left = opcode & 0x0100 != 0;
            let size = match (opcode >> 6) & 3 {
                0 => Size::Byte,
                1 => Size::Word,
                2 => Size::Long,
                _ => return Err(ExecError::Illegal),
            };
            let from_register = opcode & 0x0020 != 0;
            let kind = match (opcode >> 3) & 3 {
                0 => ShiftKind::Arithmetic,
                1 => ShiftKind::Logical,
                2 => ShiftKind::RotateExtend,
                _ => ShiftKind::Rotate,
            };
            let destination = (opcode & 7) as usize;
            let count = if from_register {
                self.registers.d[count_register] & 63
            } else {
                let count = (opcode >> 9) & 7;
                if count == 0 {
                    8
                } else {
                    u32::from(count)
                }
            };

            let value = self.registers.d[destination];
            let prior = self.registers.sr.ccr();
            let (result, ccr) = shift_value(kind, left, size, count, value, prior);
            self.registers.d[destination] = (value & !size.mask()) | (result & size.mask());
            self.registers.sr.set_ccr(ccr);
            let long_extra = if matches!(size, Size::Long) { 2 } else { 0 };
            self.idle_after_prefetch(bus, 2 + long_extra + 2 * count)?;
            Ok(())
        }
    }

    fn shift_memory(
        &mut self,
        bus: &mut impl Bus,
        ea: Ea,
        kind: ShiftKind,
        left: bool,
    ) -> Result<(), ExecError> {
        let size = Size::Word;
        let target = self.ea_begin(bus, ea, size)?;
        let address = match target {
            EaTarget::Memory { address, .. } => address,
            _ => return Err(ExecError::Illegal),
        };
        let value = match self.read_sized(bus, address, size) {
            Ok(value) => value,
            Err(error) => {
                self.ea_abandon(target, size, error);
                return Err(error.into());
            }
        };
        let prior = self.registers.sr.ccr();
        let (result, ccr) = shift_value(kind, left, size, 1, value, prior);
        self.registers.sr.set_ccr(ccr);
        self.prefetch_during_internal(bus)?;
        let written = self.write_sized(bus, address, size, result);
        self.ea_end(target);
        written?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn count_zero_rules() {
        let prior = Ccr::from_flags(true, false, false, false, false); // X set
        let (value, ccr) = shift_value(ShiftKind::Logical, true, Size::Byte, 0, 0x80, prior);
        assert_eq!(value, 0x80);
        assert!(ccr.x());
        assert!(ccr.n());
        assert!(!ccr.z());
        assert!(!ccr.v());
        assert!(!ccr.c(), "AS/LS clear C on a zero count");

        let (_, ccr) = shift_value(ShiftKind::RotateExtend, true, Size::Byte, 0, 0x80, prior);
        assert!(ccr.c(), "ROX sets C = X on a zero count");

        let (_, ccr) = shift_value(ShiftKind::Rotate, true, Size::Byte, 0, 0x80, prior);
        assert!(!ccr.c(), "RO clears C on a zero count");
        assert!(ccr.x(), "RO never touches X");
    }

    #[test]
    fn asl_sets_overflow_when_sign_changes() {
        let prior = Ccr::from_bits(0);
        let (value, ccr) = shift_value(ShiftKind::Arithmetic, true, Size::Byte, 1, 0x40, prior);
        assert_eq!(value, 0x80);
        assert!(ccr.v());
        assert!(ccr.n());
        assert!(!ccr.c());
        assert!(!ccr.x());
    }

    #[test]
    fn roxl_threads_extend_bit() {
        let prior = Ccr::from_flags(false, false, false, false, false);
        let (value, ccr) = shift_value(ShiftKind::RotateExtend, true, Size::Byte, 1, 0x80, prior);
        assert_eq!(value, 0x00);
        assert!(ccr.c());
        assert!(ccr.x());
        assert!(ccr.z());
    }

    #[test]
    fn ror_wraps_and_preserves_x() {
        let prior = Ccr::from_flags(true, false, false, false, false);
        let (value, ccr) = shift_value(ShiftKind::Rotate, false, Size::Byte, 1, 0x01, prior);
        assert_eq!(value, 0x80);
        assert!(ccr.c());
        assert!(ccr.x());
    }

    #[test]
    fn asr_replicates_sign() {
        let prior = Ccr::from_bits(0);
        let (value, ccr) = shift_value(ShiftKind::Arithmetic, false, Size::Byte, 1, 0x81, prior);
        assert_eq!(value, 0xC0);
        assert!(ccr.c());
        assert!(ccr.x());
        assert!(ccr.n());
        assert!(!ccr.v());
    }

    #[test]
    fn asr_past_the_width_shifts_out_the_sign() {
        use crate::cpu::{CpuConfig, CpuVariant, FpuVariant, PrefetchModel};
        // M68000PRM: C is the last bit shifted out, which by then is the sign.
        for variant in [CpuVariant::Mc68000, CpuVariant::Mc68020] {
            let mut bus = crate::test_support::FlatBus::new();
            bus.write_u16(0x100, 0xE220).unwrap(); // ASR.B D1,D0
            let mut cpu: Cpu = Cpu::new(CpuConfig {
                variant,
                fpu: FpuVariant::None,
                prefetch_model: PrefetchModel::Fast,
            });
            cpu.registers_mut().pc = 0x100;
            cpu.registers_mut().d = [0x80, 12, 0, 0, 0, 0, 0, 0];
            cpu.step(&mut bus).unwrap();
            assert_eq!(cpu.registers().d[0], 0xFF);
            assert_eq!(cpu.registers().sr.ccr().bits(), 0x19, "{variant:?}");
        }
    }
}
