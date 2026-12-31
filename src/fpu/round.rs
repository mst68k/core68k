//! Rounding modes and precision control shared by FPU operations.

/// IEEE rounding modes selected by the FPCR.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RoundingMode {
    /// Round to nearest, ties to even.
    Nearest,
    /// Truncate toward zero.
    Zero,
    /// Round toward minus infinity.
    MinusInfinity,
    /// Round toward plus infinity.
    PlusInfinity,
}

/// FPCR rounding precision.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Precision {
    /// 24-bit significand.
    Single,
    /// 53-bit significand.
    Double,
    /// 64-bit significand (the default).
    Extended,
    /// 24-bit significand with the range of `Extended`. Only FSGLMUL and
    /// FSGLDIV round this way; FPCR cannot select it.
    SingleMantissa,
}

impl Precision {
    /// Number of significand bits, including the integer bit.
    pub const fn bits(self) -> u32 {
        match self {
            Self::Single | Self::SingleMantissa => 24,
            Self::Double => 53,
            Self::Extended => 64,
        }
    }

    /// The biased `Extended80` exponents of the smallest and the largest
    /// normal numbers.
    pub const fn exponent_range(self) -> (i32, i32) {
        match self {
            Self::Single => (0x3F81, 0x407E),
            Self::Double => (0x3C01, 0x43FE),
            Self::Extended | Self::SingleMantissa => (0, 0x7FFE),
        }
    }
}

/// Round a normalized mantissa (integer bit at bit 63) to `precision` bits.
///
/// Returns the rounded mantissa with its integer bit at bit
/// `precision.bits() - 1`, the exponent increment when rounding overflowed
/// into the next binade, and whether any bit was discarded.
pub fn round_mantissa(
    mantissa: u64,
    sign: bool,
    precision: Precision,
    mode: RoundingMode,
) -> (u64, i32, bool) {
    let keep = precision.bits();
    if keep >= 64 {
        return (mantissa, 0, false);
    }
    let shift = 64 - keep;
    let kept = mantissa >> shift;
    let discarded = mantissa & ((1u64 << shift) - 1);
    let half = 1u64 << (shift - 1);
    let round_up = match mode {
        RoundingMode::Nearest => discarded > half || (discarded == half && kept & 1 == 1),
        RoundingMode::Zero => false,
        RoundingMode::PlusInfinity => !sign && discarded != 0,
        RoundingMode::MinusInfinity => sign && discarded != 0,
    };
    let mut result = kept;
    let mut exponent_delta = 0;
    if round_up {
        result += 1;
        if result == 1u64 << keep {
            result >>= 1;
            exponent_delta = 1;
        }
    }
    (result, exponent_delta, discarded != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_ties_to_even() {
        // Exact halfway between two single values.
        let mantissa = 0x8000_0080_0000_0000;
        let (_, _, inexact) =
            round_mantissa(mantissa, false, Precision::Single, RoundingMode::Nearest);
        assert!(inexact);
        // Rounds up to the odd neighbour when the kept value is odd.
        let mantissa = 0x8000_0180_0000_0000;
        let (rounded, _, _) =
            round_mantissa(mantissa, false, Precision::Single, RoundingMode::Nearest);
        assert_eq!(rounded, 0x800002);
    }

    #[test]
    fn directed_rounding() {
        let mantissa = 0x8000_0080_0000_0000;
        let (down, _, _) = round_mantissa(mantissa, false, Precision::Single, RoundingMode::Zero);
        assert_eq!(down, 0x800000);
        let (up, _, _) = round_mantissa(
            mantissa,
            false,
            Precision::Single,
            RoundingMode::PlusInfinity,
        );
        assert_eq!(up, 0x800001);
        let (neg_up, _, _) = round_mantissa(
            mantissa,
            true,
            Precision::Single,
            RoundingMode::PlusInfinity,
        );
        assert_eq!(neg_up, 0x800000);
        let (neg_down, _, _) = round_mantissa(
            mantissa,
            true,
            Precision::Single,
            RoundingMode::MinusInfinity,
        );
        assert_eq!(neg_down, 0x800001);
    }
}
