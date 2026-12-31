//! Packed decimal (BCD) conversions.

use core::cmp::Ordering;

use super::arith::{finish, quiet_nan, Rounded};
use super::extended::{Extended80, BIAS, EXPONENT_MAX};
use super::registers::exception;
use super::round::{Precision, RoundingMode};

fn digit(word: u32, shift: u32) -> u32 {
    (word >> shift) & 0xF
}

/// Decode a 96-bit packed decimal value into an extended value.
///
/// Layout (three longs): `w0` holds the mantissa and exponent signs, four
/// exponent digits and mantissa digit 0; `w1`/`w2` hold digits 1-16.
pub fn from_packed(words: [u32; 3], precision: Precision, mode: RoundingMode) -> Extended80 {
    from_packed_with_flags(words, precision, mode).0
}

/// Like [`from_packed`], also reporting whether the conversion was inexact.
pub fn from_packed_with_flags(
    words: [u32; 3],
    precision: Precision,
    mode: RoundingMode,
) -> (Extended80, bool) {
    let negative = words[0] & 0x8000_0000 != 0;
    if ((words[0] >> 16) & 0x7FFF) == 0x7FFF {
        // An infinity or a NaN, with the mantissa of the extended format.
        let mantissa = (u64::from(words[1]) << 32) | u64::from(words[2]);
        return (
            Extended80::from_parts(negative, EXPONENT_MAX, mantissa),
            false,
        );
    }

    let mut mantissa = u64::from(words[0] & 0xF);
    for index in (0..8).rev() {
        mantissa = mantissa * 10 + u64::from(digit(words[1], index * 4));
    }
    for index in (0..8).rev() {
        mantissa = mantissa * 10 + u64::from(digit(words[2], index * 4));
    }
    if mantissa == 0 {
        return (Extended80::from_parts(negative, 0, 0), false);
    }

    // The fourth digit is for stores only (MC68881 User's Manual, figure 3-11).
    let mut exponent = digit(words[0], 24) as i32 * 100
        + digit(words[0], 20) as i32 * 10
        + digit(words[0], 16) as i32;
    if words[0] & 0x4000_0000 != 0 {
        exponent = -exponent;
    }
    // The 17-digit integer is 10^16 times the decimal mantissa.
    exponent -= 16;

    let rounded = round_decimal(negative, mantissa, exponent, precision, mode);
    (rounded.value, rounded.inexact)
}

/// Round `mantissa * 10^exponent` once, from its exact value. The mantissa is
/// not zero.
fn round_decimal(
    negative: bool,
    mantissa: u64,
    exponent: i32,
    precision: Precision,
    mode: RoundingMode,
) -> Rounded {
    // Beyond these powers even the smallest and largest mantissa are out of
    // range, by more than rounding can bring back.
    let exponent = exponent.clamp(-5100, 5000);
    // The value is numerator / denominator * 2^exponent.
    let mut numerator = Wide::new(mantissa);
    let mut denominator = Wide::new(1);
    if exponent < 0 {
        denominator.scale_by_power_of_five(exponent.unsigned_abs());
    } else {
        numerator.scale_by_power_of_five(exponent.unsigned_abs());
    }
    // Bring the quotient to between a half and two, then to its first 64 bits.
    let mut power = numerator.bits() as i32 - denominator.bits() as i32;
    if power < 0 {
        numerator.scale_by_power_of_two(power.unsigned_abs());
    } else {
        denominator.scale_by_power_of_two(power.unsigned_abs());
    }
    if numerator.compare(&denominator).is_lt() {
        numerator.multiply(2);
        power -= 1;
    }
    let mut next_bit = || {
        let bit = numerator.compare(&denominator).is_ge();
        if bit {
            numerator.subtract(&denominator);
        }
        numerator.multiply(2);
        bit
    };
    let mut quotient = 0;
    for _ in 0..64 {
        quotient = quotient << 1 | u64::from(next_bit());
    }
    let guard = next_bit();
    let sticky = !numerator.is_zero();
    let exponent = exponent + power + i32::from(BIAS);
    finish(negative, quotient, guard, sticky, exponent, precision, mode)
}

/// An unsigned integer wide enough for any ratio a conversion needs.
///
/// The largest is 2^16445, the denominator of the smallest denormal, scaled
/// up by one more digit. A load needs 5^5100, which is below 2^11842, and a
/// bit or two more.
struct Wide {
    words: [u32; Self::WORDS],
    /// How many of the low words may be nonzero.
    used: usize,
}

