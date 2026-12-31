//! Extended-precision arithmetic.
//!
//! Operands are aligned exactly with a round-to-odd sticky bit, which makes
//! the final rounding to the FPCR precision correct without a host float.

use super::extended::{Extended80, BIAS, EXPONENT_MAX};
use super::registers::exception;
use super::round::{round_mantissa, Precision, RoundingMode};

const INTEGER_BIT: u64 = 0x8000_0000_0000_0000;

/// The NaN an operation makes itself: all ones (M68000PRM 1.6.5).
pub(super) fn default_nan() -> Extended80 {
    Extended80::from_parts(false, EXPONENT_MAX, u64::MAX)
}

/// Quiet a NaN while keeping its sign and payload.
pub(super) fn quiet_nan(value: Extended80) -> Extended80 {
    Extended80::from_parts(
        value.sign,
        EXPONENT_MAX,
        value.mantissa | 0x4000_0000_0000_0000,
    )
}

/// Propagate the first NaN operand, if any.
fn propagate_nan(a: Extended80, b: Extended80) -> Option<Extended80> {
    if a.is_nan() {
        Some(quiet_nan(a))
    } else if b.is_nan() {
        Some(quiet_nan(b))
    } else {
        None
    }
}

/// A result after rounding.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Rounded {
    /// The value to store.
    pub value: Extended80,
    /// Whether rounding lost anything. An overflow alone does not count.
    pub inexact: bool,
    /// Whether the result was below the smallest normal number of its
    /// precision, before rounding.
    pub underflow: bool,
    /// Whether the rounded result was above the largest.
    pub overflow: bool,
    /// After an underflow or an overflow, what its handler is given: the result
    /// with an exponent that is off by `$6000`, so that 15 bits can hold it.
    /// Otherwise the same as `value`.
    pub exceptional: Extended80,
    /// The result before it was rounded.
    pub intermediate: Intermediate,
}

/// A result that is not rounded yet.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Intermediate {
    /// Sign bit.
    pub sign: bool,
    /// Biased exponent, with no limit to it.
    pub exponent: i32,
    /// Mantissa including the explicit integer bit.
    pub mantissa: u64,
    /// The bit below the mantissa.
    pub guard: bool,
    /// Whether there is anything below that.
    pub sticky: bool,
}

impl Intermediate {
    /// A number that needs no rounding.
    pub const fn exact(value: Extended80) -> Self {
        Self {
            sign: value.sign,
            exponent: value.exponent as i32,
            mantissa: value.mantissa,
            guard: false,
            sticky: false,
        }
    }

    /// The same with its mantissa rounded to `precision`.
    pub(crate) fn with_rounded_mantissa(self, precision: Precision, mode: RoundingMode) -> Self {
        let lost = self.guard || self.sticky;
        let (mantissa, delta) = match precision {
            Precision::Extended => {
                round_guard(self.mantissa, self.guard, self.sticky, self.sign, mode)
            }
            _ => {
                let mantissa = self.mantissa | u64::from(lost);
                let (mantissa, delta, _) = round_mantissa(mantissa, self.sign, precision, mode);
                (mantissa << (64 - precision.bits()), delta)
            }
        };
        Self {
            exponent: self.exponent + delta,
            mantissa,
            guard: false,
            sticky: false,
            ..self
        }
    }
}

impl Rounded {
    /// The exception-status bits this result sets.
    pub const fn exceptions(self) -> u8 {
        let mut bits = 0;
        if self.inexact {
            bits |= exception::INEXACT;
        }
        if self.underflow {
            bits |= exception::UNDERFLOW;
        }
        if self.overflow {
            bits |= exception::OVERFLOW;
        }
        bits
    }
}

pub(super) const fn exact(value: Extended80) -> Rounded {
    Rounded {
        value,
        inexact: false,
        underflow: false,
        overflow: false,
        exceptional: value,
        intermediate: Intermediate::exact(value),
    }
}

/// The sign, normalized mantissa and biased exponent of a nonzero finite
/// value. The exponent of a denormal is negative.
pub(super) fn unpack(value: Extended80) -> (bool, u64, i32) {
    let shift = value.mantissa.leading_zeros();
    (
        value.sign,
        value.mantissa << (shift & 63),
        i32::from(value.exponent) - shift as i32,
    )
}

/// Shift a mantissa right, moving what falls off into the guard and sticky
/// bits.
fn shift_right(mantissa: u64, guard: bool, sticky: bool, shift: u32) -> (u64, bool, bool) {
    let lost = guard || sticky;
    match shift {
        0 => (mantissa, guard, sticky),
        1..=64 => {
            let below = mantissa << (64 - shift);
            let kept = if shift == 64 { 0 } else { mantissa >> shift };
            (kept, below >> 63 != 0, lost || below << 1 != 0)
        }
        _ => (0, false, true),
    }
}

/// An exponent past everything the functions here can make of two operands,
/// which leaves room to add to it.
const FAR_EXPONENT: i32 = 1 << 24;

/// A result out of its precision's range, rounded to an extended mantissa, with
/// an exponent that is off by $6000 so that 15 bits can hold it: too high after
/// an underflow and too low after an overflow. It is zero for an exponent that
/// 17 bits could not hold either (MC68881/MC68882 User's Manual, 6.1.4 and
/// 6.1.5).
fn wrapped(result: Intermediate, overflow: bool, mode: RoundingMode) -> Extended80 {
    let Intermediate {
        sign,
        exponent,
        mantissa,
        ..
    } = result.with_rounded_mantissa(Precision::Extended, mode);
    let unbiased = exponent - i32::from(BIAS);
    let exponent = if !(-0x9FFE..=0xA000).contains(&unbiased) {
        0
    } else if overflow {
        exponent - 0x6000
    } else {
        exponent + 0x6000
    };
    Extended80::from_parts(sign, exponent as u16 & EXPONENT_MAX, mantissa)
}

/// Round a normalized nonzero result once and fit it to the range of
/// `precision` (M68000PRM 3.5.2 and 3.6.1).
///
/// `guard` is the bit below the mantissa and `sticky` whether anything lies
/// below that. A result too small for a normal number is denormalized before
/// it is rounded; one too large becomes infinity or the largest number, by
/// rounding mode.
pub(super) fn finish(
    sign: bool,
    mantissa: u64,
    guard: bool,
    sticky: bool,
    exponent: i32,
    precision: Precision,
    mode: RoundingMode,
) -> Rounded {
    let exponent = exponent.clamp(-FAR_EXPONENT, FAR_EXPONENT);
    let intermediate = Intermediate {
        sign,
        exponent,
        mantissa,
        guard,
        sticky,
    };
    let (smallest, largest) = precision.exponent_range();
    let shift = smallest.saturating_sub(exponent).max(0) as u32;
    let exponent = exponent.max(smallest);
    let (mantissa, guard, sticky) = shift_right(mantissa, guard, sticky, shift);

    let lost = guard || sticky;
    let (mantissa, delta, inexact) = match precision {
        Precision::Extended => {
            let (mantissa, delta) = round_guard(mantissa, guard, sticky, sign, mode);
            (mantissa, delta, lost)
        }
        _ => {
            // The narrower precisions drop at least 11 bits of the mantissa,
            // so what lies below it can only break a tie.
            let (mantissa, delta, inexact) =
                round_mantissa(mantissa | u64::from(lost), sign, precision, mode);
            (mantissa << (64 - precision.bits()), delta, inexact)
        }
    };
    let exponent = exponent + delta;
    let overflow = exponent > largest;
    let value = if overflow {
        let away = match mode {
            RoundingMode::Nearest => true,
            RoundingMode::Zero => false,
            RoundingMode::PlusInfinity => !sign,
            RoundingMode::MinusInfinity => sign,
        };
        if away {
            Extended80::infinity(sign)
        } else {
            let mantissa = u64::MAX << (64 - precision.bits());
            Extended80::from_parts(sign, largest as u16, mantissa)
        }
    } else if mantissa == 0 {
        signed_zero(sign)
    } else {
        // A single or double denormal is a normal number in a register.
        let shift = mantissa.leading_zeros().min(exponent as u32);
        Extended80::from_parts(sign, exponent as u16 - shift as u16, mantissa << shift)
    };
    let underflow = shift > 0;
    let exceptional = if underflow || overflow {
        wrapped(intermediate, overflow, mode)
    } else {
        value
    };
    Rounded {
        value,
        inexact,
        underflow,
        overflow,
        exceptional,
        intermediate,
    }
}

