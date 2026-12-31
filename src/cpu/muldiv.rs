//! `MULU`, `MULS`, `DIVU`, `DIVS`.

use crate::bus::Bus;

use super::ea::Ea;
use super::exceptions::Exception;
use super::sr::Ccr;
use super::{Cpu, ExecError, Model, Size};

/// Standard 68000 operand-read time for an effective address.
fn ea_read_cycles(ea: Ea) -> u32 {
    match ea {
        Ea::Dn(_) | Ea::An(_) => 0,
        Ea::Indirect(_) | Ea::PostInc(_) | Ea::Imm => 4,
        Ea::PreDec(_) => 6,
        Ea::Disp16(_) | Ea::AbsW | Ea::PcDisp16 => 8,
        Ea::Index(_) | Ea::PcIndex => 10,
        Ea::AbsL => 12,
    }
}

/// 68000 unsigned-division execution cycles for a 32/16 divide.
fn divu_cycles(dividend: u32, divisor: u16) -> u32 {
    if divisor == 0 {
        return 0;
    }
    if (dividend >> 16) >= u32::from(divisor) {
        return 6; // overflow
    }
    let mut microcycles = 38u32;
    let shifted_divisor = u32::from(divisor) << 16;
    let mut remainder = dividend;
    for _ in 0..15 {
        let previous = remainder;
        remainder <<= 1;
        if previous & 0x8000_0000 != 0 {
            remainder = remainder.wrapping_sub(shifted_divisor);
        } else {
            microcycles += 2;
            if remainder >= shifted_divisor {
                remainder -= shifted_divisor;
                microcycles -= 1;
            }
        }
    }
    microcycles * 2 - 4
}

/// 68000 signed-division execution cycles for a 32/16 divide.
fn divs_cycles(dividend: i32, divisor: i16) -> u32 {
    if divisor == 0 {
        return 0;
    }
    let divisor_magnitude = u32::from(divisor.unsigned_abs());
    let dividend_magnitude = dividend.unsigned_abs();
    let mut microcycles = 6u32;
    if dividend < 0 {
        microcycles += 1;
    }
    if (dividend_magnitude >> 16) >= divisor_magnitude {
        // Overflow it can see at once. A quotient that only has no room for its
        // sign takes the full time.
        return (microcycles + 2) * 2 - 4;
    }
    let mut quotient = dividend_magnitude / divisor_magnitude;
    microcycles += 55;
    if divisor >= 0 {
        if dividend >= 0 {
            microcycles -= 1;
        } else {
            microcycles += 1;
        }
    }
    for _ in 0..15 {
        if quotient & 0x8000 == 0 {
            microcycles += 1;
        }
        quotient <<= 1;
    }
    microcycles * 2 - 4
}

impl<M: Model> Cpu<M> {
    /// `MULU <ea>,Dn`.
    #[inline(never)]
    pub(super) fn execute_mulu(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        if !ea.is_data() {
            return Err(ExecError::Illegal);
        }
        let source = self.ea_read(bus, ea, Size::Word)? & 0xFFFF;
        let register = ((opcode >> 9) & 7) as usize;
        let result = (self.registers.d[register] & 0xFFFF).wrapping_mul(source);
        self.registers.d[register] = result;
        self.set_mul_flags(result);
        self.finish_instruction(bus, 38 + 2 * source.count_ones() + ea_read_cycles(ea))?;
        Ok(())
    }

    /// `MULS <ea>,Dn`.
    #[inline(never)]
    pub(super) fn execute_muls(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        if !ea.is_data() {
            return Err(ExecError::Illegal);
        }
        let source = self.ea_read(bus, ea, Size::Word)? as u16 as i16 as i32;
        let register = ((opcode >> 9) & 7) as usize;
        let destination = self.registers.d[register] as u16 as i16 as i32;
        let result = destination.wrapping_mul(source) as u32;
        self.registers.d[register] = result;
        self.set_mul_flags(result);
        let multiplier = source as u16;
        let booth = (u32::from(multiplier) ^ (u32::from(multiplier) << 1)) & 0xFFFF;
        self.finish_instruction(bus, 38 + 2 * booth.count_ones() + ea_read_cycles(ea))?;
        Ok(())
    }

    /// Set the flags of a quotient that does not fit. M68000PRM leaves N and Z
    /// undefined; the 68000 and 68010 have them as for a negative result.
    fn set_overflow_flags(&self, ccr: &mut Ccr) {
        ccr.set_v(true);
        if !self.is_32_bit() {
            ccr.set_n(true);
            ccr.set_z(false);
        }
    }

