//! Conversions between `Extended80` and the single/double formats.
//!
//! All rounding is done on the 64-bit mantissa; no host floating point is
//! used outside tests.

use super::arith::{round_rounded, Rounded};
use super::extended::{Extended80, BIAS, EXPONENT_MAX};
use super::round::{Precision, RoundingMode};

const INTEGER_BIT: u64 = 0x8000_0000_0000_0000;

fn normalize(mut mantissa: u64, mut exponent: i32) -> (u64, i32) {
    if mantissa == 0 {
        return (0, exponent);
    }
    while mantissa & INTEGER_BIT == 0 {
        mantissa <<= 1;
        exponent -= 1;
    }
    (mantissa, exponent)
}

impl Extended80 {
    /// Decode an IEEE single from its raw bits (exact).
    pub fn from_f32_bits(bits: u32) -> Self {
        let sign = bits >> 31 != 0;
        let raw_exponent = ((bits >> 23) & 0xFF) as i32;
        let fraction = u64::from(bits & 0x007F_FFFF);
        if raw_exponent == 0 {
            if fraction == 0 {
                return Self::from_parts(sign, 0, 0);
            }
            let (mantissa, exponent) = normalize(fraction << 40, 1 - 127);
            return Self::from_parts(sign, (exponent + i32::from(BIAS)) as u16, mantissa);
        }
        if raw_exponent == 0xFF {
            if fraction == 0 {
                return Self::infinity(sign);
            }
            return Self::from_parts(sign, EXPONENT_MAX, INTEGER_BIT | (fraction << 40));
        }
        let mantissa = (fraction | 0x0080_0000) << 40;
        Self::from_parts(
            sign,
            (raw_exponent - 127 + i32::from(BIAS)) as u16,
            mantissa,
        )
    }

    /// Decode an IEEE double from its raw bits (exact).
    pub fn from_f64_bits(bits: u64) -> Self {
        let sign = bits >> 63 != 0;
        let raw_exponent = ((bits >> 52) & 0x7FF) as i32;
        let fraction = bits & 0x000F_FFFF_FFFF_FFFF;
        if raw_exponent == 0 {
            if fraction == 0 {
                return Self::from_parts(sign, 0, 0);
            }
            let (mantissa, exponent) = normalize(fraction << 11, 1 - 1023);
            return Self::from_parts(sign, (exponent + i32::from(BIAS)) as u16, mantissa);
        }
        if raw_exponent == 0x7FF {
            if fraction == 0 {
                return Self::infinity(sign);
            }
            return Self::from_parts(sign, EXPONENT_MAX, INTEGER_BIT | (fraction << 11));
        }
        let mantissa = (fraction | 0x0010_0000_0000_0000) << 11;
        Self::from_parts(
            sign,
            (raw_exponent - 1023 + i32::from(BIAS)) as u16,
            mantissa,
        )
    }

    /// Encode as IEEE single bits with the given rounding mode.
    pub fn to_f32_bits(self, mode: RoundingMode) -> u32 {
        self.to_f32_rounded(mode).0
    }

    /// [`to_f32_bits`](Self::to_f32_bits), with the rounded value and what the
    /// rounding did.
    pub fn to_f32_rounded(self, mode: RoundingMode) -> (u32, Rounded) {
        let rounded = round_rounded(self, Precision::Single, mode);
        let bits = rounded.value.ieee_bits(Precision::Single, 8);
        (bits as u32, rounded)
    }

    /// Encode as IEEE double bits with the given rounding mode.
    pub fn to_f64_bits(self, mode: RoundingMode) -> u64 {
        self.to_f64_rounded(mode).0
    }

    /// [`to_f64_bits`](Self::to_f64_bits), with the rounded value and what the
    /// rounding did.
    pub fn to_f64_rounded(self, mode: RoundingMode) -> (u64, Rounded) {
        let rounded = round_rounded(self, Precision::Double, mode);
        let bits = rounded.value.ieee_bits(Precision::Double, 11);
        (bits, rounded)
    }

