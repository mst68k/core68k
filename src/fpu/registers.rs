//! FPU register file: FP0-FP7, FPCR, FPSR and FPIAR.

use super::extended::Extended80;
use super::round::{Precision, RoundingMode};

/// FPSR exception-status (EXC) bits.
pub mod exception {
    /// Branch/set on unordered.
    pub const BSUN: u8 = 0x80;
    /// Signaling NaN.
    pub const SNAN: u8 = 0x40;
    /// Operand error.
    pub const OPERR: u8 = 0x20;
    /// Overflow.
    pub const OVERFLOW: u8 = 0x10;
    /// Underflow.
    pub const UNDERFLOW: u8 = 0x08;
    /// Divide by zero.
    pub const DIVIDE_BY_ZERO: u8 = 0x04;
    /// Inexact decimal input.
    pub const INEXACT_DECIMAL: u8 = 0x01;
    /// Inexact binary operation.
    pub const INEXACT: u8 = 0x02;
}

/// FPSR accrued exception (AEXC) bits.
pub mod accrued {
    /// Invalid operation.
    pub const INVALID: u8 = 0x80;
    /// Overflow.
    pub const OVERFLOW: u8 = 0x40;
    /// Underflow.
    pub const UNDERFLOW: u8 = 0x20;
    /// Divide by zero.
    pub const DIVIDE_BY_ZERO: u8 = 0x10;
    /// Inexact.
    pub const INEXACT: u8 = 0x08;
}

/// FPSR condition code bits (byte 3).
pub mod condition {
    /// Not-a-number.
    pub const NAN: u8 = 0x01;
    /// Negative.
    pub const N: u8 = 0x08;
    /// Zero.
    pub const Z: u8 = 0x04;
    /// Infinity.
    pub const I: u8 = 0x02;
}

/// The MC68881 register file.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct FpuRegisters {
    /// Floating-point data registers FP0-FP7.
    pub fp: [Extended80; 8],
    /// Floating-point control register.
    pub fpcr: u32,
    /// Floating-point status register.
    pub fpsr: u32,
    /// Floating-point instruction address register.
    pub fpiar: u32,
}

impl FpuRegisters {
    /// A register file in its reset (null) state.
    pub const fn new() -> Self {
        Self {
            fp: [Extended80::ZERO; 8],
            fpcr: 0,
            fpsr: 0,
            fpiar: 0,
        }
    }

    /// Restore the reset state: nonsignaling NaNs in the data registers, zeros in
    /// FPCR/FPSR/FPIAR. The NaN is the one that the FPU makes itself.
    pub fn reset(&mut self) {
        let nan = super::arith::default_nan();
        self.fp = [nan; 8];
        self.fpcr = 0;
        self.fpsr = 0;
        self.fpiar = 0;
    }

    /// FPCR rounding mode (bits 5-4).
    pub const fn rounding_mode(self) -> RoundingMode {
        match (self.fpcr >> 4) & 3 {
            0 => RoundingMode::Nearest,
            1 => RoundingMode::Zero,
            2 => RoundingMode::MinusInfinity,
            _ => RoundingMode::PlusInfinity,
        }
    }

    /// Set the FPCR rounding mode.
    pub fn set_rounding_mode(&mut self, mode: RoundingMode) {
        let bits = match mode {
            RoundingMode::Nearest => 0,
            RoundingMode::Zero => 1,
            RoundingMode::MinusInfinity => 2,
            RoundingMode::PlusInfinity => 3,
        };
        self.fpcr = (self.fpcr & !0x0030) | (bits << 4);
    }

    /// FPCR rounding precision (bits 7-6).
    pub const fn precision(self) -> Precision {
        match (self.fpcr >> 6) & 3 {
            1 => Precision::Single,
            2 => Precision::Double,
            _ => Precision::Extended,
        }
    }

    /// Set the FPCR rounding precision.
    pub fn set_precision(&mut self, precision: Precision) {
        let bits = match precision {
            Precision::Extended => 0,
            Precision::Single | Precision::SingleMantissa => 1,
            Precision::Double => 2,
        };
        self.fpcr = (self.fpcr & !0x00C0) | (bits << 6);
    }

    /// The FPSR condition code byte.
    pub const fn condition_codes(self) -> u8 {
        (self.fpsr >> 24) as u8
    }

    /// Replace the FPSR condition code byte.
    pub fn set_condition_codes(&mut self, codes: u8) {
        self.fpsr = (self.fpsr & 0x00FF_FFFF) | (u32::from(codes) << 24);
    }

    /// The FPSR exception status byte.
    pub const fn exception_status(self) -> u8 {
        (self.fpsr >> 8) as u8
    }

    /// The FPSR accrued exception byte.
    pub const fn accrued_exception(self) -> u8 {
        self.fpsr as u8
    }

    /// OR exception bits into the accrued byte.
    pub fn accrue(&mut self, bits: u8) {
        self.fpsr |= u32::from(bits);
    }