impl Wide {
    const WORDS: usize = 520;

    fn new(value: u64) -> Self {
        let mut words = [0; Self::WORDS];
        words[0] = value as u32;
        words[1] = (value >> 32) as u32;
        Self { words, used: 2 }
    }

    fn multiply(&mut self, factor: u32) {
        let mut carry = 0u64;
        for word in &mut self.words[..self.used] {
            carry += u64::from(*word) * u64::from(factor);
            *word = carry as u32;
            carry >>= 32;
        }
        if carry != 0 {
            self.words[self.used] = carry as u32;
            self.used += 1;
        }
    }

    fn scale_by_power_of_ten(&mut self, exponent: u32) {
        for _ in 0..exponent / 9 {
            self.multiply(1_000_000_000);
        }
        self.multiply(10u32.pow(exponent % 9));
    }

    fn scale_by_power_of_five(&mut self, exponent: u32) {
        for _ in 0..exponent / 13 {
            self.multiply(5u32.pow(13));
        }
        self.multiply(5u32.pow(exponent % 13));
    }

    /// The number of bits up to the highest one that is set.
    fn bits(&self) -> u32 {
        self.words[..self.used]
            .iter()
            .rposition(|&word| word != 0)
            .map_or(0, |i| 32 * (i as u32 + 1) - self.words[i].leading_zeros())
    }

    fn scale_by_power_of_two(&mut self, exponent: u32) {
        for _ in 0..exponent / 31 {
            self.multiply(1 << 31);
        }
        self.multiply(1 << (exponent % 31));
    }

    fn compare(&self, other: &Self) -> Ordering {
        let used = self.used.max(other.used);
        self.words[..used]
            .iter()
            .rev()
            .cmp(other.words[..used].iter().rev())
    }

    /// Subtract a value no larger than this one.
    fn subtract(&mut self, other: &Self) {
        let mut borrow = false;
        for (word, take) in self.words[..self.used].iter_mut().zip(&other.words) {
            let (partial, first) = word.overflowing_sub(*take);
            let (result, second) = partial.overflowing_sub(u32::from(borrow));
            *word = result;
            borrow = first || second;
        }
    }

    fn is_zero(&self) -> bool {
        self.words[..self.used].iter().all(|word| *word == 0)
    }
}

/// A positive finite value as decimal digits: the integer they spell, how many
/// there are, the power of ten of the first, and whether any were dropped.
///
/// `k` above zero asks for that many digits; otherwise `-k` is the number to
/// the right of the decimal point. There is always at least one and never more
/// than 17. The digits are rounded once, from the exact value.
fn decimal_digits(value: Extended80, k: i32, mode: RoundingMode) -> (u64, u32, i32, bool) {
    // The value is mantissa * 2^power, held as numerator / denominator and
    // scaled by powers of ten to lie in [1, 10).
    let power = i32::from(value.exponent) - i32::from(BIAS) - 63;
    let leading = power + 63 - value.mantissa.leading_zeros() as i32;
    // log10(2) is just above 0.30102, and the loops below settle the rest.
    let mut exponent = (i64::from(leading) * 30102 / 100_000) as i32;
    let mut numerator = Wide::new(value.mantissa);
    let mut denominator = Wide::new(1);
    if exponent > 0 {
        denominator.scale_by_power_of_ten(exponent.unsigned_abs());
    } else {
        numerator.scale_by_power_of_ten(exponent.unsigned_abs());
    }
    if power < 0 {
        denominator.scale_by_power_of_two(power.unsigned_abs());
    } else {
        numerator.scale_by_power_of_two(power.unsigned_abs());
    }
    while numerator.compare(&denominator).is_lt() {
        numerator.multiply(10);
        exponent -= 1;
    }
    loop {
        denominator.multiply(10);
        if numerator.compare(&denominator).is_lt() {
            break;
        }
        exponent += 1;
    }

    // The denominator is now ten times the first digit's weight.
    let count = if k > 0 { k } else { exponent + 1 - k }.clamp(1, 17) as u32;
    let mut digits = 0u64;
    for _ in 0..count {
        numerator.multiply(10);
        let mut digit = 0;
        while numerator.compare(&denominator).is_ge() {
            numerator.subtract(&denominator);
            digit += 1;
        }
        digits = digits * 10 + digit;
    }

    let inexact = !numerator.is_zero();
    numerator.multiply(2);
    let round_up = match mode {
        RoundingMode::Nearest => match numerator.compare(&denominator) {
            Ordering::Greater => true,
            Ordering::Equal => digits & 1 == 1,
            Ordering::Less => false,
        },
        RoundingMode::Zero => false,
        RoundingMode::PlusInfinity => inexact && !value.sign,
        RoundingMode::MinusInfinity => inexact && value.sign,
    };
    digits += u64::from(round_up);
    if digits == 10u64.pow(count) {
        digits /= 10;
        exponent += 1;
    }
    (digits, count, exponent, inexact)
}