    /// The bits of a value already rounded to `precision`, in the IEEE format
    /// with an exponent of `width` bits.
    fn ieee_bits(self, precision: Precision, width: u32) -> u64 {
        let fraction_bits = precision.bits() - 1;
        let sign = u64::from(self.sign) << (fraction_bits + width);
        let infinity = ((1 << width) - 1) << fraction_bits;
        if self.is_nan() {
            // Quiet, and cut off to fit (MC68881 User's Manual, 6.1.2).
            let fraction = (self.mantissa << 1) >> (64 - fraction_bits);
            return sign | infinity | 1 << (fraction_bits - 1) | fraction;
        }
        if self.is_infinite() {
            return sign | infinity;
        }
        if self.is_zero() {
            return sign;
        }
        let biased = i32::from(self.exponent) - precision.exponent_range().0 + 1;
        // The integer bit is implicit in a normal number, where it adds one to
        // the exponent field, and shifted away from there in a denormal.
        let mantissa = self.mantissa >> (64 - precision.bits());
        if biased > 0 {
            sign | (((biased as u64 - 1) << fraction_bits) + mantissa)
        } else {
            sign | mantissa >> (1 - biased)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_round_trip() {
        for value in [1.0f32, -2.5, 0.0, -0.0, 3.4e38, 1.0e-30, 1234.5678] {
            let extended = Extended80::from_f32_bits(value.to_bits());
            assert_eq!(extended.to_f32_bits(RoundingMode::Nearest), value.to_bits());
        }
    }

    #[test]
    fn double_round_trip() {
        for value in [
            1.0f64,
            -2.5,
            0.0,
            -0.0,
            1.0e300,
            f64::MIN_POSITIVE,
            1234.5678,
        ] {
            let extended = Extended80::from_f64_bits(value.to_bits());
            assert_eq!(extended.to_f64_bits(RoundingMode::Nearest), value.to_bits());
        }
    }

    #[test]
    fn halfway_rounds_by_mode() {
        // 1 + 2^-24: exactly halfway between 1.0 and the next single.
        let value = Extended80::from_parts(false, BIAS, 0x8000_0080_0000_0000);
        assert_eq!(value.to_f32_bits(RoundingMode::Nearest), 1.0f32.to_bits());
        assert_eq!(value.to_f32_bits(RoundingMode::Zero), 1.0f32.to_bits());
        assert_eq!(
            value.to_f32_bits(RoundingMode::PlusInfinity),
            1.0f32.to_bits() + 1
        );
        let negative = Extended80::from_parts(true, BIAS, 0x8000_0080_0000_0000);
        assert_eq!(
            negative.to_f32_bits(RoundingMode::MinusInfinity),
            (-1.0f32).to_bits() + 1
        );
    }

    #[test]
    fn specials_convert() {
        let infinity = Extended80::infinity(false);
        assert_eq!(
            infinity.to_f32_bits(RoundingMode::Nearest),
            f32::INFINITY.to_bits()
        );
        assert_eq!(
            infinity.to_f64_bits(RoundingMode::Nearest),
            f64::INFINITY.to_bits()
        );
        let nan = Extended80::from_parts(false, EXPONENT_MAX, 0xC000_0000_0000_0000);
        assert!(f32::from_bits(nan.to_f32_bits(RoundingMode::Nearest)).is_nan());
        assert!(f64::from_bits(nan.to_f64_bits(RoundingMode::Nearest)).is_nan());
    }

    #[test]
    fn denormal_outputs() {
        let smallest_single = Extended80::from_f64_bits(2f64.powi(-149).to_bits());
        assert_eq!(smallest_single.to_f32_bits(RoundingMode::Nearest), 1);
        let half = Extended80::from_f64_bits(2f64.powi(-150).to_bits());
        assert_eq!(half.to_f32_bits(RoundingMode::Nearest), 0);
        assert_eq!(half.to_f32_bits(RoundingMode::PlusInfinity), 1);

        let smallest_double = Extended80::from_f64_bits(1); // 2^-1074
        assert_eq!(smallest_double.to_f64_bits(RoundingMode::Nearest), 1);
        let half = Extended80::from_parts(false, 15308, 0x8000_0000_0000_0000); // 2^-1075
        assert_eq!(half.to_f64_bits(RoundingMode::Nearest), 0);
    }

    #[test]
    fn stores_agree_with_the_hosts_narrowing() {
        let mut state = 0x6888_1688_8168u64;
        for _ in 0..40_000 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            // Doubles across the single range and some way past both ends
            let exponent = 1023 - 160 + state % 300;
            let value = f64::from_bits(state & 1 << 63 | exponent << 52 | state >> 12);
            let extended = Extended80::from_f64_bits(value.to_bits());
            let (bits, rounded) = extended.to_f32_rounded(RoundingMode::Nearest);
            let single = value as f32;
            assert_eq!(bits, single.to_bits(), "{value:e}");
            assert_eq!(rounded.value, Extended80::from_f32_bits(bits), "{value:e}");
            assert_eq!(rounded.overflow, single.is_infinite(), "{value:e}");
            assert_eq!(rounded.inexact, f64::from(single) != value, "{value:e}");
            let below = value.abs() < f64::from(f32::MIN_POSITIVE);
            assert_eq!(rounded.underflow, below, "{value:e}");
            assert_eq!(extended.to_f64_bits(RoundingMode::Nearest), value.to_bits());
        }
        // Denormal doubles, which the loop does not reach
        for bits in [1, 0x1234, 0x000F_FFFF_FFFF_FFFF, 0x0010_0000_0000_0000] {
            let extended = Extended80::from_f64_bits(bits);
            for mode in [RoundingMode::Nearest, RoundingMode::PlusInfinity] {
                assert_eq!(extended.to_f64_bits(mode), bits);
            }
        }
    }
}
