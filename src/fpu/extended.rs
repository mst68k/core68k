//! The 80-bit IEEE 754 extended-precision format used by the FPU registers.

use super::round::RoundingMode;

/// Exponent bias for extended precision.
pub const BIAS: u16 = 16383;
/// Reserved exponent for zero, denormals and infinities/NaNs.
pub const EXPONENT_MAX: u16 = 0x7FFF;

/// An 80-bit extended-precision value: sign, biased exponent and a 64-bit
/// mantissa with the explicit integer bit.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Extended80 {
    /// Sign bit.
    pub sign: bool,
    /// Biased exponent (0 = zero/denormal, 0x7FFF = infinity/NaN).
    pub exponent: u16,
    /// Mantissa including the explicit integer bit (bit 63).
    pub mantissa: u64,
}

impl Extended80 {
    /// Positive zero.
    pub const ZERO: Self = Self {
        sign: false,
        exponent: 0,
        mantissa: 0,
    };

    /// A value from its raw fields.
    pub const fn from_parts(sign: bool, exponent: u16, mantissa: u64) -> Self {
        Self {
            sign,
            exponent,
            mantissa,
        }
    }

    /// Whether this is a zero of either sign, normalized or not.
    pub const fn is_zero(self) -> bool {
        self.exponent != EXPONENT_MAX && self.mantissa == 0
    }

    /// Whether this is a denormalized number. Exponent 0 has the same bias as
    /// the others, so with the integer bit set it is a normal number
    /// (M68000PRM table 1-6).
    pub const fn is_denormal(self) -> bool {
        self.exponent == 0 && self.mantissa != 0 && self.mantissa >> 63 == 0
    }

    /// Infinity. Its integer bit may be either (M68000PRM, figure 1-16); this is
    /// the clear one that compilers for the 68881 use for their constants.
    pub const fn infinity(negative: bool) -> Self {
        Self::from_parts(negative, EXPONENT_MAX, 0)
    }

    /// Whether this is infinity. Its explicit integer bit is a don't-care
    /// (M68000PRM table 1-6).
    pub const fn is_infinite(self) -> bool {
        self.exponent == EXPONENT_MAX && self.mantissa << 1 == 0
    }

    /// Whether this is an unnormalized number: a nonzero, non-maximum
    /// exponent with the explicit integer bit clear.
    pub const fn is_unnormalized(self) -> bool {
        self.exponent != 0
            && self.exponent != EXPONENT_MAX
            && self.mantissa & 0x8000_0000_0000_0000 == 0
    }

    /// This value with an unnormalized number put in the form the 68881 uses:
    /// normal, denormal or zero.
    pub const fn canonical(self) -> Self {
        if !self.is_unnormalized() {
            return self;
        }
        let shift = self.mantissa.leading_zeros();
        if self.mantissa == 0 || shift >= self.exponent as u32 {
            let mantissa = if self.mantissa == 0 {
                0
            } else {
                self.mantissa << self.exponent
            };
            return Self::from_parts(self.sign, 0, mantissa);
        }
        let exponent = self.exponent - shift as u16;
        Self::from_parts(self.sign, exponent, self.mantissa << shift)
    }

    /// Whether this is a NaN (quiet or signalling).
    pub const fn is_nan(self) -> bool {
        self.exponent == EXPONENT_MAX && self.mantissa << 1 != 0
    }

    /// Whether this is a signaling NaN (the quiet bit is clear).
    pub const fn is_signaling_nan(self) -> bool {
        self.is_nan() && self.mantissa & 0x4000_0000_0000_0000 == 0
    }

    /// Whether this is a finite number (normal, denormal or zero).
    pub const fn is_finite(self) -> bool {
        self.exponent != EXPONENT_MAX
    }

    /// Whether the sign bit is set.
    pub const fn is_negative(self) -> bool {
        self.sign
    }

    /// Convert a signed 32-bit integer exactly.
    pub fn from_i32(value: i32) -> Self {
        if value == 0 {
            return Self::ZERO;
        }
        let sign = value < 0;
        let magnitude = value.unsigned_abs();
        let bits = 32 - magnitude.leading_zeros();
        Self {
            sign,
            exponent: (bits as u16 - 1) + BIAS,
            mantissa: u64::from(magnitude) << (64 - bits),
        }
    }