    fn set_mul_flags(&mut self, result: u32) {
        let mut ccr = self.registers.sr.ccr();
        ccr.set_n(result & 0x8000_0000 != 0);
        ccr.set_z(result == 0);
        ccr.set_v(false);
        ccr.set_c(false);
        self.registers.sr.set_ccr(ccr);
    }

    /// `DIVU <ea>,Dn`.
    #[inline(never)]
    pub(super) fn execute_divu(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        if !ea.is_data() {
            return Err(ExecError::Illegal);
        }
        let divisor = self.ea_read(bus, ea, Size::Word)? & 0xFFFF;
        if divisor == 0 {
            // The divide microcode clears N/Z/V/C before trapping.
            let mut ccr = self.registers.sr.ccr();
            ccr.set_n(false);
            ccr.set_z(false);
            ccr.set_v(false);
            ccr.set_c(false);
            self.registers.sr.set_ccr(ccr);
            self.idle(bus, 8);
            return Err(ExecError::Exception(Exception::ZeroDivide));
        }
        let register = ((opcode >> 9) & 7) as usize;
        let dividend = self.registers.d[register];
        let quotient = dividend / divisor;
        let remainder = dividend % divisor;
        let mut ccr = self.registers.sr.ccr();
        ccr.set_c(false);
        if quotient > 0xFFFF {
            self.set_overflow_flags(&mut ccr);
        } else {
            ccr.set_v(false);
            ccr.set_n(quotient & 0x8000 != 0);
            ccr.set_z(quotient == 0);
            self.registers.d[register] = (remainder << 16) | quotient;
        }
        self.registers.sr.set_ccr(ccr);
        let ea_cycles = ea_read_cycles(ea);
        let total = divu_cycles(dividend, divisor as u16) + 4 + ea_cycles;
        self.finish_instruction_idle_first(bus, total)?;
        Ok(())
    }

    /// `DIVS <ea>,Dn`.
    #[inline(never)]
    pub(super) fn execute_divs(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        if !ea.is_data() {
            return Err(ExecError::Illegal);
        }
        let divisor = self.ea_read(bus, ea, Size::Word)? as u16 as i16 as i32;
        if divisor == 0 {
            let mut ccr = self.registers.sr.ccr();
            ccr.set_n(false);
            ccr.set_z(false);
            ccr.set_v(false);
            ccr.set_c(false);
            self.registers.sr.set_ccr(ccr);
            self.idle(bus, 8);
            return Err(ExecError::Exception(Exception::ZeroDivide));
        }
        let register = ((opcode >> 9) & 7) as usize;
        let dividend = self.registers.d[register] as i32;
        let quotient = dividend.wrapping_div(divisor);
        let remainder = dividend.wrapping_rem(divisor);
        let overflow =
            (dividend == i32::MIN && divisor == -1) || !(-32768..=32767).contains(&quotient);
        let mut ccr = self.registers.sr.ccr();
        ccr.set_c(false);
        if overflow {
            self.set_overflow_flags(&mut ccr);
        } else {
            ccr.set_v(false);
            ccr.set_n(quotient & 0x8000 != 0);
            ccr.set_z(quotient == 0);
            self.registers.d[register] =
                ((remainder as u16 as u32) << 16) | (quotient as u16 as u32);
        }
        self.registers.sr.set_ccr(ccr);
        let ea_cycles = ea_read_cycles(ea);
        let total = divs_cycles(dividend, divisor as i16) + 4 + ea_cycles;
        self.finish_instruction_idle_first(bus, total)?;
        Ok(())
    }
}

impl<M: Model> Cpu<M> {
    /// 68020 long multiply/divide: opcode word plus a register/size word.
    #[inline(never)]
    pub(super) fn execute_long_muldiv(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        if !self.is_32_bit() {
            return Err(ExecError::Illegal);
        }
        let specification = self.fetch_word(bus)?;
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        if !ea.is_data() {
            return Err(ExecError::Illegal);
        }
        let source = self.ea_read(bus, ea, Size::Long)?;

        let destination = ((specification >> 12) & 7) as usize;
        let signed = specification & 0x0800 != 0;
        let wide = specification & 0x0400 != 0;
        let high_register = (specification & 7) as usize;
        let divide = opcode & 0x0040 != 0;

        if divide {
            self.long_divide(destination, high_register, source, signed, wide)
        } else {
            self.long_multiply(destination, high_register, source, signed, wide)
        }
    }