/// Encode an extended value as a 96-bit packed decimal with k-factor `k`, and
/// give the exception-status bits the store sets.
pub fn to_packed(value: Extended80, k: i32, mode: RoundingMode) -> ([u32; 3], u8) {
    let sign = if value.sign { 0x8000_0000 } else { 0 };
    if value.is_nan() || value.is_infinite() {
        let mut words = [sign | 0x7FFF_0000, 0, 0];
        if value.is_nan() {
            let mantissa = quiet_nan(value).mantissa;
            words[1] = (mantissa >> 32) as u32;
            words[2] = mantissa as u32;
        }
        return (words, 0);
    }
    let mut exceptions = if k > 17 { exception::OPERR } else { 0 };
    if value.is_zero() {
        return ([sign, 0, 0], exceptions);
    }

    let (digits, count, exponent, inexact) = decimal_digits(value, k, mode);
    if inexact {
        exceptions |= exception::INEXACT;
    }
    let mut words = [sign, 0, 0];
    if exponent < 0 {
        words[0] |= 0x4000_0000;
    }
    let exponent = exponent.unsigned_abs();
    if exponent > 999 {
        exceptions |= exception::OPERR;
    }
    for (power, shift) in [(1000, 12), (100, 24), (10, 20), (1, 16)] {
        words[0] |= (exponent / power % 10) << shift;
    }
    // Digit 0 is alone in the first word; 1-16 fill the other two.
    let mut rest = digits * 10u64.pow(17 - count);
    for word in words[1..].iter_mut().rev() {
        for shift in (0..32).step_by(4) {
            *word |= ((rest % 10) as u32) << shift;
            rest /= 10;
        }
    }
    words[0] |= rest as u32;
    (words, exceptions)
}

#[cfg(test)]
mod tests {
    use super::*;

    const INTEGER_BIT: u64 = 0x8000_0000_0000_0000;

    fn value(result: Extended80) -> f64 {
        f64::from_bits(result.to_f64_bits(RoundingMode::Nearest))
    }

    #[test]
    fn decodes_one_and_a_half() {
        let words = [0x0000_0001, 0x5000_0000, 0];
        let result = from_packed(words, Precision::Extended, RoundingMode::Nearest);
        assert_eq!(value(result), 1.5);
    }

    #[test]
    fn decodes_exponent_and_sign() {
        // 150 = 1.5e16 * 10^(2-16)
        let words = [0x8002_0001, 0x5000_0000, 0];
        let result = from_packed(words, Precision::Extended, RoundingMode::Nearest);
        assert_eq!(value(result), -150.0);
    }

    #[test]
    fn decodes_zero() {
        let result = from_packed([0, 0, 0], Precision::Extended, RoundingMode::Nearest);
        assert!(result.is_zero());
    }

    #[test]
    fn a_nan_keeps_its_whole_mantissa_both_ways() {
        let near = RoundingMode::Nearest;
        for (stored, words) in [
            (
                0xE5E7_A6A9_8DEB_B7A5,
                [0xFFFF_0000, 0xE5E7_A6A9, 0x8DEB_B7A5],
            ),
            (
                0x25E7_A6A9_8DEB_B7A5,
                [0xFFFF_0000, 0x65E7_A6A9, 0x8DEB_B7A5],
            ), // made quiet
        ] {
            let nan = Extended80::from_parts(true, EXPONENT_MAX, stored);
            assert_eq!(to_packed(nan, 5, near), (words, 0));
        }
        let signaling = [0x7FFF_0000, 0x8000_0000, 1];
        let expected = Extended80::from_parts(false, EXPONENT_MAX, INTEGER_BIT | 1);
        assert_eq!(from_packed(signaling, Precision::Extended, near), expected);
    }