    /// Record exception-status bits and update the accrued byte with the
    /// IEEE combinations defined by the 68881 (M68000PRM 1.2.3.4). BSUN counts
    /// as invalid: the conditional instructions' pages say so.
    pub fn raise_exception(&mut self, bits: u8) {
        self.fpsr |= u32::from(bits) << 8;
        let mut accumulated = 0u8;
        if bits & (exception::BSUN | exception::SNAN | exception::OPERR) != 0 {
            accumulated |= accrued::INVALID;
        }
        if bits & exception::OVERFLOW != 0 {
            accumulated |= accrued::OVERFLOW;
        }
        let underflow = exception::UNDERFLOW | exception::INEXACT;
        if bits & underflow != 0 && self.exception_status() & underflow == underflow {
            accumulated |= accrued::UNDERFLOW;
        }
        if bits & exception::DIVIDE_BY_ZERO != 0 {
            accumulated |= accrued::DIVIDE_BY_ZERO;
        }
        if bits & (exception::INEXACT | exception::INEXACT_DECIMAL | exception::OVERFLOW) != 0 {
            accumulated |= accrued::INEXACT;
        }
        self.fpsr |= u32::from(accumulated);
    }

    /// The FPSR quotient byte (bits 23-16).
    pub const fn quotient(self) -> u8 {
        (self.fpsr >> 16) as u8
    }

    /// Set the FPSR quotient byte.
    pub fn set_quotient(&mut self, value: u8) {
        self.fpsr = (self.fpsr & 0xFF00_FFFF) | (u32::from(value) << 16);
    }

    /// FPCR exception enable byte.
    pub const fn exception_enable(self) -> u8 {
        (self.fpcr >> 8) as u8
    }

    /// The vector of the trap the current status and enable bytes call for.
    /// When several are due the highest bit of the status byte wins.
    ///
    /// An overflow whose own trap is off counts as inexact, even when its
    /// status bits do not say so (MC68881 User's Manual, 6.1.7).
    pub const fn trap_vector(self) -> Option<u8> {
        self.trap_vector_among(self.exception_enable())
    }

    /// The same with only the traps of `enabled`.
    pub const fn trap_vector_among(self, enabled: u8) -> Option<u8> {
        let mut due = self.exception_status() & enabled;
        if due == 0 && self.exception_status() & exception::OVERFLOW != 0 {
            due = enabled & (exception::INEXACT | exception::INEXACT_DECIMAL);
        }
        Some(match due.leading_zeros() {
            0 => 48,     // BSUN
            1 => 54,     // SNAN
            2 => 52,     // OPERR
            3 => 53,     // OVFL
            4 => 51,     // UNFL
            5 => 50,     // DZ
            6 | 7 => 49, // INEX2, INEX1
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_exact_overflow_takes_the_inexact_trap() {
        let mut registers = FpuRegisters::new();
        registers.raise_exception(exception::OVERFLOW);
        for (enabled, vector) in [
            (0x02, Some(49)),
            (0x12, Some(53)),
            (0x10, Some(53)),
            (0x08, None),
        ] {
            registers.fpcr = enabled << 8;
            assert_eq!(registers.trap_vector(), vector, "{enabled:02X}");
        }
    }

    #[test]
    fn fpcr_fields() {
        let mut registers = FpuRegisters::new();
        assert_eq!(registers.rounding_mode(), RoundingMode::Nearest);
        assert_eq!(registers.precision(), Precision::Extended);
        registers.set_rounding_mode(RoundingMode::MinusInfinity);
        registers.set_precision(Precision::Single);
        assert_eq!(registers.rounding_mode(), RoundingMode::MinusInfinity);
        assert_eq!(registers.precision(), Precision::Single);
        assert_eq!(registers.fpcr & 0x00F0, 0x0060);
    }

    #[test]
    fn fpsr_fields() {
        let mut registers = FpuRegisters::new();
        registers.raise_exception(exception::INEXACT | exception::OVERFLOW);
        assert_eq!(registers.exception_status(), 0x12);
        assert_eq!(registers.accrued_exception(), 0x48);
        registers.set_condition_codes(condition::N | condition::Z);
        assert_eq!(registers.condition_codes(), 0x0C);
        assert_eq!(registers.fpsr >> 24, 0x0C);
    }

    #[test]
    fn accrued_bits_follow_the_manuals_equations() {
        for (status, accrued) in [
            (exception::BSUN, 0x80),
            (exception::SNAN, 0x80),
            (exception::OPERR, 0x80),
            (exception::OVERFLOW, 0x48),
            (exception::UNDERFLOW, 0),
            (exception::UNDERFLOW | exception::INEXACT, 0x28),
            (exception::DIVIDE_BY_ZERO, 0x10),
            (exception::INEXACT, 0x08),
            (exception::INEXACT_DECIMAL, 0x08),
        ] {
            let mut registers = FpuRegisters::new();
            registers.raise_exception(status);
            assert_eq!(registers.fpsr, u32::from(status) << 8 | accrued);
        }
        // Underflow and inexact may be noted one after the other.
        let mut registers = FpuRegisters::new();
        registers.raise_exception(exception::INEXACT);
        registers.raise_exception(exception::UNDERFLOW);
        assert_eq!(registers.accrued_exception(), 0x28);
    }

    #[test]
    fn each_exception_class_has_its_own_vector() {
        let mut registers = FpuRegisters::new();
        registers.fpsr = 0xFF00;
        assert_eq!(registers.trap_vector(), None);
        // Enabling one more class from the bottom up raises the priority.
        let mut enable = 0;
        for (bit, vector) in [49, 49, 50, 51, 53, 52, 54, 48].into_iter().enumerate() {
            registers.fpcr = 0x100 << bit;
            assert_eq!(registers.trap_vector(), Some(vector));
            enable |= 0x100 << bit;
            registers.fpcr = enable;
            assert_eq!(registers.trap_vector(), Some(vector));
        }
        registers.fpsr = 0;
        assert_eq!(registers.trap_vector(), None);
    }
}
