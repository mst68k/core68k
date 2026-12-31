//! A working format with a 128-bit mantissa.
//!
//! The functions in [`super::transcendental`] are computed in it, twice as wide
//! as the registers, and rounded once at the end. An operation here may be off
//! by a few units in its last place, which leaves some 60 bits to spare.

use super::arith::{self, Rounded};
use super::extended::{Extended80, BIAS};
use super::round::{Precision, RoundingMode};

const TOP_BIT: u128 = 1 << 127;

/// `mantissa * 2^(exponent - 127)`, with the top bit of the mantissa set
/// unless the value is zero.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Wide {
    negative: bool,
    exponent: i32,
    mantissa: u128,
}

impl Wide {
    pub(super) const ZERO: Self = Self::positive(0, 0);
    pub(super) const ONE: Self = Self::positive(0, TOP_BIT);
    pub(super) const TWO: Self = Self::positive(1, TOP_BIT);

    /// A positive constant, given as its mantissa and the power of two its top
    /// bit stands for.
    pub(super) const fn positive(exponent: i32, mantissa: u128) -> Self {
        Self {
            negative: false,
            exponent,
            mantissa,
        }
    }

    /// A finite extended value, exactly.
    pub(super) fn from_extended(value: Extended80) -> Self {
        if value.is_zero() {
            return Self::ZERO;
        }
        let (negative, mantissa, exponent) = arith::unpack(value);
        Self {
            negative,
            exponent: exponent - i32::from(BIAS),
            mantissa: u128::from(mantissa) << 64,
        }
    }

    pub(super) fn from_i32(value: i32) -> Self {
        Self::normalized(value < 0, 127, u128::from(value.unsigned_abs()))
    }

    fn normalized(negative: bool, exponent: i32, mantissa: u128) -> Self {
        if mantissa == 0 {
            return Self::ZERO;
        }
        let shift = mantissa.leading_zeros();
        Self {
            negative,
            exponent: exponent - shift as i32,
            mantissa: mantissa << shift,
        }
    }

    pub(super) const fn is_zero(self) -> bool {
        self.mantissa == 0
    }

    /// The power of two of the top bit.
    pub(super) const fn exponent(self) -> i32 {
        self.exponent
    }

    pub(super) const fn mantissa(self) -> u128 {
        self.mantissa
    }

    pub(super) const fn negate(self) -> Self {
        Self {
            negative: !self.negative && self.mantissa != 0,
            ..self
        }
    }

    /// This value with the opposite sign if `negative`.
    pub(super) const fn negate_if(self, negative: bool) -> Self {
        if negative {
            self.negate()
        } else {
            self
        }
    }

    /// This value times `2^power`.
    pub(super) const fn scale(self, power: i32) -> Self {
        Self {
            exponent: self.exponent + power,
            ..self
        }
    }

    pub(super) fn add(self, other: Self) -> Self {
        if self.is_zero() {
            return other;
        }
        if other.is_zero() {
            return self;
        }
        let larger = (self.exponent, self.mantissa) >= (other.exponent, other.mantissa);
        let (a, b) = if larger { (self, other) } else { (other, self) };
        let aligned = b
            .mantissa
            .checked_shr(a.exponent.abs_diff(b.exponent))
            .unwrap_or(0);
        if a.negative != b.negative {
            return Self::normalized(a.negative, a.exponent, a.mantissa - aligned);
        }
        match a.mantissa.checked_add(aligned) {
            Some(mantissa) => Self { mantissa, ..a },
            None => Self {
                mantissa: a.mantissa.wrapping_add(aligned) >> 1 | TOP_BIT,
                exponent: a.exponent + 1,
                ..a
            },
        }
    }

    pub(super) fn sub(self, other: Self) -> Self {
        self.add(other.negate())
    }

    pub(super) fn mul(self, other: Self) -> Self {
        const LOW: u128 = u64::MAX as u128;
        let (a, b) = (self.mantissa, other.mantissa);
        let (a_high, a_low, b_high, b_low) = (a >> 64, a & LOW, b >> 64, b & LOW);
        let (cross, other_cross) = (a_high * b_low, a_low * b_high);
        let middle = ((a_low * b_low) >> 64) + (cross & LOW) + (other_cross & LOW);
        let high = a_high * b_high + (cross >> 64) + (other_cross >> 64) + (middle >> 64);
        // The top bit of the 256-bit product can be clear; bring in the next.
        let (high, shift) = if high & TOP_BIT == 0 {
            (high << 1 | (middle >> 63 & 1), 0)
        } else {
            (high, 1)
        };
        Self::normalized(
            self.negative != other.negative,
            self.exponent + other.exponent + shift,
            high,
        )
    }