/// Round a value that differs from the nonzero `near` by less than half a unit
/// in its last place: further from zero than `near`, or closer.
pub(super) fn round_beside(
    near: Extended80,
    further: bool,
    precision: Precision,
    mode: RoundingMode,
) -> Rounded {
    let (sign, mantissa, exponent) = unpack(near);
    let (mantissa, guard, exponent) = if further {
        (mantissa, false, exponent)
    } else if mantissa == INTEGER_BIT {
        (u64::MAX, true, exponent - 1)
    } else {
        (mantissa - 1, true, exponent)
    };
    finish(sign, mantissa, guard, true, exponent, precision, mode)
}

/// Add two extended values.
pub fn add(a: Extended80, b: Extended80, precision: Precision, mode: RoundingMode) -> Extended80 {
    add_rounded(a, b, precision, mode).value
}

/// [`add`], reporting an inexact result.
pub fn add_rounded(
    a: Extended80,
    b: Extended80,
    precision: Precision,
    mode: RoundingMode,
) -> Rounded {
    arithmetic(a, b, precision, mode, false)
}

/// Subtract `b` from `a`.
pub fn sub(a: Extended80, b: Extended80, precision: Precision, mode: RoundingMode) -> Extended80 {
    sub_rounded(a, b, precision, mode).value
}

/// [`sub`], reporting an inexact result.
pub fn sub_rounded(
    a: Extended80,
    b: Extended80,
    precision: Precision,
    mode: RoundingMode,
) -> Rounded {
    arithmetic(a, b, precision, mode, true)
}

fn arithmetic(
    a: Extended80,
    b: Extended80,
    precision: Precision,
    mode: RoundingMode,
    subtract: bool,
) -> Rounded {
    if let Some(nan) = propagate_nan(a, b) {
        return exact(nan);
    }
    let b_sign = b.sign ^ subtract;
    if a.is_infinite() || b.is_infinite() {
        if a.is_infinite() && b.is_infinite() && a.sign != b_sign {
            return exact(default_nan());
        }
        let sign = if a.is_infinite() { a.sign } else { b_sign };
        return exact(Extended80::infinity(sign));
    }
    if a.is_zero() && b.is_zero() {
        let sign = if a.sign && b_sign {
            true
        } else if a.sign != b_sign {
            matches!(mode, RoundingMode::MinusInfinity)
        } else {
            false
        };
        return exact(signed_zero(sign));
    }
    if a.is_zero() {
        let b = Extended80::from_parts(b_sign, b.exponent, b.mantissa);
        return round_rounded(b, precision, mode);
    }
    if b.is_zero() {
        return round_rounded(a, precision, mode);
    }

    let (a_sign, a_mantissa, a_exponent) = unpack(a);
    let (b_base_sign, b_mantissa, b_exponent) = unpack(b);
    let b_sign = b_base_sign ^ subtract;
    let (large_mantissa, large_exponent, large_sign, small_mantissa, small_sign, small_exponent) =
        if a_exponent >= b_exponent {
            (
                a_mantissa, a_exponent, a_sign, b_mantissa, b_sign, b_exponent,
            )
        } else {
            (
                b_mantissa, b_exponent, b_sign, a_mantissa, a_sign, a_exponent,
            )
        };

    let difference = (large_exponent - small_exponent) as u32;
    let (small_scaled, mut sticky) = if difference >= 128 {
        (0u128, small_mantissa != 0)
    } else {
        let wide = u128::from(small_mantissa) << 64;
        (wide >> difference, wide & ((1u128 << difference) - 1) != 0)
    };
    let large_scaled = u128::from(large_mantissa) << 64;

    let mut exponent = large_exponent;
    let (sign, mut value) = if large_sign == small_sign {
        match large_scaled.checked_add(small_scaled) {
            Some(sum) => (large_sign, sum),
            None => {
                // 129-bit sum: shift down and keep the lost bit as sticky.
                let sum = large_scaled.wrapping_add(small_scaled);
                sticky |= sum & 1 != 0;
                exponent += 1;
                (large_sign, (sum >> 1) | (1u128 << 127))
            }
        }
    } else if large_scaled > small_scaled {
        let mut difference = large_scaled - small_scaled;
        if sticky {
            // True value is difference - epsilon.
            difference -= 1;
        }
        (large_sign, difference)
    } else if large_scaled == small_scaled {
        // Exact cancellation: the sign follows the rounding mode. Two equal
        // normalized values were never shifted, so nothing was lost.
        return exact(signed_zero(matches!(mode, RoundingMode::MinusInfinity)));
    } else {
        let mut difference = small_scaled - large_scaled;
        if sticky {
            difference -= 1;
        }
        (small_sign, difference)
    };

    let leading = value.leading_zeros();
    value <<= leading;
    exponent -= leading as i32;

    let mantissa = (value >> 64) as u64;
    let low = value as u64;
    let guard = low >> 63 != 0;
    sticky |= low & 0x7FFF_FFFF_FFFF_FFFF != 0;
    finish(sign, mantissa, guard, sticky, exponent, precision, mode)
}

/// Round a 64-bit significand using one guard bit and a sticky bit.
fn round_guard(
    mantissa: u64,
    guard: bool,
    sticky: bool,
    sign: bool,
    mode: RoundingMode,
) -> (u64, i32) {
    if !guard && !sticky {
        return (mantissa, 0);
    }
    let round_up = match mode {
        RoundingMode::Nearest => guard && (sticky || mantissa & 1 == 1),
        RoundingMode::Zero => false,
        RoundingMode::PlusInfinity => !sign,
        RoundingMode::MinusInfinity => sign,
    };
    if round_up {
        match mantissa.checked_add(1) {
            Some(value) => (value, 0),
            None => (INTEGER_BIT, 1),
        }
    } else {
        (mantissa, 0)
    }
}

pub(super) fn integer_sqrt(value: u128) -> u128 {
    if value == 0 {
        return 0;
    }
    let bits = 128 - value.leading_zeros();
    let mut guess = 1u128 << bits.div_ceil(2);
    loop {
        let next = (guess + value / guess) / 2;
        if next >= guess {
            break;
        }
        guess = next;
    }
    let mut root = guess;
    while root > value / root {
        root -= 1;
    }
    while root < value / (root + 1) {
        root += 1;
    }
    root
}