    /// Convert an unsigned 32-bit integer exactly.
    pub fn from_u32(value: u32) -> Self {
        if value == 0 {
            return Self::ZERO;
        }
        let bits = 32 - value.leading_zeros();
        Self {
            sign: false,
            exponent: (bits as u16 - 1) + BIAS,
            mantissa: u64::from(value) << (64 - bits),
        }
    }

    /// Convert an unsigned 64-bit integer exactly.
    pub fn from_u64(value: u64) -> Self {
        if value == 0 {
            return Self::ZERO;
        }
        let bits = 64 - value.leading_zeros();
        Self {
            sign: false,
            exponent: (bits as u16 - 1) + BIAS,
            mantissa: value << (64 - bits),
        }
    }

    /// Convert to an unsigned 64-bit integer using `mode`, saturating.
    pub fn to_u64(self, mode: RoundingMode) -> u64 {
        if self.is_nan() || self.is_infinite() {
            return u64::MAX;
        }
        if self.is_zero() {
            return 0;
        }
        let unbiased = i32::from(self.exponent) - i32::from(BIAS);
        if unbiased > 63 {
            return u64::MAX;
        }
        if unbiased == 63 {
            return self.mantissa;
        }
        let (kept, discarded, half) = if unbiased >= 0 {
            let shift = (63 - unbiased) as u32;
            (
                self.mantissa >> shift,
                self.mantissa & ((1u64 << shift) - 1),
                1u64 << (shift - 1),
            )
        } else {
            let shift = (63 - unbiased) as u32;
            let half = if shift == 64 { 1u64 << 63 } else { u64::MAX };
            (0, self.mantissa, half)
        };
        let round_up = match mode {
            RoundingMode::Nearest => discarded > half || (discarded == half && kept & 1 == 1),
            RoundingMode::Zero => false,
            RoundingMode::PlusInfinity => !self.sign && discarded != 0,
            RoundingMode::MinusInfinity => self.sign && discarded != 0,
        };
        kept.saturating_add(u64::from(round_up))
    }

    /// Convert to a signed 32-bit integer using `mode`.
    ///
    /// Out-of-range values saturate, as the FPU's integer destination does.
    pub fn to_i32(self, mode: RoundingMode) -> i32 {
        if self.is_nan() || self.is_infinite() {
            return if self.sign { i32::MIN } else { i32::MAX };
        }
        if self.is_zero() {
            return 0;
        }
        let unbiased = i32::from(self.exponent) - i32::from(BIAS);
        if unbiased >= 31 {
            return if self.sign { i32::MIN } else { i32::MAX };
        }
        let (kept, discarded, half) = if unbiased >= 0 {
            let shift = (63 - unbiased) as u32;
            (
                self.mantissa >> shift,
                self.mantissa & ((1u64 << shift) - 1),
                1u64 << (shift - 1),
            )
        } else {
            let shift = (63 - unbiased) as u32; // at least 64
            let half = if shift == 64 { 1u64 << 63 } else { u64::MAX };
            (0, self.mantissa, half)
        };
        let round_up = match mode {
            RoundingMode::Nearest => discarded > half || (discarded == half && kept & 1 == 1),
            RoundingMode::Zero => false,
            RoundingMode::PlusInfinity => !self.sign && discarded != 0,
            RoundingMode::MinusInfinity => self.sign && discarded != 0,
        };
        let magnitude = kept + u64::from(round_up);
        if magnitude > 0x8000_0000 {
            return if self.sign { i32::MIN } else { i32::MAX };
        }
        if self.sign {
            (magnitude as i64).wrapping_neg() as i32
        } else {
            magnitude as i32
        }
    }

    /// Encode in the 96-bit memory format: sign and exponent in bits 95-80,
    /// 16 zero bits, and the mantissa in bits 63-0 (M68000PRM table 1-6).
    pub const fn to_memory(self) -> [u8; 12] {
        let head = (self.exponent & 0x7FFF) | if self.sign { 0x8000 } else { 0 };
        let h = head.to_be_bytes();
        let m = self.mantissa.to_be_bytes();
        [
            h[0], h[1], 0, 0, m[0], m[1], m[2], m[3], m[4], m[5], m[6], m[7],
        ]
    }