    /// Divide by a nonzero value.
    pub(super) fn div(self, other: Self) -> Self {
        let mut remainder = self.mantissa;
        let mut carry = false;
        let mut quotient = 0u128;
        for _ in 0..128 {
            quotient <<= 1;
            if carry || remainder >= other.mantissa {
                remainder = remainder.wrapping_sub(other.mantissa);
                quotient |= 1;
            }
            carry = remainder & TOP_BIT != 0;
            remainder <<= 1;
        }
        Self::normalized(
            self.negative != other.negative,
            self.exponent - other.exponent,
            quotient,
        )
    }

    /// Divide by a small positive integer.
    pub(super) fn div_int(self, divisor: u32) -> Self {
        if self.is_zero() {
            return self;
        }
        let divisor = u128::from(divisor);
        let high = self.mantissa / divisor;
        let low = ((self.mantissa % divisor) << 64) / divisor;
        // At most 32 bits of the quotient are missing at the top.
        let shift = high.leading_zeros();
        Self::normalized(
            self.negative,
            self.exponent - shift as i32,
            high << shift | low << shift >> 64,
        )
    }

    /// The square root of a value that is not negative.
    pub(super) fn sqrt(self) -> Self {
        if self.is_zero() {
            return self;
        }
        // An even power of two comes out; 64 bits of root come from 128 bits
        // of square, and one step of Newton's doubles them.
        let odd = self.exponent & 1;
        let root = arith::integer_sqrt(self.mantissa >> (1 - odd));
        let estimate = Self::normalized(false, 127 - 63 + (self.exponent - odd) / 2, root);
        estimate.add(self.div(estimate)).scale(-1)
    }

    /// The nearest integer, of a value that fits an `i32`.
    pub(super) fn to_i32(self) -> i32 {
        if self.exponent < -1 {
            return 0;
        }
        let half = self.mantissa >> (126 - self.exponent).clamp(0, 127);
        let magnitude = (half as u64).div_ceil(2) as i32;
        if self.negative {
            -magnitude
        } else {
            magnitude
        }
    }

    /// Round into a register. `inexact` says that the true value is not this
    /// one, only next to it.
    pub(super) fn round(self, inexact: bool, precision: Precision, mode: RoundingMode) -> Rounded {
        let below = self.mantissa as u64;
        arith::finish(
            self.negative,
            (self.mantissa >> 64) as u64,
            below >> 63 != 0,
            below << 1 != 0 || inexact,
            self.exponent + i32::from(BIAS),
            precision,
            mode,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ratio(a: i32, b: i32) -> Wide {
        Wide::from_i32(a).div(Wide::from_i32(b))
    }

    /// The distance in units of the 128th bit.
    fn distance(a: Wide, b: Wide) -> u128 {
        assert_eq!((a.negative, a.exponent), (b.negative, b.exponent));
        a.mantissa.abs_diff(b.mantissa)
    }

    #[test]
    fn integers_and_ratios() {
        assert_eq!(Wide::from_i32(1), Wide::ONE);
        assert_eq!(Wide::from_i32(-6).div_int(3), Wide::TWO.negate());
        assert_eq!(ratio(1, 3).mantissa, u128::MAX / 3 * 2);
        assert_eq!(ratio(1, 3).exponent, -2);
        assert!(distance(ratio(22, 7), Wide::from_i32(22).div_int(7)) <= 1);
        for (a, b) in [(1, 3), (-5, 7), (1_000_003, 65_537), (2, -1)] {
            let back = ratio(a, b).mul(Wide::from_i32(b));
            let error = back.sub(Wide::from_i32(a));
            assert!(error.is_zero() || error.exponent < back.exponent - 125);
        }
    }

    #[test]
    fn sums_align_and_cancel() {
        let third = ratio(1, 3);
        assert_eq!(third.sub(third), Wide::ZERO);
        assert!(Wide::ONE.sub(third.add(third).add(third)).exponent < -124);
        assert_eq!(Wide::ONE.add(Wide::ONE.scale(-200)), Wide::ONE);
        let below = Wide::ONE.sub(Wide::ONE.scale(-100));
        assert_eq!(Wide::ONE.sub(below), Wide::ONE.scale(-100));
    }

    #[test]
    fn square_roots() {
        for n in [1, 2, 3, 4, 10, 99_999] {
            for power in [-3, 0, 1, 4] {
                let square = Wide::from_i32(n).scale(power);
                let root = square.sqrt();
                let error = root.mul(root).sub(square);
                assert!(error.is_zero() || error.exponent < square.exponent - 124);
            }
        }
        assert_eq!(Wide::from_i32(9).sqrt(), Wide::from_i32(3));
    }

    #[test]
    fn nearest_integers() {
        for (value, nearest) in [
            (ratio(1, 3), 0),
            (ratio(2, 3), 1),
            (ratio(-2, 3), -1),
            (ratio(22, 7), 3),
            (ratio(-39, 10), -4),
            (Wide::from_i32(32_768), 32_768),
            (Wide::ZERO, 0),
        ] {
            assert_eq!(value.to_i32(), nearest, "{value:?}");
        }
    }
}