/// Square root of a non-negative extended value.
pub fn sqrt(a: Extended80, precision: Precision, mode: RoundingMode) -> Extended80 {
    sqrt_rounded(a, precision, mode).value
}

/// [`sqrt`], reporting an inexact result.
pub fn sqrt_rounded(a: Extended80, precision: Precision, mode: RoundingMode) -> Rounded {
    if a.is_nan() {
        return exact(quiet_nan(a));
    }
    if a.is_zero() {
        return exact(a);
    }
    if a.sign {
        return exact(default_nan());
    }
    if a.is_infinite() {
        return exact(a);
    }
    let (_, mantissa, exponent) = unpack(a);
    let mut shift = exponent - i32::from(BIAS) - 63;
    let mut radicand = u128::from(mantissa);
    if shift & 1 != 0 {
        radicand <<= 1;
        shift -= 1;
    }
    // Scale to fill 128 bits so the root has a full 64-bit significand.
    let top_radicand = 127 - radicand.leading_zeros();
    let mut scale = 127 - top_radicand;
    if scale & 1 != 0 {
        scale -= 1;
    }
    let scaled = radicand << scale;
    let root = integer_sqrt(scaled);
    let remainder = scaled - root * root;
    let top = 127 - root.leading_zeros();

    let (normalized, guard, sticky);
    if top >= 63 {
        let lost = top - 63;
        normalized = (root >> lost) as u64;
        if lost == 0 {
            // The guard bit lives in the remainder, not in `root`.
            let four_remainder = remainder << 2;
            let middle = (u128::from(normalized) << 2) + 1;
            guard = remainder != 0 && four_remainder >= middle;
            sticky = remainder != 0 && four_remainder != middle;
        } else {
            guard = (root >> (lost - 1)) & 1 != 0;
            sticky = (lost > 1 && root & ((1u128 << (lost - 1)) - 1) != 0) || remainder != 0;
        }
    } else {
        normalized = (root as u64) << (63 - top);
        guard = false;
        sticky = remainder != 0;
    }
    let result_exponent = i32::from(BIAS) + top as i32 + (shift - scale as i32) / 2;
    finish(
        false,
        normalized,
        guard,
        sticky,
        result_exponent,
        precision,
        mode,
    )
}

fn round_value(value: Extended80, precision: Precision, mode: RoundingMode) -> Extended80 {
    round_rounded(value, precision, mode).value
}

/// Absolute value.
pub fn abs(a: Extended80, precision: Precision, mode: RoundingMode) -> Extended80 {
    abs_rounded(a, precision, mode).value
}

/// [`abs`], reporting an inexact result.
pub fn abs_rounded(a: Extended80, precision: Precision, mode: RoundingMode) -> Rounded {
    // A NaN is the result as it is (MC68881/MC68882 User's Manual, 4.5.4).
    let value = Extended80::from_parts(a.sign && a.is_nan(), a.exponent, a.mantissa);
    round_rounded(value, precision, mode)
}

/// Negation (also flips the sign of zero).
pub fn neg(a: Extended80, precision: Precision, mode: RoundingMode) -> Extended80 {
    neg_rounded(a, precision, mode).value
}

/// [`neg`], reporting an inexact result.
pub fn neg_rounded(a: Extended80, precision: Precision, mode: RoundingMode) -> Rounded {
    let value = Extended80::from_parts(a.sign == a.is_nan(), a.exponent, a.mantissa);
    round_rounded(value, precision, mode)
}

fn signed_zero(sign: bool) -> Extended80 {
    Extended80::from_parts(sign, 0, 0)
}

/// Round to an integral value using `mode`.
pub fn integer(a: Extended80, _precision: Precision, mode: RoundingMode) -> Extended80 {
    if a.is_nan() {
        return quiet_nan(a);
    }
    if a.is_infinite() || a.is_zero() {
        return a;
    }
    let unbiased = i32::from(a.exponent) - i32::from(BIAS);
    if unbiased >= 63 {
        return a;
    }
    if unbiased < 0 {
        let round_up = if unbiased == -1 {
            match mode {
                RoundingMode::Nearest => a.mantissa > INTEGER_BIT,
                RoundingMode::Zero => false,
                RoundingMode::PlusInfinity => !a.sign,
                RoundingMode::MinusInfinity => a.sign,
            }
        } else {
            match mode {
                RoundingMode::Nearest | RoundingMode::Zero => false,
                RoundingMode::PlusInfinity => !a.sign,
                RoundingMode::MinusInfinity => a.sign,
            }
        };
        return if round_up {
            Extended80::from_i32(if a.sign { -1 } else { 1 })
        } else {
            signed_zero(a.sign)
        };
    }
    let shift = (63 - unbiased) as u32;
    let kept = a.mantissa >> shift;
    let discarded = a.mantissa & ((1u64 << shift) - 1);
    let half = 1u64 << (shift - 1);
    let round_up = match mode {
        RoundingMode::Nearest => discarded > half || (discarded == half && kept & 1 == 1),
        RoundingMode::Zero => false,
        RoundingMode::PlusInfinity => !a.sign && discarded != 0,
        RoundingMode::MinusInfinity => a.sign && discarded != 0,
    };
    let magnitude = u128::from(kept) + u128::from(round_up);
    let bits = 64 - shift;
    if magnitude >= (1u128 << bits) {
        Extended80::from_parts(a.sign, a.exponent + 1, INTEGER_BIT)
    } else {
        Extended80::from_parts(a.sign, a.exponent, (magnitude as u64) << shift)
    }
}

/// Round to an integral value, truncating toward zero.
pub fn integer_truncate(a: Extended80, precision: Precision, _mode: RoundingMode) -> Extended80 {
    integer(a, precision, RoundingMode::Zero)
}

/// The unbiased binary exponent as an integer.
pub fn get_exponent(a: Extended80) -> Extended80 {
    if a.is_nan() {
        return quiet_nan(a);
    }
    if a.is_infinite() {
        // The caller records OPERR for a NaN result with a non-NaN operand.
        return default_nan();
    }
    if a.is_zero() {
        return a;
    }
    let leading = a.mantissa.leading_zeros() as i32;
    Extended80::from_i32(i32::from(a.exponent) - i32::from(BIAS) - leading)
}

/// The significand normalized to `[1, 2)`.
pub fn get_mantissa(a: Extended80) -> Extended80 {
    if a.is_nan() || a.is_infinite() {
        return default_nan();
    }
    if a.is_zero() {
        return a;
    }
    let normalized = a.mantissa << a.mantissa.leading_zeros();
    Extended80::from_parts(a.sign, BIAS, normalized)
}