    /// Decode from the 96-bit memory format. Bits 79-64 are ignored on input.
    pub const fn from_memory(bytes: [u8; 12]) -> Self {
        let head = u16::from_be_bytes([bytes[0], bytes[1]]);
        let mantissa = u64::from_be_bytes([
            bytes[4], bytes[5], bytes[6], bytes[7], bytes[8], bytes[9], bytes[10], bytes[11],
        ]);
        Self {
            sign: head & 0x8000 != 0,
            exponent: head & 0x7FFF,
            mantissa,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classification() {
        assert!(Extended80::ZERO.is_zero());
        assert!(Extended80::from_parts(false, EXPONENT_MAX, 0x8000_0000_0000_0000).is_infinite());
        assert!(Extended80::from_parts(false, EXPONENT_MAX, 0).is_infinite());
        assert!(!Extended80::from_parts(false, EXPONENT_MAX, 0).is_nan());
        assert!(Extended80::from_parts(false, EXPONENT_MAX, 0xC000_0000_0000_0000).is_nan());
        assert!(Extended80::from_parts(false, EXPONENT_MAX, 1).is_signaling_nan());
        assert!(Extended80::from_parts(false, 0, 1).is_denormal());
        assert!(!Extended80::from_i32(1).is_nan());
    }

    #[test]
    fn integer_conversions() {
        let one = Extended80::from_i32(1);
        assert_eq!(one.exponent, BIAS);
        assert_eq!(one.mantissa, 0x8000_0000_0000_0000);
        let two = Extended80::from_i32(2);
        assert_eq!(two.exponent, BIAS + 1);
        let minus = Extended80::from_i32(-3);
        assert!(minus.sign);
        assert_eq!(minus.mantissa, 0xC000_0000_0000_0000);
        assert_eq!(Extended80::from_u32(0), Extended80::ZERO);
    }

    #[test]
    fn integer_rounding() {
        let two_and_a_half = Extended80::from_f64_bits(2.5f64.to_bits());
        assert_eq!(two_and_a_half.to_i32(RoundingMode::Nearest), 2);
        assert_eq!(two_and_a_half.to_i32(RoundingMode::PlusInfinity), 3);
        assert_eq!(two_and_a_half.to_i32(RoundingMode::MinusInfinity), 2);
        let minus = Extended80::from_f64_bits((-2.5f64).to_bits());
        assert_eq!(minus.to_i32(RoundingMode::Nearest), -2);
        assert_eq!(minus.to_i32(RoundingMode::MinusInfinity), -3);
        assert_eq!(
            Extended80::from_f64_bits(0.75f64.to_bits()).to_i32(RoundingMode::Nearest),
            1
        );
        assert_eq!(
            Extended80::from_f64_bits(0.5f64.to_bits()).to_i32(RoundingMode::Nearest),
            0
        );
    }

    #[test]
    fn memory_round_trip() {
        let values = [
            Extended80::ZERO,
            Extended80::from_i32(-42),
            Extended80::from_parts(false, 0, 1), // denormal
            Extended80::from_parts(false, 0x7FFE, 0xFFFF_FFFF_FFFF_FFFF), // max finite
            Extended80::from_parts(true, EXPONENT_MAX, 0x8000_0000_0000_0000), // infinity
            Extended80::from_parts(false, EXPONENT_MAX, 0xC000_0000_0000_0000), // quiet NaN
            Extended80::from_parts(true, EXPONENT_MAX, 0x8000_0000_0000_0001), // signaling NaN
        ];
        for value in values {
            assert_eq!(Extended80::from_memory(value.to_memory()), value);
        }
    }

    #[test]
    fn memory_layout_pads_between_exponent_and_mantissa() {
        let value = Extended80::from_parts(true, 0x4001, 0x8123_4567_89AB_CDEF);
        let mut bytes = [
            0xC0, 0x01, 0, 0, 0x81, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF,
        ];
        assert_eq!(value.to_memory(), bytes);
        bytes[2] = 0xFF;
        bytes[3] = 0xFF;
        assert_eq!(Extended80::from_memory(bytes), value);
    }
}