    fn long_multiply(
        &mut self,
        destination: usize,
        high_register: usize,
        source: u32,
        signed: bool,
        wide: bool,
    ) -> Result<(), ExecError> {
        let left = self.registers.d[destination];
        let product: u64 = if signed {
            (i64::from(left as i32) * i64::from(source as i32)) as u64
        } else {
            u64::from(left) * u64::from(source)
        };
        let low = product as u32;
        let high = (product >> 32) as u32;

        let mut ccr = self.registers.sr.ccr();
        ccr.set_c(false);
        if wide {
            self.registers.d[high_register] = high;
            self.registers.d[destination] = low;
            ccr.set_n(high & 0x8000_0000 != 0);
            ccr.set_z(product == 0);
            ccr.set_v(false);
        } else {
            self.registers.d[destination] = low;
            let overflow = if signed {
                high != if low & 0x8000_0000 != 0 {
                    0xFFFF_FFFF
                } else {
                    0
                }
            } else {
                high != 0
            };
            ccr.set_n(low & 0x8000_0000 != 0);
            ccr.set_z(low == 0);
            ccr.set_v(overflow);
        }
        self.registers.sr.set_ccr(ccr);
        Ok(())
    }

    fn long_divide(
        &mut self,
        destination: usize,
        high_register: usize,
        divisor: u32,
        signed: bool,
        wide: bool,
    ) -> Result<(), ExecError> {
        if divisor == 0 {
            let mut ccr = self.registers.sr.ccr();
            ccr.set_n(false);
            ccr.set_z(false);
            ccr.set_v(false);
            ccr.set_c(false);
            self.registers.sr.set_ccr(ccr);
            return Err(ExecError::Exception(Exception::ZeroDivide));
        }

        let dividend: u64 = if wide {
            (u64::from(self.registers.d[high_register]) << 32)
                | u64::from(self.registers.d[destination])
        } else {
            u64::from(self.registers.d[destination])
        };

        let (quotient, remainder, overflow) = if signed {
            let dividend = if wide {
                dividend as i64
            } else {
                i64::from(dividend as u32 as i32)
            };
            let divisor = i64::from(divisor as i32);
            let quotient = dividend.wrapping_div(divisor);
            let remainder = dividend.wrapping_rem(divisor);
            let overflow = quotient < i64::from(i32::MIN) || quotient > i64::from(i32::MAX);
            (quotient as u32, remainder as u32, overflow)
        } else {
            let quotient = dividend / u64::from(divisor);
            let remainder = dividend % u64::from(divisor);
            let overflow = quotient > u64::from(u32::MAX);
            (quotient as u32, remainder as u32, overflow)
        };

        let mut ccr = self.registers.sr.ccr();
        ccr.set_c(false);
        if overflow {
            ccr.set_v(true);
        } else {
            ccr.set_v(false);
            ccr.set_n(quotient & 0x8000_0000 != 0);
            ccr.set_z(quotient == 0);
            // The quotient goes last: when Dr and Dq are one register, which
            // is how the form without a remainder is encoded, it wins.
            self.registers.d[high_register] = remainder;
            self.registers.d[destination] = quotient;
        }
        self.registers.sr.set_ccr(ccr);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::bus::Bus;
    use crate::cpu::{Cpu, CpuConfig, CpuVariant, FpuVariant, PrefetchModel};
    use crate::test_support::FlatBus;

    fn cpu_at(pc: u32) -> Cpu {
        let mut cpu = Cpu::new(CpuConfig {
            variant: CpuVariant::Mc68020,
            fpu: FpuVariant::None,
            prefetch_model: PrefetchModel::Fast,
        });
        cpu.registers_mut().pc = pc;
        cpu
    }

    #[test]
    fn mulu_long_32bit() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0x4C00).unwrap(); // MULU.L D0,D1
        bus.write_u16(0x102, 0x1000).unwrap(); // Dl=D1, 32-bit, Dh=D0
        let mut cpu = cpu_at(0x100);
        cpu.registers_mut().d[0] = 3;
        cpu.registers_mut().d[1] = 5;
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().d[1], 15);
    }

    #[test]
    fn muls_long_negative() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0x4C00).unwrap();
        bus.write_u16(0x102, 0x1800).unwrap(); // signed, Dl=D1
        let mut cpu = cpu_at(0x100);
        cpu.registers_mut().d[0] = 0xFFFF_FFFF; // -1
        cpu.registers_mut().d[1] = 7;
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().d[1], 0xFFFF_FFF9);
    }

    #[test]
    fn divu_long_32bit() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0x4C40).unwrap(); // DIVU.L D0,D1
        bus.write_u16(0x102, 0x1000).unwrap();
        let mut cpu = cpu_at(0x100);
        cpu.registers_mut().d[0] = 3;
        cpu.registers_mut().d[1] = 10;
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().d[1], 3);
    }

    #[test]
    fn divu_long_64bit_leaves_remainder() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0x4C40).unwrap();
        bus.write_u16(0x102, 0x1402).unwrap(); // size 1, Dq=D1, Dr=D2
        let mut cpu = cpu_at(0x100);
        cpu.registers_mut().d[0] = 2;
        cpu.registers_mut().d[1] = 5;
        cpu.registers_mut().d[2] = 1; // dividend $1_0000_0005
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().d[1], 0x8000_0002);
        assert_eq!(cpu.registers().d[2], 1);
    }

    /// Run `4C00|size` D1 with `specification`; returns D2, D3 and XNZVC.
    fn long_op(opcode: u16, specification: u16, d: [u32; 4], ccr: u16) -> (u32, u32, u16) {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, opcode).unwrap();
        bus.write_u16(0x102, specification).unwrap();
        let mut cpu = cpu_at(0x100);
        cpu.registers_mut().d[..4].copy_from_slice(&d);
        cpu.registers_mut().sr = crate::cpu::StatusRegister::from_bits(0x2700 | ccr);
        cpu.step(&mut bus).unwrap();
        let registers = cpu.registers();
        (registers.d[2], registers.d[3], registers.sr.bits() & 0x1F)
    }

    #[test]
    fn a_64_bit_product_sets_the_condition_codes() {
        const MULS: u16 = 0x2C03; // MULS.L D1,D3:D2
        const MULU: u16 = 0x2403; // MULU.L D1,D3:D2
        let m1 = 0xFFFF_FFFF;
        // X is kept; N and Z describe all 64 bits; V and C are cleared.
        assert_eq!(
            long_op(0x4C01, MULS, [0, m1, 2, 0], 0x17),
            (0xFFFF_FFFE, m1, 0x18)
        );
        assert_eq!(long_op(0x4C01, MULS, [0, 0, 2, 9], 0x1B), (0, 0, 0x14));
        assert_eq!(
            long_op(0x4C01, MULU, [0, m1, m1, 0], 0x07),
            (1, 0xFFFF_FFFE, 0x08)
        );
        // A zero low half is not a zero product, nor its top bit the sign.
        assert_eq!(
            long_op(0x4C01, MULU, [0, 0x1_0000, 0x1_0000, 0], 0x0F),
            (0, 1, 0)
        );
        assert_eq!(
            long_op(0x4C01, MULU, [0, 2, 0x4000_0000, 0], 0x0F),
            (0x8000_0000, 0, 0)
        );
    }

    #[test]
    fn divsl_and_divul_return_the_remainder() {
        let minus = |n: u32| n.wrapping_neg();
        // DIVSL.L D1,D3:D2 with -7 / 2: the remainder has the dividend's sign.
        let (quotient, remainder, _) = long_op(0x4C41, 0x2803, [0, 2, minus(7), 0x1234], 0);
        assert_eq!((quotient, remainder), (minus(3), minus(1)));
        // DIVUL.L D1,D3:D2 with 7 / 2
        let (quotient, remainder, _) = long_op(0x4C41, 0x2003, [0, 2, 7, 0x1234], 0);
        assert_eq!((quotient, remainder), (3, 1));
        // DIVU.L D1,D2 returns only the quotient.
        let (quotient, d3, _) = long_op(0x4C41, 0x2002, [0, 2, 7, 0x1234], 0);
        assert_eq!((quotient, d3), (3, 0x1234));
        // On overflow both registers are left alone.
        let (d2, d3, ccr) = long_op(0x4C41, 0x2803, [0, minus(1), 0x8000_0000, 0x1234], 0);
        assert_eq!((d2, d3, ccr & 2), (0x8000_0000, 0x1234, 2));
    }

    #[test]
    fn integer_division_by_zero_leaves_the_fpu_alone() {
        // DIVU.W D1,D0; DIVS.W D1,D0; DIVU.L D1,D0
        for words in [[0x80C1, 0], [0x81C1, 0], [0x4C41, 0x0000]] {
            let mut bus = FlatBus::new();
            for (address, word) in (0x100..).step_by(2).zip(words) {
                bus.write_u16(address, word).unwrap();
            }
            bus.write_u32(4 * 5, 0x3000).unwrap();
            let mut cpu = Cpu::new(CpuConfig {
                variant: CpuVariant::Mc68020,
                fpu: FpuVariant::Mc68881,
                prefetch_model: PrefetchModel::Fast,
            });
            cpu.registers_mut().pc = 0x100;
            cpu.registers_mut().a[7] = 0x800;
            cpu.registers_mut().d[0] = 7;
            cpu.fpu_mut().fpcr = 0x0400; // divide by zero enabled
            cpu.step(&mut bus).unwrap();
            assert_eq!(cpu.registers().pc, 0x3000, "{words:04X?}");
            assert_eq!(cpu.fpu().fpsr, 0, "{words:04X?}");
        }
    }
}