/// What is left of `a` after taking away a whole number of `b`, exactly: the
/// quotient's whole part for `FMOD`, or the integer nearest to it if `nearest`
/// for `FREM`. The result is rounded to `precision`.
///
/// With it comes the FPSR quotient byte: the low seven bits of the quotient's
/// magnitude, under its sign.
pub fn remainder_rounded(
    a: Extended80,
    b: Extended80,
    nearest: bool,
    precision: Precision,
    mode: RoundingMode,
) -> (Rounded, u8) {
    let sign = u8::from(a.sign != b.sign) << 7;
    if let Some(nan) = propagate_nan(a, b) {
        return (exact(nan), 0);
    }
    if b.is_zero() || a.is_infinite() {
        return (exact(default_nan()), 0);
    }
    if b.is_infinite() || a.is_zero() {
        return (round_rounded(a, precision, mode), sign);
    }
    let (negative, mantissa, exponent) = unpack(a);
    let (_, divisor, divisor_exponent) = unpack(b);
    let mut shift = exponent - divisor_exponent;
    if shift < -1 {
        return (round_rounded(a, precision, mode), sign);
    }
    // Long division, up to 64 bits at a time. `left` counts units in the last
    // place of `b`, or halves of them if `a` starts one bit lower.
    let (mut left, mut quotient) = (mantissa, 0);
    let divisor = if shift < 0 {
        u128::from(divisor) << 1
    } else {
        u128::from(divisor)
    };
    let unit = exponent.min(divisor_exponent);
    let mut take = 0;
    loop {
        let part = u128::from(left) << take;
        quotient = (part / divisor) as u8 | if take < 8 { quotient << take } else { 0 };
        left = (part % divisor) as u64;
        shift -= take as i32;
        if shift <= 0 {
            break;
        }
        take = shift.min(64) as u32;
    }
    let mut negative = negative;
    let twice = u128::from(left) << 1;
    if nearest && (twice > divisor || (twice == divisor && quotient & 1 != 0)) {
        quotient = quotient.wrapping_add(1);
        left = (divisor - u128::from(left)) as u64;
        negative = !negative;
    }
    let result = if left == 0 {
        exact(signed_zero(a.sign))
    } else {
        let zeros = left.leading_zeros();
        let exponent = unit - zeros as i32;
        finish(
            negative,
            left << zeros,
            false,
            false,
            exponent,
            precision,
            mode,
        )
    };
    (result, sign | quotient & 0x7F)
}

/// Scale by a power of two (`FSCAL`).
pub fn scal(a: Extended80, b: Extended80, precision: Precision, mode: RoundingMode) -> Extended80 {
    scal_rounded(a, b, precision, mode).value
}

/// [`scal`], reporting an inexact result.
pub fn scal_rounded(
    a: Extended80,
    b: Extended80,
    precision: Precision,
    mode: RoundingMode,
) -> Rounded {
    if let Some(nan) = propagate_nan(a, b) {
        return exact(nan);
    }
    if b.is_infinite() {
        return exact(default_nan());
    }
    if a.is_zero() || a.is_infinite() {
        return exact(a);
    }
    let (sign, mantissa, exponent) = unpack(a);
    let exponent = exponent.saturating_add(b.to_i32(RoundingMode::Zero));
    finish(sign, mantissa, false, false, exponent, precision, mode)
}

/// Round the mantissa of a nonzero finite `value` to `precision` and let its
/// exponent be, even if that is out of range.
pub(crate) fn round_mantissa_only(
    value: Extended80,
    precision: Precision,
    mode: RoundingMode,
) -> Extended80 {
    let (sign, mantissa, exponent) = unpack(value);
    let (mantissa, delta, _) = round_mantissa(mantissa, sign, precision, mode);
    Extended80::from_parts(
        sign,
        (exponent + delta) as u16 & EXPONENT_MAX,
        mantissa << (64 - precision.bits()),
    )
}

/// Round to `precision` using `mode` without performing an operation.
pub fn round(value: Extended80, precision: Precision, mode: RoundingMode) -> Extended80 {
    round_value(value, precision, mode)
}

/// [`round`], reporting an inexact result.
pub fn round_rounded(value: Extended80, precision: Precision, mode: RoundingMode) -> Rounded {
    if value.is_nan() {
        return exact(quiet_nan(value));
    }
    if value.is_zero() || value.is_infinite() {
        return exact(value);
    }
    let (sign, mantissa, exponent) = unpack(value);
    finish(sign, mantissa, false, false, exponent, precision, mode)
}

/// Multiply two extended values.
pub fn mul(a: Extended80, b: Extended80, precision: Precision, mode: RoundingMode) -> Extended80 {
    mul_rounded(a, b, precision, mode).value
}

/// [`mul`], reporting an inexact result.
pub fn mul_rounded(
    a: Extended80,
    b: Extended80,
    precision: Precision,
    mode: RoundingMode,
) -> Rounded {
    if let Some(nan) = propagate_nan(a, b) {
        return exact(nan);
    }
    let sign = a.sign ^ b.sign;
    if a.is_infinite() || b.is_infinite() {
        if a.is_zero() || b.is_zero() {
            return exact(default_nan());
        }
        return exact(Extended80::infinity(sign));
    }
    if a.is_zero() || b.is_zero() {
        return exact(signed_zero(sign));
    }
    let (_, a_mantissa, a_exponent) = unpack(a);
    let (_, b_mantissa, b_exponent) = unpack(b);
    let product = u128::from(a_mantissa) * u128::from(b_mantissa);

    // Normalized factors put the product's top bit at 126 or 127.
    let shift = 64 - product.leading_zeros();
    let mantissa = (product >> shift) as u64;
    let guard = (product >> (shift - 1)) & 1 != 0;
    let sticky = product & ((1u128 << (shift - 1)) - 1) != 0;
    let exponent = a_exponent + b_exponent - i32::from(BIAS) + shift as i32 - 63;
    finish(sign, mantissa, guard, sticky, exponent, precision, mode)
}

/// Divide `a` by `b`.
pub fn div(a: Extended80, b: Extended80, precision: Precision, mode: RoundingMode) -> Extended80 {
    div_rounded(a, b, precision, mode).value
}