    #[test]
    fn a_load_takes_three_exponent_digits() {
        // 1.5 with a fourth digit of 7
        let result = from_packed(
            [0x7001, 0x5000_0000, 0],
            Precision::Extended,
            RoundingMode::Nearest,
        );
        assert_eq!(value(result), 1.5);
    }

    #[test]
    fn encodes_and_decodes_round_trip() {
        for x in [1.5f64, -150.0, 0.25, 123456789.0, -0.001] {
            let value = Extended80::from_f64_bits(x.to_bits());
            let (words, _) = to_packed(value, 17, RoundingMode::Nearest);
            let back = from_packed(words, Precision::Extended, RoundingMode::Nearest);
            let back = f64::from_bits(back.to_f64_bits(RoundingMode::Nearest));
            assert!(
                (back - x).abs() <= 1e-15 * x.abs().max(1.0),
                "{x} -> {back}"
            );
        }
    }

    fn packed(value: f64, k: i32) -> ([u32; 3], u8) {
        let value = Extended80::from_f64_bits(value.to_bits());
        to_packed(value, k, RoundingMode::Nearest)
    }

    #[test]
    fn the_k_factor_counts_digits() {
        // The table under FMOVE's k-factor field in M68000PRM
        for (k, words) in [
            (-5, [0x0004_0001, 0x2345_6787, 0x7000_0000]),
            (-3, [0x0004_0001, 0x2345_6790, 0]),
            (-1, [0x0004_0001, 0x2345_7000, 0]),
            (0, [0x0004_0001, 0x2346_0000, 0]),
            (1, [0x0004_0001, 0, 0]),
            (3, [0x0004_0001, 0x2300_0000, 0]),
            (5, [0x0004_0001, 0x2346_0000, 0]),
        ] {
            assert_eq!(packed(12345.678765, k), (words, exception::INEXACT), "{k}");
        }
    }