/// [`div`], reporting an inexact result.
pub fn div_rounded(
    a: Extended80,
    b: Extended80,
    precision: Precision,
    mode: RoundingMode,
) -> Rounded {
    if let Some(nan) = propagate_nan(a, b) {
        return exact(nan);
    }
    let sign = a.sign ^ b.sign;
    if (a.is_infinite() && b.is_infinite()) || (a.is_zero() && b.is_zero()) {
        return exact(default_nan());
    }
    if a.is_infinite() || b.is_zero() {
        return exact(Extended80::infinity(sign));
    }
    if b.is_infinite() || a.is_zero() {
        return exact(signed_zero(sign));
    }
    let (_, a_mantissa, a_exponent) = unpack(a);
    let (_, b_mantissa, b_exponent) = unpack(b);

    let numerator = u128::from(a_mantissa) << 64;
    let mut quotient = numerator / u128::from(b_mantissa);
    let remainder = numerator % u128::from(b_mantissa);
    let (guard, sticky, adjustment) = if quotient >> 64 != 0 {
        let guard = quotient & 1 != 0;
        quotient >>= 1;
        (guard, remainder != 0, 1)
    } else {
        let twice = remainder << 1;
        let divisor = u128::from(b_mantissa);
        (twice >= divisor, twice != divisor && remainder != 0, 0)
    };
    // The quotient of two normalized mantissas is above one half.
    let mantissa = quotient as u64;
    let exponent = a_exponent - b_exponent + i32::from(BIAS) - 1 + adjustment;
    finish(sign, mantissa, guard, sticky, exponent, precision, mode)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ext(value: f64) -> Extended80 {
        Extended80::from_f64_bits(value.to_bits())
    }
    fn value(result: Extended80) -> f64 {
        f64::from_bits(result.to_f64_bits(RoundingMode::Nearest))
    }

    fn value_of(result: Extended80) -> f64 {
        value(result)
    }

    #[test]
    fn addition() {
        assert_eq!(
            value(add(
                ext(1.0),
                ext(2.0),
                Precision::Extended,
                RoundingMode::Nearest
            )),
            3.0
        );
        assert_eq!(
            value(add(
                ext(0.5),
                ext(0.25),
                Precision::Extended,
                RoundingMode::Nearest
            )),
            0.75
        );
        assert_eq!(
            value(add(
                ext(-4.0),
                ext(1.5),
                Precision::Extended,
                RoundingMode::Nearest
            )),
            -2.5
        );
    }

    #[test]
    fn subtraction() {
        let result = sub(
            ext(5.5),
            ext(2.25),
            Precision::Extended,
            RoundingMode::Nearest,
        );
        assert_eq!(result, ext(3.25));
        assert_eq!(
            value(sub(
                ext(1.0),
                ext(1.0),
                Precision::Extended,
                RoundingMode::Nearest
            )),
            0.0
        );
    }

    #[test]
    fn cancelling_zero_signs() {
        let nearest = sub(
            ext(1.0),
            ext(1.0),
            Precision::Extended,
            RoundingMode::Nearest,
        );
        assert!(!nearest.sign);
        let down = sub(
            ext(1.0),
            ext(1.0),
            Precision::Extended,
            RoundingMode::MinusInfinity,
        );
        assert!(down.sign);
    }

    #[test]
    fn tiny_addend_is_rounded_away() {
        let sum = add(
            ext(1.0),
            ext(f64::MIN_POSITIVE),
            Precision::Extended,
            RoundingMode::Nearest,
        );
        assert_eq!(value(sum), 1.0);
    }

    #[test]
    fn specials() {
        let infinity = Extended80::infinity(false);
        let result = add(
            infinity,
            Extended80::from_parts(true, EXPONENT_MAX, INTEGER_BIT),
            Precision::Extended,
            RoundingMode::Nearest,
        );
        assert!(result.is_nan());
        assert_eq!(
            add(
                infinity,
                ext(1.0),
                Precision::Extended,
                RoundingMode::Nearest
            ),
            infinity
        );
    }

    #[test]
    fn multiplication() {
        assert_eq!(
            value(mul(
                ext(1.5),
                ext(2.0),
                Precision::Extended,
                RoundingMode::Nearest
            )),
            3.0
        );
        assert_eq!(
            value(mul(
                ext(-2.0),
                ext(3.5),
                Precision::Extended,
                RoundingMode::Nearest
            )),
            -7.0
        );
        let infinity = Extended80::infinity(false);
        assert!(mul(
            infinity,
            Extended80::ZERO,
            Precision::Extended,
            RoundingMode::Nearest
        )
        .is_nan());
    }

    #[test]
    fn division() {
        assert_eq!(
            value(div(
                ext(10.0),
                ext(4.0),
                Precision::Extended,
                RoundingMode::Nearest
            )),
            2.5
        );
        assert_eq!(
            value(div(
                ext(-7.0),
                ext(2.0),
                Precision::Extended,
                RoundingMode::Nearest
            )),
            -3.5
        );
        let third = value(div(
            ext(1.0),
            ext(3.0),
            Precision::Extended,
            RoundingMode::Nearest,
        ));
        assert!((third - 1.0 / 3.0).abs() < 1e-16);
        let quotient = div(
            ext(1.0),
            Extended80::ZERO,
            Precision::Extended,
            RoundingMode::Nearest,
        );
        assert!(quotient.is_infinite());
    }

    #[test]
    fn rounding_to_integers() {
        let two_and_a_half = ext(2.5);
        assert_eq!(
            value_of(integer(
                two_and_a_half,
                Precision::Extended,
                RoundingMode::Nearest
            )),
            2.0
        );
        assert_eq!(
            value_of(integer(
                two_and_a_half,
                Precision::Extended,
                RoundingMode::PlusInfinity
            )),
            3.0
        );
        assert_eq!(
            value_of(integer_truncate(
                ext(-2.7),
                Precision::Extended,
                RoundingMode::Nearest
            )),
            -2.0
        );
        assert_eq!(
            value_of(integer(
                ext(0.75),
                Precision::Extended,
                RoundingMode::Nearest
            )),
            1.0
        );
    }

    #[test]
    fn absolute_negate_and_unpack() {
        let negative = ext(-8.0);
        assert!(!abs(negative, Precision::Extended, RoundingMode::Nearest).sign);
        assert!(!neg(negative, Precision::Extended, RoundingMode::Nearest).sign);
        assert_eq!(value_of(get_exponent(negative)), 3.0);
        assert_eq!(value_of(get_mantissa(negative)), -1.0);
    }

    #[test]
    fn scaling() {
        let (full, near) = (Precision::Extended, RoundingMode::Nearest);
        assert_eq!(value_of(scal(ext(1.5), ext(3.0), full, near)), 12.0);
        // As far as it goes, and then one more from rounding
        let odd = Extended80::from_parts(false, 0x7FFE, u64::MAX);
        let far = Extended80::from_i32(i32::MAX);
        assert!(scal(odd, far, Precision::Single, near).is_infinite());
    }

    #[test]
    fn remainders_are_exact_and_report_the_quotient() {
        let (full, near) = (Precision::Extended, RoundingMode::Nearest);
        // a, b, then the remainder and quotient byte of FMOD and of FREM
        let huge = ext(2f64.powi(100));
        for (a, b, modulo, rem) in [
            (ext(5.5), ext(2.0), (1.5, 0x02), (-0.5, 0x03)),
            (ext(10.0), ext(3.0), (1.0, 0x03), (1.0, 0x03)),
            (ext(-10.0), ext(3.0), (-1.0, 0x83), (-1.0, 0x83)),
            (ext(10.0), ext(-3.0), (1.0, 0x83), (1.0, 0x83)),
            (ext(-11.0), ext(-3.0), (-2.0, 0x03), (1.0, 0x04)),
            // Halfway goes to the even quotient.
            (ext(1.0), ext(2.0), (1.0, 0x00), (1.0, 0x00)),
            (ext(3.0), ext(2.0), (1.0, 0x01), (-1.0, 0x02)),
            (ext(1.5), ext(2.0), (1.5, 0x00), (-0.5, 0x01)),
            (ext(0.5), ext(2.0), (0.5, 0x00), (0.5, 0x00)),
            // The quotient has seven bits here, however large it is.
            (ext(300.0), ext(1.0), (0.0, 0x2C), (0.0, 0x2C)),
            // 2^100 = 1 (mod 11), and the whole part of 2^100 / 11 = 93 (mod 128)
            (huge, ext(11.0), (1.0, 0x5D), (1.0, 0x5D)),
        ] {
            for (nearest, (value, byte)) in [(false, modulo), (true, rem)] {
                let (result, quotient) = remainder_rounded(a, b, nearest, full, near);
                assert_eq!(value_of(result.value), value, "{a:?} {b:?} {nearest}");
                assert_eq!(quotient, byte, "{a:?} {b:?} {nearest}");
                assert!(!result.inexact);
            }
        }
        // The smallest number, divided into the largest
        let largest = Extended80::from_parts(false, EXPONENT_MAX - 1, u64::MAX);
        let unit = Extended80::from_parts(false, 0, 1);
        let (result, _) = remainder_rounded(largest, unit, true, full, near);
        assert_eq!(result, exact(Extended80::ZERO));
    }

    #[test]
    fn get_exponent_and_mantissa_specials() {
        let infinity = Extended80::infinity(false);
        assert!(get_exponent(infinity).is_nan());
        assert!(get_mantissa(infinity).is_nan());
        let denormal = Extended80::from_parts(false, 0, 1);
        assert_eq!(value_of(get_exponent(denormal)), f64::from(-16383 - 63));
        assert_eq!(get_mantissa(denormal).mantissa, INTEGER_BIT);
    }

    #[test]
    fn nan_payloads_propagate_and_quiet() {
        let payload = Extended80::from_parts(false, EXPONENT_MAX, 0xC000_0000_0000_1234);
        let one = Extended80::from_i32(1);
        let result = add(payload, one, Precision::Extended, RoundingMode::Nearest);
        assert_eq!(result.mantissa, 0xC000_0000_0000_1234);

        let signaling = Extended80::from_parts(false, EXPONENT_MAX, 0x8000_0000_0000_0001);
        let result = add(one, signaling, Precision::Extended, RoundingMode::Nearest);
        assert_eq!(result.mantissa, 0xC000_0000_0000_0001);
    }

    /// A small deterministic generator (xorshift64).
    struct Random(u64);

    impl Random {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        /// A double near one. Half of them have few mantissa bits, so that
        /// exact results and ties come up too.
        fn real(&mut self) -> f64 {
            let bits = self.next();
            let exponent = 1023 - 30 + (self.next() % 60);
            let keep = if self.next() & 1 == 0 { !0 } else { !0 << 40 };
            let fraction = bits & 0x000F_FFFF_FFFF_FFFF & keep;
            f64::from_bits(bits & (1 << 63) | exponent << 52 | fraction)
        }
    }

    #[test]
    fn rounding_agrees_with_ieee_doubles_and_singles() {
        let mut random = Random(0x6888_1688_8168);
        let near = RoundingMode::Nearest;
        let single = |v: f64| Extended80::from_f32_bits((v as f32).to_bits());
        for _ in 0..40_000 {
            let (a, b) = (random.real(), random.real());
            // The exact error of each double operation says if it was inexact.
            let sum = a + b;
            let shadow = sum - a;
            let sum_error = (a - (sum - shadow)) + (b - shadow);
            let root = a.abs().sqrt();
            for (name, result, value, error) in [
                (
                    "add",
                    add_rounded(ext(a), ext(b), Precision::Double, near),
                    sum,
                    sum_error,
                ),
                (
                    "sub",
                    sub_rounded(ext(a), ext(-b), Precision::Double, near),
                    sum,
                    sum_error,
                ),
                (
                    "mul",
                    mul_rounded(ext(a), ext(b), Precision::Double, near),
                    a * b,
                    a.mul_add(b, -(a * b)),
                ),
                (
                    "div",
                    div_rounded(ext(a), ext(b), Precision::Double, near),
                    a / b,
                    (a / b).mul_add(b, -a),
                ),
                (
                    "sqrt",
                    sqrt_rounded(ext(a.abs()), Precision::Double, near),
                    root,
                    root.mul_add(root, -a.abs()),
                ),
                (
                    "round",
                    round_rounded(ext(a), Precision::Double, near),
                    a,
                    0.0,
                ),
            ] {
                assert_eq!(result.value, ext(value), "{name} {a:e} {b:e}");
                assert_eq!(result.inexact, error != 0.0, "{name} {a:e} {b:e}");
            }
            let rounded = round_rounded(ext(a), Precision::Single, near);
            assert_eq!(rounded.value, single(a), "{a:e}");
            assert_eq!(rounded.inexact, f64::from(a as f32) != a, "{a:e}");
            let (c, d) = (a as f32, b as f32);
            let (c80, d80) = (single(a), single(b));
            for (name, result, value) in [
                ("add", add(c80, d80, Precision::Single, near), c + d),
                ("mul", mul(c80, d80, Precision::Single, near), c * d),
                ("div", div(c80, d80, Precision::Single, near), c / d),
            ] {
                let value = Extended80::from_f32_bits(value.to_bits());
                assert_eq!(result, value, "{name} {c:e} {d:e}");
            }
        }
    }

    #[test]
    fn subtracting_from_zero_negates_and_rounds() {
        let near = RoundingMode::Nearest;
        let minus = sub(Extended80::ZERO, ext(5.0), Precision::Extended, near);
        assert_eq!(minus, ext(-5.0));
        let long = ext(1.0 + 2f64.powi(-40));
        for result in [
            add_rounded(Extended80::ZERO, long, Precision::Single, near),
            add_rounded(long, Extended80::ZERO, Precision::Single, near),
        ] {
            assert_eq!(result.value, ext(1.0));
            assert!(result.inexact);
        }
    }

    #[test]
    fn extended_results_say_when_they_are_inexact() {
        let near = RoundingMode::Nearest;
        let full = Precision::Extended;
        let tiny = ext(2f64.powi(-100));
        let odd = Extended80::from_parts(false, BIAS, INTEGER_BIT | 1);
        assert!(add_rounded(ext(1.0), tiny, full, near).inexact);
        assert!(sub_rounded(ext(1.0), tiny, full, near).inexact);
        assert!(mul_rounded(odd, odd, full, near).inexact);
        assert!(div_rounded(ext(1.0), ext(3.0), full, near).inexact);
        assert!(sqrt_rounded(ext(2.0), full, near).inexact);
        assert!(!add_rounded(ext(1.0), ext(2.0), full, near).inexact);
        assert!(!mul_rounded(odd, ext(4.0), full, near).inexact);
        assert!(!div_rounded(ext(3.0), ext(4.0), full, near).inexact);
        assert!(!sqrt_rounded(ext(2.25), full, near).inexact);
        assert!(!div_rounded(ext(1.0), Extended80::ZERO, full, near).inexact);
    }

    #[test]
    fn denormals_and_unnormalized_zeros_survive() {
        let near = RoundingMode::Nearest;
        let denormal = Extended80::from_parts(true, 0, 0x0000_1234_0000_0000);
        assert_eq!(round(denormal, Precision::Extended, near), denormal);
        // A zero whose exponent is not zero must not divide like a number.
        let zero = Extended80::from_parts(false, 5, 0);
        assert!(zero.is_zero());
        assert!(div(ext(1.0), zero, Precision::Extended, near).is_infinite());
        // Operands need not be normalized: 2^-1 * 2 as an unnormalized one.
        let one = Extended80::from_parts(false, BIAS + 3, INTEGER_BIT >> 3);
        assert_eq!(div(one, ext(3.0), Precision::Double, near), ext(1.0 / 3.0));
        assert_eq!(mul(one, one, Precision::Extended, near), ext(1.0));
        assert_eq!(sub(ext(4.0), one, Precision::Extended, near), ext(3.0));
    }

    #[test]
    fn bits_below_the_mantissa_still_round() {
        let full = Precision::Extended;
        let tiny = ext(2f64.powi(-200));
        // 1 - 2^-200 truncates to the number below one, and no further.
        let below = Extended80::from_parts(false, BIAS - 1, u64::MAX);
        assert_eq!(sub(ext(1.0), tiny, full, RoundingMode::Zero), below);
        assert_eq!(sub(ext(1.0), tiny, full, RoundingMode::Nearest), ext(1.0));
        // 1/3 is 0.10101...: its 65th bit is set, so it rounds up.
        let third = div(ext(1.0), ext(3.0), full, RoundingMode::Nearest);
        assert_eq!(third.mantissa, 0xAAAA_AAAA_AAAA_AAAB);
        let third = div(ext(1.0), ext(3.0), full, RoundingMode::Zero);
        assert_eq!(third.mantissa, 0xAAAA_AAAA_AAAA_AAAA);
    }

    #[test]
    fn operations_without_arithmetic_round_to_the_precision_too() {
        let near = RoundingMode::Nearest;
        let long = 1.0 + 2f64.powi(-40);
        for (result, value) in [
            (abs_rounded(ext(-long), Precision::Single, near), 1.0),
            (neg_rounded(ext(long), Precision::Single, near), -1.0),
        ] {
            assert_eq!(result.value, ext(value));
            assert!(result.inexact);
        }
    }

    const MODES: [RoundingMode; 4] = [
        RoundingMode::Nearest,
        RoundingMode::Zero,
        RoundingMode::MinusInfinity,
        RoundingMode::PlusInfinity,
    ];

    /// The largest finite number of a precision.
    fn largest(precision: Precision) -> Extended80 {
        let mantissa = u64::MAX << (64 - precision.bits());
        Extended80::from_parts(false, precision.exponent_range().1 as u16, mantissa)
    }

    const PRECISIONS: [Precision; 4] = [
        Precision::Single,
        Precision::Double,
        Precision::Extended,
        Precision::SingleMantissa,
    ];

    #[test]
    fn the_ranges_are_those_of_the_formats() {
        let single = Extended80::from_f32_bits;
        assert_eq!(largest(Precision::Single), single(f32::MAX.to_bits()));
        assert_eq!(largest(Precision::Double), ext(f64::MAX));
        for (precision, smallest) in [
            (Precision::Single, single(f32::MIN_POSITIVE.to_bits())),
            (Precision::Double, ext(f64::MIN_POSITIVE)),
        ] {
            assert_eq!(precision.exponent_range().0, i32::from(smallest.exponent));
        }
        // M68000PRM table 1-6: extended exponents 0 to $7FFE
        for precision in [Precision::Extended, Precision::SingleMantissa] {
            assert_eq!(precision.exponent_range(), (0, 0x7FFE));
        }
    }

    #[test]
    fn overflow_follows_the_rounding_mode() {
        let infinity = Extended80::infinity(false);
        for precision in PRECISIONS {
            let large = largest(precision);
            // Infinity for RN; the largest number for RZ; for RM and RP
            // infinity on their own side only
            for (mode, positive, negative) in [
                (MODES[0], infinity, infinity),
                (MODES[1], large, large),
                (MODES[2], large, infinity),
                (MODES[3], infinity, large),
            ] {
                for (sign, expected) in [(false, positive), (true, negative)] {
                    let operand = Extended80::from_parts(sign, large.exponent, large.mantissa);
                    let result = mul_rounded(operand, ext(2.0), precision, mode);
                    let expected =
                        Extended80::from_parts(sign, expected.exponent, expected.mantissa);
                    assert_eq!(result.value, expected, "{precision:?} {mode:?} {sign}");
                    // Twice the number is exact but for its range.
                    assert_eq!(result.exceptions(), exception::OVERFLOW);
                }
            }
            assert_eq!(round_rounded(large, precision, MODES[0]), exact(large));
        }
    }

    #[test]
    fn rounding_up_can_overflow_and_only_then() {
        // Just over halfway from the largest single to 2^128
        let above = Extended80::from_parts(false, 0x407E, 0xFFFF_FF80_0000_0001);
        let single = Precision::Single;
        for (mode, exceptions) in [
            (MODES[0], exception::OVERFLOW | exception::INEXACT),
            (MODES[1], exception::INEXACT),
            (MODES[2], exception::INEXACT),
            (MODES[3], exception::OVERFLOW | exception::INEXACT),
        ] {
            let result = round_rounded(above, single, mode);
            assert_eq!(result.exceptions(), exceptions, "{mode:?}");
            if !result.overflow {
                assert_eq!(result.value, largest(single));
            }
        }
    }

    /// `mantissa * 2^-shift`, rounded to an integer the obvious way.
    fn rounded_shift(mantissa: u64, shift: u32, sign: bool, mode: RoundingMode) -> u64 {
        let wide = u128::from(mantissa) << 60;
        let (whole, rest) = match shift {
            0..=100 => (wide >> shift >> 60, (wide >> shift) % (1 << 60)),
            _ => (0, 1),
        };
        let lost = rest != 0 || (shift <= 100 && wide >> shift << shift != wide);
        let half = 1 << 59;
        let up = match mode {
            RoundingMode::Nearest => {
                let tie = rest == half && wide >> shift << shift == wide;
                rest >= half && (!tie || whole & 1 == 1)
            }
            RoundingMode::Zero => false,
            RoundingMode::PlusInfinity => lost && !sign,
            RoundingMode::MinusInfinity => lost && sign,
        };
        whole as u64 + u64::from(up)
    }

    #[test]
    fn extended_results_below_the_range_are_denormalized_and_rounded_once() {
        let mut random = Random(0x6888_2688_8268);
        for step in 0..40_000u32 {
            // Mantissas with few bits give ties and exact results.
            let keep = [!0, !0 << 32, !0 << 61, !0 << 63][step as usize % 4];
            let mantissa = (random.next() | INTEGER_BIT) & keep;
            let shift = step / 4 % 70;
            let sign = random.next() & 1 == 1;
            let mode = MODES[random.next() as usize % 4];
            // mantissa * 2^-shift units in the last place of exponent 0
            let a = Extended80::from_parts(sign, 1000, mantissa);
            let scale = -1000 - shift as i32;
            let expected = rounded_shift(mantissa, shift, sign, mode);
            let is_exact = shift == 0 || (shift < 64 && mantissa << (64 - shift) == 0);
            for result in [
                scal_rounded(a, Extended80::from_i32(scale), Precision::Extended, mode),
                mul_rounded(
                    a,
                    Extended80::from_parts(false, (16383 + scale) as u16, INTEGER_BIT),
                    Precision::Extended,
                    mode,
                ),
                div_rounded(
                    a,
                    Extended80::from_parts(false, (16383 - scale) as u16, INTEGER_BIT),
                    Precision::Extended,
                    mode,
                ),
            ] {
                let context = std::format!("{mantissa:016X} >> {shift} {sign} {mode:?}");
                assert_eq!(result.value.mantissa, expected, "{context}");
                assert_eq!(result.value.exponent, 0, "{context}");
                assert_eq!(result.value.sign, sign, "{context}");
                assert_eq!(result.underflow, shift > 0, "{context}");
                assert_eq!(result.inexact, !is_exact, "{context}");
                assert!(!result.overflow);
            }
        }
    }

    #[test]
    fn a_hopeless_underflow_is_zero_or_the_smallest_denormal() {
        let tiny = Extended80::from_i32(-40_000);
        for precision in PRECISIONS {
            let (smallest, _) = precision.exponent_range();
            let bits = precision.bits() as u16;
            let unit = match precision {
                Precision::Single | Precision::Double => {
                    Extended80::from_parts(false, smallest as u16 + 1 - bits, INTEGER_BIT)
                }
                // A register cannot hold these as normal numbers.
                _ => Extended80::from_parts(false, 0, 1 << (64 - bits)),
            };
            for (mode, positive, negative) in [
                (MODES[0], Extended80::ZERO, Extended80::ZERO),
                (MODES[1], Extended80::ZERO, Extended80::ZERO),
                (MODES[2], Extended80::ZERO, unit),
                (MODES[3], unit, Extended80::ZERO),
            ] {
                for (one, expected) in [(1.0, positive), (-1.0, negative)] {
                    let result = scal_rounded(ext(one), tiny, precision, mode);
                    let magnitude = Extended80 {
                        sign: false,
                        ..result.value
                    };
                    assert_eq!(magnitude, expected, "{precision:?} {mode:?}");
                    assert_eq!(result.value.sign, one < 0.0);
                    let both = exception::UNDERFLOW | exception::INEXACT;
                    assert_eq!(result.exceptions(), both);
                }
            }
        }
    }

    #[test]
    fn single_and_double_results_agree_with_ieee_at_the_ends_of_the_range() {
        let mut random = Random(0x6888_1688_8268);
        let near = RoundingMode::Nearest;
        let (mut denormals, mut infinities) = (0, 0);
        for step in 0..40_000u64 {
            // 24-bit operands, so that Extended holds a product exactly
            let (x, y) = (random.next(), random.next());
            let double = |bits: u64, exponent: u64| {
                f64::from_bits(bits & 1 << 63 | exponent << 52 | (bits & 0x7F_FFFF) << 29)
            };
            let spread = random.next() % 60;
            let (a, b) = if step & 1 == 0 {
                (double(x, 500), double(y, 1023 - 500 - 30 + spread))
            } else {
                (
                    double(x, 1500),
                    double(y, 1023 + 1023 - 1500 + 1000 + spread),
                )
            };
            let full = mul_rounded(ext(a), ext(b), Precision::Extended, near);
            assert!(!full.inexact);
            let result = mul_rounded(ext(a), ext(b), Precision::Double, near);
            let host = a * b;
            assert_eq!(result.value, ext(host), "{a:e} {b:e}");
            assert_eq!(result.overflow, host.is_infinite(), "{a:e} {b:e}");
            let below = full.value.exponent < ext(f64::MIN_POSITIVE).exponent;
            assert_eq!(result.underflow, below, "{a:e} {b:e}");
            if host.is_finite() {
                assert_eq!(result.inexact, result.value != full.value, "{a:e} {b:e}");
            }
            denormals += u32::from(host != 0.0 && host.abs() < f64::MIN_POSITIVE);
            infinities += u32::from(host.is_infinite());

            // The same product scaled to the ends of the single range
            let single = |bits: u64, exponent: u64| {
                f32::from_bits(
                    (bits >> 32) as u32 & 1 << 31
                        | (exponent as u32) << 23
                        | bits as u32 & 0x7F_FFFF,
                )
            };
            let spread = spread % 30;
            let (a, b) = if step & 1 == 0 {
                (single(x, 60), single(y, 127 - 60 - 28 + spread))
            } else {
                (single(x, 200), single(y, 127 + 127 - 200 + 112 + spread))
            };
            let (c, d) = (ext(f64::from(a)), ext(f64::from(b)));
            let result = mul_rounded(c, d, Precision::Single, near);
            let host = a * b;
            assert_eq!(
                result.value,
                Extended80::from_f32_bits(host.to_bits()),
                "{a:e} {b:e}"
            );
            assert_eq!(result.overflow, host.is_infinite(), "{a:e} {b:e}");
            let sum = add_rounded(c, d, Precision::Single, near).value;
            assert_eq!(
                sum,
                Extended80::from_f32_bits((a + b).to_bits()),
                "{a:e} {b:e}"
            );
            let quotient = div_rounded(c, d, Precision::Single, near).value;
            assert_eq!(
                quotient,
                Extended80::from_f32_bits((a / b).to_bits()),
                "{a:e} {b:e}"
            );
        }
        assert!(
            denormals > 5000 && infinities > 5000,
            "{denormals} {infinities}"
        );
    }

    #[test]
    fn exponent_zero_has_the_same_bias_as_the_others() {
        let (full, near) = (Precision::Extended, RoundingMode::Nearest);
        let smallest_normal = Extended80::from_parts(false, 0, INTEGER_BIT);
        let next = Extended80::from_parts(false, 1, INTEGER_BIT);
        assert!(!smallest_normal.is_denormal());
        assert_eq!(
            add_rounded(smallest_normal, smallest_normal, full, near),
            exact(next)
        );
        assert_eq!(div(next, smallest_normal, full, near), ext(2.0));
        let unit = Extended80::from_parts(false, 0, 1);
        assert_eq!(div(smallest_normal, unit, full, near), ext(2f64.powi(63)));
        // Adding denormals can carry into the integer bit.
        let half = Extended80::from_parts(false, 0, INTEGER_BIT >> 1);
        assert_eq!(add_rounded(half, half, full, near), exact(smallest_normal));
        let sum = add_rounded(half, unit, full, near);
        assert_eq!(
            sum.value,
            Extended80::from_parts(false, 0, INTEGER_BIT >> 1 | 1)
        );
        assert_eq!(sum.exceptions(), exception::UNDERFLOW);
        assert_eq!(sqrt(unit, full, near), ext(2f64.powi(-1000)).scaled(-7223));
    }

    impl Extended80 {
        fn scaled(self, power: i32) -> Self {
            Self::from_parts(
                self.sign,
                (i32::from(self.exponent) + power) as u16,
                self.mantissa,
            )
        }
    }

    #[test]
    fn a_move_of_a_nan_keeps_its_sign() {
        for sign in [false, true] {
            let nan = Extended80::from_parts(sign, EXPONENT_MAX, 0xC000_0000_0000_0001);
            let near = RoundingMode::Nearest;
            assert_eq!(neg(nan, Precision::Extended, near), nan);
            assert_eq!(abs(nan, Precision::Extended, near), nan);
        }
    }

    #[test]
    fn an_intermediate_mantissa_rounds_with_all_that_is_below_it() {
        let result = Intermediate {
            sign: false,
            exponent: 40000,
            mantissa: 1 << 63,
            guard: false,
            sticky: true,
        };
        for (precision, last) in [
            (Precision::Single, 1 << 40),
            (Precision::Double, 1 << 11),
            (Precision::Extended, 1),
        ] {
            let up = result.with_rounded_mantissa(precision, RoundingMode::PlusInfinity);
            assert_eq!((up.mantissa, up.exponent), (1 << 63 | last, 40000));
            let down = result.with_rounded_mantissa(precision, RoundingMode::Zero);
            assert_eq!(down.mantissa, 1 << 63);
        }
    }
}