    #[test]
    fn digits_agree_with_the_hosts_decimal_formatting() {
        let mut state = 0x6888_1688_8168u64;
        for _ in 0..4000 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let exponent = 23 + state % 2000;
            let value = f64::from_bits(state >> 63 << 63 | exponent << 52 | state >> 12);
            let k = (state % 17) as i32 + 1;
            // Rust prints correctly rounded digits: -d.ddde-dd
            let text = std::format!("{:.*e}", k as usize - 1, value);
            let (mantissa, power) = text.split_once('e').unwrap();
            let power: i32 = power.parse().unwrap();
            let mut digits = mantissa
                .chars()
                .filter(char::is_ascii_digit)
                .map(|digit| digit.to_digit(10).unwrap());
            let mut words = [digits.next().unwrap(), 0, 0];
            for (index, digit) in digits.enumerate() {
                words[1 + index / 8] |= digit << (28 - 4 * (index % 8));
            }
            let size = power.unsigned_abs();
            words[0] |= (size / 100) << 24 | (size / 10 % 10) << 20 | (size % 10) << 16;
            words[0] |= u32::from(power < 0) << 30 | u32::from(value < 0.0) << 31;
            assert_eq!(packed(value, k).0, words, "{value:e} {k}");
            // Reading them rounds once too.
            let back = from_packed(words, Precision::Double, RoundingMode::Nearest);
            let host: f64 = text.parse().unwrap();
            assert_eq!(back.to_f64_bits(RoundingMode::Nearest), host.to_bits());
        }
    }

    #[test]
    fn digits_round_once_in_the_fpcr_mode() {
        let pack = |value: f64, mode| {
            let value = Extended80::from_f64_bits(value.to_bits());
            to_packed(value, 2, mode).0
        };
        for (value, mode, words) in [
            (1.25, RoundingMode::Nearest, [1, 0x2000_0000, 0]),
            (1.75, RoundingMode::Nearest, [1, 0x8000_0000, 0]),
            (1.25, RoundingMode::Zero, [1, 0x2000_0000, 0]),
            (1.25, RoundingMode::PlusInfinity, [1, 0x3000_0000, 0]),
            (1.25, RoundingMode::MinusInfinity, [1, 0x2000_0000, 0]),
            (
                -1.25,
                RoundingMode::PlusInfinity,
                [0x8000_0001, 0x2000_0000, 0],
            ),
            (
                -1.25,
                RoundingMode::MinusInfinity,
                [0x8000_0001, 0x3000_0000, 0],
            ),
            (9.96, RoundingMode::Nearest, [0x0001_0001, 0, 0]), // carries to 10
            (1.5, RoundingMode::PlusInfinity, [1, 0x5000_0000, 0]), // exact
        ] {
            assert_eq!(pack(value, mode), words, "{value} {mode:?}");
        }
        // Nothing is left of a value below the last digit but one digit.
        assert_eq!(packed(0.0078, 0).0, [0x4003_0008, 0, 0]);
    }

    #[test]
    fn packed_stores_report_what_the_manual_lists() {
        let operr = exception::OPERR;
        assert_eq!(packed(1.5, 17), ([1, 0x5000_0000, 0], 0));
        assert_eq!(packed(1.5, 18), ([1, 0x5000_0000, 0], operr));
        assert_eq!(packed(1.5, 63), ([1, 0x5000_0000, 0], operr));
        assert_eq!(packed(-0.0, 1), ([0x8000_0000, 0, 0], 0));
        assert_eq!(packed(0.0, 18), ([0, 0, 0], operr));
        assert_eq!(packed(f64::NEG_INFINITY, 1), ([0xFFFF_0000, 0, 0], 0));
        // A fourth exponent digit: the ends of the range, from a wider
        // computation than this one
        let near = RoundingMode::Nearest;
        for (value, words) in [
            (
                Extended80::from_parts(false, 0x7FFE, u64::MAX),
                [0x0932_4001, 0x1897_3149, 0x5357_2318],
            ),
            (
                Extended80::from_parts(false, 1, INTEGER_BIT),
                [0x4932_4003, 0x3621_0314, 0x3112_0935],
            ),
            (
                Extended80::from_parts(false, 0, INTEGER_BIT),
                [0x4932_4001, 0x6810_5157, 0x1556_0468],
            ),
            (
                Extended80::from_parts(false, 0, 1),
                [0x4951_4001, 0x8225_9976, 0x5941_2373],
            ),
        ] {
            assert_eq!(
                to_packed(value, 17, near),
                (words, operr | exception::INEXACT),
                "{value:?}"
            );
        }
        let thousand = Extended80::from_f64_bits(1e300f64.to_bits());
        assert_eq!(to_packed(thousand, 1, near).1 & operr, 0);
    }

    #[test]
    fn flags_inexact_decimals() {
        // 1.5 is exactly representable.
        let words = [0x0000_0001, 0x5000_0000, 0];
        assert!(!from_packed_with_flags(words, Precision::Extended, RoundingMode::Nearest).1);
        // 0.1 is not.
        let words = [0x4001_0001, 0, 0];
        let (value, inexact) =
            from_packed_with_flags(words, Precision::Extended, RoundingMode::Nearest);
        assert!(inexact);
        assert!((f64::from_bits(value.to_f64_bits(RoundingMode::Nearest)) - 0.1).abs() < 1e-18);
    }

    #[test]
    fn wide_subtraction_borrows_across_zero_words() {
        // 2^64 - 1
        let mut wide = Wide::new(1);
        wide.scale_by_power_of_two(64);
        wide.subtract(&Wide::new(1));
        assert!(wide.compare(&Wide::new(u64::MAX)).is_eq());
    }

    #[test]
    fn decodes_the_ends_of_the_extended_range() {
        for value in [
            Extended80::from_parts(false, 0, 1 << 40),
            Extended80::from_parts(true, 0, INTEGER_BIT | 1 << 62),
            Extended80::from_parts(false, 0x7FFE, INTEGER_BIT | 1 << 62),
        ] {
            // A load takes no exponent this long, but the conversion does.
            let near = RoundingMode::Nearest;
            let (digits, _, exponent, _) = decimal_digits(value, 17, near);
            let full = Precision::Extended;
            let back = round_decimal(value.sign, digits, exponent - 16, full, near).value;
            assert_eq!(back.sign, value.sign);
            assert_eq!(back.exponent, value.exponent);
            // 17 digits and a few roundings are within 2^-48 of it.
            let error = back.mantissa.abs_diff(value.mantissa);
            assert!(error <= value.mantissa >> 48, "{value:?} {back:?}");
        }
    }
}
