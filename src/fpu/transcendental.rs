//! The FPU's transcendental functions.
//!
//! Each is computed with a 128-bit mantissa, so its result is the nearest one the
//! destination precision has, by the FPCR's rounding mode, but for the rare
//! value within some 2^-50 units of the middle. The MC68881's own results are
//! typically within 64 units of extended precision (MC68881/MC68882 User's
//! Manual, 4.3.2), and which of those it gives is not documented.

use super::arith::{
    default_nan, exact, get_exponent, get_mantissa, quiet_nan, round_beside, Rounded,
};
use super::extended::{Extended80, BIAS};
use super::round::{Precision, RoundingMode};
use super::wide::Wide;

const ONE: Extended80 = Extended80::from_parts(false, BIAS, 1 << 63);

// Where a function comes close to its operand or to one, the difference has to
// be left to `Value::Beside` before it drops out of 128 bits.

/// Below two to this power, a difference of the operand's own size is less than
/// half a unit in the last place.
const NEXT_POWER: i32 = -64;

/// Below two to this power, a difference of the size of the operand's square
/// is.
const NEXT_SQUARE: i32 = -32;

/// From two to this power, `e^-x` is.
const ONE_EXPONENTIAL: i32 = 6;

/// From two to this power, powers are out of range even if the base is two, and
/// even for the 17-bit exponent that an overflow's handler is told.
const NO_POWER: i32 = 16;

/// The mantissa of the square root of two.
const SQRT_2: u128 = 0xB504_F333_F9DE_6484_597D_89B3_754A_BE9F;

/// π/2.
const PI_OVER_2: Wide = Wide::positive(0, 0xC90F_DAA2_2168_C234_C4C6_628B_80DC_1CD1);
/// π/6.
const PI_OVER_6: Wide = Wide::positive(-1, 0x860A_91C1_6B9B_2C23_2DD9_9707_AB3D_688B);
/// The square root of three.
const SQRT_3: Wide = Wide::positive(0, 0xDDB3_D742_C265_539D_92BA_16B8_3C5C_1DC5);
/// The natural logarithm of two.
const LN_2: Wide = Wide::positive(-1, 0xB172_17F7_D1CF_79AB_C9E3_B398_03F2_F6AF);
/// The natural logarithm of ten.
const LN_10: Wide = Wide::positive(1, 0x935D_8DDD_AAA8_AC16_EA56_D62B_82D3_0A29);
/// The base-2 logarithm of e.
const LOG2_E: Wide = Wide::positive(0, 0xB8AA_3B29_5C17_F0BB_BE87_FED0_691D_3E89);
/// The base-10 logarithm of e.
const LOG10_E: Wide = Wide::positive(-2, 0xDE5B_D8A9_3728_7195_355B_AAAF_AD33_DC32);
/// The base-2 logarithm of ten.
const LOG2_10: Wide = Wide::positive(1, 0xD49A_784B_CD1B_8AFE_492B_F6FF_4DAF_DB4D);

/// What a function comes to, before it is rounded.
enum Value {
    /// This value, whatever the precision.
    Exact(Extended80),
    /// This value.
    Rational(Wide),
    /// An irrational value that this is as good as.
    Irrational(Wide),
    /// Less than half a unit in the last place from this value: further from
    /// zero, or closer.
    Beside(Extended80, bool),
}

use Value::{Beside, Exact, Irrational, Rational};

fn infinity(negative: bool) -> Extended80 {
    Extended80::infinity(negative)
}

fn magnitude(a: Extended80) -> Extended80 {
    Extended80::from_parts(false, a.exponent, a.mantissa)
}

/// Whether the magnitude of a finite value is at least `2^power`.
fn reaches(a: Extended80, power: i32) -> bool {
    !a.is_zero() && Wide::from_extended(a).exponent() >= power
}

/// How the magnitude of a finite value compares with one.
fn compare_one(a: Extended80) -> core::cmp::Ordering {
    let wide = Wide::from_extended(a);
    if wide.is_zero() {
        return core::cmp::Ordering::Less;
    }
    (wide.exponent(), wide.mantissa()).cmp(&(0, Wide::ONE.mantissa()))
}

/// The sum of a series that starts with `first`, where `next` makes each term
/// from the one before and its number, counted from one.
fn series(first: Wide, next: impl Fn(Wide, u32) -> Wide) -> Wide {
    let (mut sum, mut term) = (first, first);
    for n in 1..100 {
        term = next(term, n);
        if term.is_zero() || term.exponent() < sum.exponent() - 130 {
            break;
        }
        sum = sum.add(term);
    }
    sum
}

/// `z` ± `z^3 / 3` + `z^5 / 5` ± ...: the arctangent of a small value if the
/// signs alternate, and the inverse hyperbolic tangent if they do not.
fn odd_powers(z: Wide, alternate: bool) -> Wide {
    if z.is_zero() {
        return z;
    }
    let square = z.mul(z).negate_if(alternate);
    let (mut sum, mut power) = (z, z);
    for n in 1..100 {
        power = power.mul(square);
        if power.exponent() < sum.exponent() - 130 {
            break;
        }
        sum = sum.add(power.div_int(2 * n + 1));
    }
    sum
}

/// `e^x`, for an `x` of less than `2^16`.
fn exponential(x: Wide) -> Wide {
    let power = x.mul(LOG2_E).to_i32();
    power_series(x.sub(Wide::from_i32(power).mul(LN_2))).scale(power)
}

/// `e^x` for an `x` of at most about one.
fn power_series(x: Wide) -> Wide {
    series(Wide::ONE, |term, n| term.mul(x).div_int(n))
}

/// `e^x - 1`, for an `x` of less than `2^16`.
fn exponential_less_one(x: Wide) -> Wide {
    if x.exponent() < -1 {
        series(x, |term, n| term.mul(x).div_int(n + 1))
    } else {
        exponential(x).sub(Wide::ONE)
    }
}

/// A power whose exponent is beyond every precision's range, where `negative`
/// is the sign of its logarithm.
fn out_of_range(negative: bool) -> Wide {
    Wide::ONE.scale(if negative { -0x10_0000 } else { 0x10_0000 })
}

/// The natural logarithm of a positive `x`, as a power of two and the
/// logarithm of what is left, which lies between `√½` and `√2`.
fn split_logarithm(x: Wide) -> (i32, Wide) {
    let power = x.exponent() + i32::from(x.mantissa() > SQRT_2);
    let rest = x.scale(-power);
    let z = rest.sub(Wide::ONE).div(rest.add(Wide::ONE));
    (power, odd_powers(z, false).scale(1))
}

fn logarithm(x: Wide) -> Wide {
    let (power, rest) = split_logarithm(x);
    Wide::from_i32(power).mul(LN_2).add(rest)
}

/// The arctangent of a value that is not negative.
fn arctangent(x: Wide) -> Wide {
    if x.is_zero() || x.exponent() < -2 {
        return odd_powers(x, true);
    }
    if x.exponent() >= 0 && x != Wide::ONE {
        return PI_OVER_2.sub(arctangent(Wide::ONE.div(x)));
    }
    let z = x.mul(SQRT_3).sub(Wide::ONE).div(x.add(SQRT_3));
    PI_OVER_6.add(odd_powers(z, true))
}

/// The nearest multiple of π/2 to a positive value of at least one half,
/// counted modulo four, and what is left.
fn reduce(a: Extended80) -> (u32, Wide) {
    let (mantissa, exponent) = (
        (Wide::from_extended(a).mantissa() >> 64) as u64,
        Wide::from_extended(a).exponent() - 63,
    );
    // The value is mantissa * 2^exponent. Multiply by five words of 2/π, from
    // the first that can give less than a multiple of four.
    let skipped = (exponent - 2).max(0) as usize / 64;
    let mut product = [0u64; 6];
    let mut carry = 0u128;
    for (i, &word) in TWO_OVER_PI[skipped..skipped + 5].iter().enumerate().rev() {
        carry += u128::from(mantissa) * u128::from(word);
        product[i + 1] = carry as u64;
        carry >>= 64;
    }
    product[0] = carry as u64;
    // Bits above the binary point: 0 to 129.
    let whole = (384 - 320 - 64 * skipped as i32 + exponent) as u32;
    let mut fraction = shift_left(product, whole);
    let mut quadrant = match whole {
        0 => 0,
        1 => product[0] >> 63,
        _ => shift_left(product, whole - 2)[0] >> 62,
    } as u32;
    let negative = fraction[0] >> 63 != 0;
    if negative {
        quadrant += 1;
        let mut carry = true;
        for word in fraction.iter_mut().rev() {
            (*word, carry) = (!*word).overflowing_add(u64::from(carry));
        }
    }
    let zeros = fraction
        .iter()
        .position(|&word| word != 0)
        .map_or(0, |i| 64 * i as u32 + fraction[i].leading_zeros());
    let top = shift_left(fraction, zeros);
    let left = Wide::positive(
        -1 - zeros as i32,
        u128::from(top[0]) << 64 | u128::from(top[1]),
    );
    (quadrant & 3, left.mul(PI_OVER_2).negate_if(negative))
}

/// Shift a number of six words, the highest first, left by less than 384 bits.
fn shift_left(number: [u64; 6], shift: u32) -> [u64; 6] {
    let (words, bits) = ((shift / 64) as usize, shift % 64);
    let word = |i: usize| number.get(i).copied().unwrap_or(0);
    core::array::from_fn(|i| {
        let low = word(i + words + 1).checked_shr(64 - bits).unwrap_or(0);
        word(i + words) << bits | low
    })
}

/// The sine and cosine of a positive value.
fn sine_and_cosine(a: Extended80) -> (Wide, Wide) {
    let (quadrant, x) = if reaches(a, -1) {
        reduce(a)
    } else {
        (0, Wide::from_extended(a))
    };
    let square = x.mul(x).negate();
    let sine = series(x, |term, n| term.mul(square).div_int(2 * n * (2 * n + 1)));
    let cosine = series(Wide::ONE, |term, n| {
        term.mul(square).div_int((2 * n - 1) * 2 * n)
    });
    let (sine, cosine) = if quadrant & 1 == 0 {
        (sine, cosine)
    } else {
        (cosine, sine.negate())
    };
    (
        sine.negate_if(quadrant >= 2),
        cosine.negate_if(quadrant >= 2),
    )
}

/// An odd function that is its operand near zero, which `compute` gets the
/// magnitude of. `larger` says whether the function's magnitude is the larger.
fn odd(a: Extended80, larger: bool, compute: impl FnOnce(Extended80) -> Value) -> Value {
    if a.is_zero() {
        return Exact(a);
    }
    if a.is_finite() && !reaches(a, NEXT_SQUARE) {
        return Beside(a, larger);
    }
    let negate = |value: Extended80| {
        if value.is_nan() {
            value
        } else {
            Extended80::from_parts(a.sign, value.exponent, value.mantissa)
        }
    };
    match compute(magnitude(a)) {
        Exact(value) => Exact(negate(value)),
        Rational(value) => Rational(value.negate_if(a.sign)),
        Irrational(value) => Irrational(value.negate_if(a.sign)),
        Beside(value, further) => Beside(negate(value), further),
    }
}

/// A sine or cosine. Only zero has one that is exactly one or minus one, so
/// here those stand for values too close to them for 128 bits.
fn below_one(value: Wide) -> Value {
    if value == Wide::ONE {
        Beside(ONE, false)
    } else if value == Wide::ONE.negate() {
        Beside(Extended80::from_i32(-1), false)
    } else {
        Irrational(value)
    }
}

fn sine(a: Extended80) -> Value {
    odd(a, false, |a| {
        if a.is_infinite() {
            return Exact(default_nan());
        }
        below_one(sine_and_cosine(a).0)
    })
}

fn cosine(a: Extended80) -> Value {
    if a.is_infinite() {
        return Exact(default_nan());
    }
    if a.is_zero() {
        return Exact(ONE);
    }
    if !reaches(a, NEXT_SQUARE) {
        return Beside(ONE, false);
    }
    below_one(sine_and_cosine(magnitude(a)).1)
}

fn tangent(a: Extended80) -> Value {
    odd(a, true, |a| {
        if a.is_infinite() {
            return Exact(default_nan());
        }
        let (sine, cosine) = sine_and_cosine(a);
        Irrational(sine.div(cosine))
    })
}

fn inverse_tangent(a: Extended80) -> Value {
    odd(a, false, |a| {
        Irrational(if a.is_infinite() {
            PI_OVER_2
        } else {
            arctangent(Wide::from_extended(a))
        })
    })
}

fn inverse_sine(a: Extended80) -> Value {
    odd(a, true, |a| {
        if a.is_infinite() || compare_one(a).is_gt() {
            return Exact(default_nan());
        }
        if a == ONE {
            return Irrational(PI_OVER_2);
        }
        let x = Wide::from_extended(a);
        let square = Wide::ONE.sub(x).mul(Wide::ONE.add(x));
        Irrational(arctangent(x.div(square.sqrt())))
    })
}

fn inverse_cosine(a: Extended80) -> Value {
    if a.is_infinite() || compare_one(a).is_gt() {
        return Exact(default_nan());
    }
    if a == ONE {
        return Exact(Extended80::ZERO);
    }
    if magnitude(a) == ONE {
        return Irrational(PI_OVER_2.scale(1));
    }
    let x = Wide::from_extended(a);
    let tangent = Wide::ONE.sub(x).div(Wide::ONE.add(x)).sqrt();
    Irrational(arctangent(tangent).scale(1))
}

fn hyperbolic_sine(a: Extended80) -> Value {
    odd(a, true, |a| {
        if a.is_infinite() {
            return Exact(a);
        }
        if reaches(a, NO_POWER) {
            return Irrational(out_of_range(false));
        }
        // (e^x - e^-x) / 2 with e^x - 1 for e^x, so that nothing cancels
        let power = exponential_less_one(Wide::from_extended(a));
        let sum = power.add(power.div(power.add(Wide::ONE)));
        Irrational(sum.scale(-1))
    })
}

fn hyperbolic_cosine(a: Extended80) -> Value {
    if a.is_infinite() {
        return Exact(magnitude(a));
    }
    if a.is_zero() {
        return Exact(ONE);
    }
    if !reaches(a, NEXT_SQUARE) {
        return Beside(ONE, true);
    }
    if reaches(a, NO_POWER) {
        return Irrational(out_of_range(false));
    }
    let power = exponential(Wide::from_extended(magnitude(a)));
    Irrational(power.add(Wide::ONE.div(power)).scale(-1))
}

fn hyperbolic_tangent(a: Extended80) -> Value {
    odd(a, false, |a| {
        if a.is_infinite() {
            return Exact(ONE);
        }
        if reaches(a, ONE_EXPONENTIAL - 1) {
            // The difference is 2 e^-2x.
            return Beside(ONE, false);
        }
        let power = exponential_less_one(Wide::from_extended(a).scale(1));
        Irrational(power.div(power.add(Wide::TWO)))
    })
}

fn inverse_hyperbolic_tangent(a: Extended80) -> Value {
    odd(a, true, |a| {
        if a.is_infinite() || compare_one(a).is_gt() {
            return Exact(default_nan());
        }
        if a == ONE {
            return Exact(infinity(false));
        }
        let x = Wide::from_extended(a);
        Irrational(if reaches(a, -2) {
            logarithm(Wide::ONE.add(x).div(Wide::ONE.sub(x))).scale(-1)
        } else {
            odd_powers(x, false)
        })
    })
}

/// The answers that the powers of every base share, or `compute`'s.
fn power(a: Extended80, compute: impl FnOnce() -> Value) -> Value {
    if a.is_infinite() {
        Exact(if a.sign { Extended80::ZERO } else { a })
    } else if a.is_zero() {
        Exact(ONE)
    } else if !reaches(a, NEXT_POWER - 4) {
        Beside(ONE, !a.sign)
    } else if reaches(a, NO_POWER) {
        Irrational(out_of_range(a.sign))
    } else {
        compute()
    }
}

fn e_to_the(a: Extended80) -> Value {
    power(a, || Irrational(exponential(Wide::from_extended(a))))
}

fn two_to_the(a: Extended80) -> Value {
    power(a, || {
        let x = Wide::from_extended(a);
        let whole = x.to_i32();
        let fraction = x.sub(Wide::from_i32(whole));
        if fraction.is_zero() {
            Rational(Wide::ONE.scale(whole))
        } else {
            Irrational(power_series(fraction.mul(LN_2)).scale(whole))
        }
    })
}

fn ten_to_the(a: Extended80) -> Value {
    power(a, || {
        let x = Wide::from_extended(a);
        let whole = x.to_i32();
        if (0..=27).contains(&whole) && x == Wide::from_i32(whole) {
            // 10^27 is 5^27 * 2^27, and 5^27 fits an extended mantissa.
            let fives = Extended80::from_u64(5u64.pow(whole as u32));
            return Rational(Wide::from_extended(fives).scale(whole));
        }
        let twos = x.mul(LOG2_10).to_i32();
        let rest = x.mul(LN_10).sub(Wide::from_i32(twos).mul(LN_2));
        Irrational(power_series(rest).scale(twos))
    })
}

fn e_to_the_less_one(a: Extended80) -> Value {
    if a.is_zero() {
        return Exact(a);
    }
    let minus_one = Extended80::from_i32(-1);
    if a.is_infinite() {
        return Exact(if a.sign { minus_one } else { a });
    }
    if !reaches(a, NEXT_POWER) {
        return Beside(a, !a.sign);
    }
    if a.sign && reaches(a, ONE_EXPONENTIAL) {
        return Beside(minus_one, false);
    }
    if reaches(a, NO_POWER) {
        return Irrational(out_of_range(false));
    }
    Irrational(exponential_less_one(Wide::from_extended(a)))
}

/// The answers that the logarithms of every base share, or `compute`'s.
fn logarithm_of(a: Extended80, compute: impl FnOnce(Wide) -> Value) -> Value {
    if a.is_zero() {
        Exact(infinity(true))
    } else if a.sign {
        Exact(default_nan())
    } else if a.is_infinite() {
        Exact(a)
    } else if a == ONE {
        Exact(Extended80::ZERO)
    } else {
        compute(Wide::from_extended(a))
    }
}

fn natural_logarithm(a: Extended80) -> Value {
    logarithm_of(a, |x| Irrational(logarithm(x)))
}

fn logarithm_to_base_two(a: Extended80) -> Value {
    logarithm_of(a, |x| {
        let (power, rest) = split_logarithm(x);
        let power = Wide::from_i32(power);
        if rest.is_zero() {
            Rational(power)
        } else {
            Irrational(power.add(rest.mul(LOG2_E)))
        }
    })
}

fn logarithm_to_base_ten(a: Extended80) -> Value {
    logarithm_of(a, |x| {
        let value = logarithm(x).mul(LOG10_E);
        let whole = value.to_i32();
        if (1..=27).contains(&whole) {
            let fives = Extended80::from_u64(5u64.pow(whole as u32));
            if x == Wide::from_extended(fives).scale(whole) {
                return Rational(Wide::from_i32(whole));
            }
        }
        Irrational(value)
    })
}

fn logarithm_of_one_more(a: Extended80) -> Value {
    if a.is_zero() {
        return Exact(a);
    }
    if a.sign && (a.is_infinite() || compare_one(a).is_ge()) {
        let pole = magnitude(a) == ONE;
        return Exact(if pole { infinity(true) } else { default_nan() });
    }
    if a.is_infinite() {
        return Exact(a);
    }
    if !reaches(a, NEXT_POWER) {
        return Beside(a, a.sign);
    }
    let x = Wide::from_extended(a);
    Irrational(if reaches(a, -2) {
        logarithm(Wide::ONE.add(x))
    } else {
        odd_powers(x.div(Wide::TWO.add(x)), false).scale(1)
    })
}

/// A function of one operand that has no arithmetic definition.
#[derive(Clone, Copy)]
pub struct Monadic(fn(Extended80) -> Value);

impl Monadic {
    /// FSIN, and the sine of FSINCOS.
    pub const SINE: Self = Self(sine);
    /// FCOS, and the cosine of FSINCOS.
    pub const COSINE: Self = Self(cosine);

    /// The function of an FPU command word's low seven bits, other than the
    /// ones that only round their operand.
    pub fn of_command(command: u16) -> Option<Self> {
        Some(Self(match command {
            0x02 => hyperbolic_sine,
            0x06 => logarithm_of_one_more,
            0x08 => e_to_the_less_one,
            0x09 => hyperbolic_tangent,
            0x0A => inverse_tangent,
            0x0C => inverse_sine,
            0x0D => inverse_hyperbolic_tangent,
            0x0E => sine,
            0x0F => tangent,
            0x10 => e_to_the,
            0x11 => two_to_the,
            0x12 => ten_to_the,
            0x14 => natural_logarithm,
            0x15 => logarithm_to_base_ten,
            0x16 => logarithm_to_base_two,
            0x19 => hyperbolic_cosine,
            0x1C => inverse_cosine,
            0x1D => cosine,
            0x1E => |a| Exact(get_exponent(a)),
            0x1F => |a| Exact(get_mantissa(a)),
            _ => return None,
        }))
    }

    /// Apply the function.
    pub fn apply(self, a: Extended80, precision: Precision, mode: RoundingMode) -> Rounded {
        if a.is_nan() {
            return exact(quiet_nan(a));
        }
        match self.0(a) {
            Exact(value) => exact(value),
            Rational(value) => value.round(false, precision, mode),
            Irrational(value) => value.round(true, precision, mode),
            Beside(value, further) => round_beside(value, further, precision, mode),
        }
    }
}

/// The first 16,640 bits of 2/π after the binary point.
const TWO_OVER_PI: [u64; 260] = [
    0xA2F9_836E_4E44_1529,
    0xFC27_57D1_F534_DDC0,
    0xDB62_9599_3C43_9041,
    0xFE51_63AB_DEBB_C561,
    0xB724_6E3A_424D_D2E0,
    0x0649_2EEA_09D1_921C,
    0xFE1D_EB1C_B129_A73E,
    0xE882_35F5_2EBB_4484,
    0xE99C_7026_B45F_7E41,
    0x3991_D639_8353_39F4,
    0x9C84_5F8B_BDF9_283B,
    0x1FF8_97FF_DE05_980F,
    0xEF2F_118B_5A0A_6D1F,
    0x6D36_7ECF_27CB_09B7,
    0x4F46_3F66_9E5F_EA2D,
    0x7527_BAC7_EBE5_F17B,
    0x3D07_39F7_8A52_92EA,
    0x6BFB_5FB1_1F8D_5D08,
    0x5603_3046_FC7B_6BAB,
    0xF0CF_BC20_9AF4_361D,
    0xA9E3_9161_5EE6_1B08,
    0x6599_855F_14A0_6840,
    0x8DFF_D880_4D73_2731,
    0x0606_1556_CA73_A8C9,
    0x60E2_7BC0_8C6B_47C4,
    0x19C3_67CD_DCE8_092A,
    0x8359_C476_8B96_1CA6,
    0xDDAF_44D1_5719_053E,
    0xA5FF_0705_3F7E_33E8,
    0x32C2_DE4F_9832_7DBB,
    0xC33D_26EF_6B1E_5EF8,
    0x9F3A_1F35_CAF2_7F1D,
    0x87F1_2190_7C7C_246A,
    0xFA6E_D577_2D30_433B,
    0x15C6_14B5_9D19_C3C2,
    0xC4AD_414D_2C5D_000C,
    0x467D_862D_71E3_9AC6,
    0x9B00_6233_7CD2_B497,
    0xA7B4_D555_37F6_3ED7,
    0x1810_A3FC_764D_2A9D,
    0x64AB_D770_F87C_6357,
    0xB07A_E715_1756_49C0,
    0xD9D6_3B38_84A7_CB23,
    0x2477_8AD6_2354_5AB9,
    0x1F00_1B0A_F1DF_CE19,
    0xFF31_9F6A_1E66_6157,
    0x9947_FBAC_D87F_7EB7,
    0x6522_89E8_3260_BFE6,
    0xCDC4_EF09_366C_D43F,
    0x5DD7_DE16_DE3B_5892,
    0x9BDE_2822_D2E8_8628,
    0x4D58_E232_CAC6_16E3,
    0x08CB_7DE0_50C0_17A7,
    0x1DF3_5BE0_1834_132E,
    0x6212_8301_4883_5B8E,
    0xF57F_B0AD_F2E9_1E43,
    0x4A48_D367_10D8_DDAA,
    0x425F_AECE_616A_A428,
    0x0AB4_99D3_F2A6_067F,
    0x775C_83C2_A388_3C61,
    0x7873_8A5A_8CAF_BDD7,
    0x6F63_A62D_CBBF_F4EF,
    0x818D_67C1_2645_CA55,
    0x36D9_CAD2_A828_8D61,
    0xC277_C912_1426_049B,
    0x4612_C459_C444_C5C8,
    0x91B2_4DF3_1700_AD43,
    0xD4E5_4929_10D5_FDFC,
    0xBE00_CC94_1EEE_CE70,
    0xF53E_1380_F1EC_C3E7,
    0xB328_F8C7_9405_933E,
    0x71C1_B309_2EF3_450B,
    0x9C12_887B_20AB_9FB5,
    0x2EC2_9247_2F32_7B6D,
    0x550C_90A7_721F_E76B,
    0x96CB_314A_1679_E279,
    0x4189_DFF4_9794_E884,
    0xE6E2_9731_996B_ED88,
    0x365F_5F0E_FDBB_B49A,
    0x486C_A467_4272_7132,
    0x5D8D_B815_9F09_E5BC,
    0x2531_8D39_74F7_1C05,
    0x3001_0C0D_6808_4B58,
    0xEE2C_90AA_4702_E774,
    0x24D6_BDA6_7DF7_7248,
    0x6EEF_169F_A694_8EF6,
    0x91B4_5153_D1F2_0ACF,
    0x3398_207E_4BF5_6863,
    0xB25F_3EDD_035D_407F,
    0x8985_2952_55C0_6437,
    0x10D8_6D32_4832_754C,
    0x5BD4_714E_6E54_45C1,
    0x090B_69F5_2AD5_6614,
    0x9D07_2750_045D_DB3B,
    0xB4C5_76EA_17F9_877D,
    0x6B49_BA27_1D29_6996,
    0xACCC_C654_14AD_6AE2,
    0x9089_D988_5072_2CBE,
    0xA404_9407_7770_30F3,
    0x27FC_00A8_71EA_49C2,
    0x663D_E064_83DD_9797,
    0x3FA3_FD94_438C_860D,
    0xDE41_319D_3992_8C70,
    0xDDE7_B717_3BDF_082B,
    0x3715_A080_5C93_805A,
    0x9211_10D8_E80F_AF80,
    0x6C4B_FFDB_0F90_3876,
    0x1859_15A5_62BB_CB61,
    0xB989_C7BD_4010_04F2,
    0xD227_7549_F6B6_EBBB,
    0x22DB_AA14_0A2F_2689,
    0x7683_6433_3B09_1A94,
    0x0EAA_3A51_C2A3_1DAE,
    0xEDAF_1226_5C4D_C26D,
    0x9C7A_2D97_56C0_833F,
    0x03F6_F009_8C40_2B99,
    0x316D_07B4_3915_200C,
    0x5BC3_D8C4_92F5_4BAD,
    0xC6A5_CA4E_CD37_A736,
    0xA9E6_9492_AB68_42DD,
    0xDE63_19EF_8C76_528B,
    0x6837_DBFC_ABA1_AE31,
    0x15DF_A1AE_00DA_FB0C,
    0x664D_64B7_05ED_3065,
    0x29BF_5657_3AFF_47B9,
    0xF96A_F3BE_75DF_9328,
    0x3080_ABF6_8C66_15CB,
    0x0406_22FA_1DE4_D9A4,
    0xB33D_8F1B_5709_CD36,
    0xE942_4EA4_BE13_B523,
    0x331A_AAF0_A865_4FA5,
    0xC1D2_0F3F_0BCD_785B,
    0x76F9_2304_8B7B_7217,
    0x8953_A6C6_E26E_6F00,
    0xEBEF_584A_9BB7_DAC4,
    0xBA66_AACF_CF76_1D02,
    0xD12D_F1B1_C199_8C77,
    0xADC3_DA48_86A0_5DF7,
    0xF480_C62F_F0AC_9AEC,
    0xDDBC_5C3F_6DDE_D01F,
    0xC790_B6DB_2A3A_25A3,
    0x9AAF_0093_53AD_0457,
    0xB6B4_2D29_7E80_4BA7,
    0x07DA_0EAA_76A1_597B,
    0x2A12_162D_B7DC_FDE5,
    0xFAFE_DB89_FDBE_896C,
    0x76E4_FCA9_0670_803E,
    0x156E_85FF_87FD_073E,
    0x2833_6761_8618_2AEA,
    0xBD4D_AFE7_B36E_6D8F,
    0x3967_955B_BF31_48D7,
    0x8416_DF30_432D_C735,
    0x6125_CE70_C9B8_CB30,
    0xFD6C_BFA2_00A4_E46C,
    0x05A0_DD5A_476F_21D2,
    0x1262_845C_B949_6170,
    0xE056_6B01_5299_3755,
    0x50B7_D51E_C4F1_335F,
    0x6E13_E430_5DA9_2E85,
    0xC3B2_1D36_32A1_A4B7,
    0x08D4_B1EA_21F7_16E4,
    0x698F_77FF_2780_030C,
    0x2D40_8DA0_CD4F_99A5,
    0x20D3_A2B3_0A5D_2F42,
    0xF9B4_CBDA_11D0_BE7D,
    0xC1DB_9BBD_17AB_81A2,
    0xCA5C_6A08_1755_2E55,
    0x0027_F014_7F86_07E1,
    0x640B_148D_4196_DEBE,
    0x872A_FDDA_B625_6B34,
    0x897B_FEF3_059E_BFB9,
    0x4F6A_68A8_2A4A_5AC4,
    0x4FBC_F82D_985A_D795,
    0xC7F4_8D4D_0DA6_3A20,
    0x5F57_A4B1_3F14_9538,
    0x8001_20CC_86DD_71B6,
    0xDEC9_F560_BF11_654D,
    0x6B07_01AC_B08C_D0C0,
    0xB248_5551_0EFB_1EC3,
    0x7295_3B06_A335_40C0,
    0x7BDC_06CC_45E0_FA29,
    0x4EC8_CAD6_41F3_E8DE,
    0x647C_D864_9B31_BED9,
    0xC397_A4D4_5877_C5E3,
    0x6913_DAF0_3C3A_BA46,
    0x1846_5F75_55F5_BDD2,
    0xC692_6E5D_2EAC_ED44,
    0x0E42_3E1C_87C4_61E9,
    0xFD29_F3D6_E7CA_7C22,
    0x3591_6FC5_E008_8DD7,
    0xFFE2_6A6E_C6FD_B0C1,
    0x0893_745D_7CB2_AD6B,
    0x9D6E_CD7B_723E_6A11,
    0xC6A9_CFF7_DF73_29BA,
    0xC9B5_5100_B70D_B2E2,
    0x24BA_7460_7DE5_8AD8,
    0x742C_150D_0C18_8194,
    0x667E_1629_0176_7A9F,
    0xBEFD_FDEF_4556_367E,
    0xD913_D9EC_B9BA_8BFC,
    0x97C4_27A8_31C3_6EF1,
    0x36C5_9456_A8D8_B5A8,
    0xB40E_CCCF_2D89_1234,
    0x576F_8956_2CE3_CE99,
    0xB920_D6AA_5E6B_9C2A,
    0x3ECC_5F11_4A0B_FDFB,
    0xF4E1_6D3B_8E2C_86E2,
    0x84D4_E9A9_B4FC_D1EE,
    0xEFC9_352E_6139_2F44,
    0x2138_C8D9_1B0A_FC81,
    0x6A4A_FBD8_1C2F_84B4,
    0x538C_994E_CC22_54DC,
    0x552A_D6C6_C096_190B,
    0xB870_1A64_9569_605A,
    0x26EE_523F_0F11_7F11,
    0xB5F4_F5CB_FC2D_BC34,
    0xEEBC_34CC_5DE8_605E,
    0xDD9B_8E67_EF33_92B8,
    0x17C9_9B58_61BC_57E1,
    0xC683_5110_3ED8_4871,
    0xDDDD_1C2D_A118_AF46,
    0x2C21_D7F3_5998_7AD9,
    0xC054_9EFA_864F_FC06,
    0x56AE_79E5_3622_8922,
    0xAD38_DC93_67AA_E855,
    0x3826_829B_E7CA_A40D,
    0x51B1_3399_0ED7_A948,
    0x0569_F0B2_65A7_887F,
    0x974C_8836_D1F9_B392,
    0x214A_827B_21CF_98DC,
    0x9F40_5547_DC3A_74E1,
    0x42EB_67DF_9DFE_5FD4,
    0x5EA4_677B_7AAC_BAA2,
    0xF655_2388_2B55_BA41,
    0x086E_5986_2A21_8347,
    0x39E6_E389_D49E_E540,
    0xFB49_E956_FFCA_0F1C,
    0x8A59_C52B_FA94_C5C1,
    0xD3CF_C50F_AE5A_DB86,
    0xC547_6243_853B_8621,
    0x9479_2C87_6110_7B4C,
    0x2A1A_2C80_12BF_4390,
    0x2688_893C_78E4_C4A8,
    0x7BDB_E5C2_3AC4_EAF4,
    0x268A_67F7_BF92_0D2B,
    0xA365_B193_3D0B_7CBD,
    0xDC51_A463_DD27_DDE1,
    0x6919_949A_9529_A828,
    0xCE68_B4ED_0920_9F44,
    0xCA98_4E63_8270_237C,
    0x7E32_B90F_8EF5_A7E7,
    0x5614_08F1_212A_9DB5,
    0x4D7E_6F51_19A5_ABF9,
    0xB5D6_DF82_61DD_9602,
    0x3616_9F3A_C4A1_A283,
    0x6DED_727A_8D39_A9B8,
    0x825C_326B_5B27_46ED,
    0x3400_7700_D255_F4FC,
    0x4D59_0180_71E0_E13F,
    0x89B2_95F3_64A8_F1AE,
];

#[cfg(test)]
mod tests {
    use super::super::registers::exception;
    use super::*;
    use crate::fpu::extended::EXPONENT_MAX;

    const INTEGER_BIT: u64 = 1 << 63;
    const MODES: [RoundingMode; 4] = [
        RoundingMode::Nearest,
        RoundingMode::Zero,
        RoundingMode::MinusInfinity,
        RoundingMode::PlusInfinity,
    ];

    fn ext(value: f64) -> Extended80 {
        Extended80::from_f64_bits(value.to_bits())
    }

    fn value(result: Extended80) -> f64 {
        f64::from_bits(result.to_f64_bits(RoundingMode::Nearest))
    }

    fn signed_zero(sign: bool) -> Extended80 {
        Extended80::from_parts(sign, 0, 0)
    }

    /// The function of this command word.
    fn call(command: u16, a: Extended80, precision: Precision, mode: RoundingMode) -> Rounded {
        Monadic::of_command(command)
            .unwrap()
            .apply(a, precision, mode)
    }

    impl Extended80 {
        fn opposite(self) -> Self {
            Self::from_parts(!self.sign, self.exponent, self.mantissa)
        }
    }

    #[test]
    fn monadic_functions_are_exact_only_where_the_value_is_rational() {
        let (full, near) = (Precision::Extended, RoundingMode::Nearest);
        let infinity = Extended80::infinity(false);
        // Command, operands with exact results, operands without
        let cases: [(u16, &[Extended80], &[Extended80]); 14] = [
            (0x02, &[Extended80::ZERO], &[ext(1.0)]),            // FSINH
            (0x06, &[Extended80::ZERO], &[ext(1.0)]),            // FLOGNP1
            (0x08, &[Extended80::ZERO], &[ext(1.0)]),            // FETOXM1
            (0x0A, &[Extended80::ZERO], &[ext(1.0), infinity]),  // FATAN
            (0x0E, &[Extended80::ZERO], &[ext(1.0)]),            // FSIN
            (0x10, &[Extended80::ZERO, infinity], &[ext(1.0)]),  // FETOX
            (0x11, &[Extended80::ZERO, ext(-3.0)], &[ext(0.5)]), // FTWOTOX
            (0x12, &[ext(0.0)], &[ext(0.5), ext(-1.0), ext(28.0)]), // FTENTOX
            (0x14, &[ext(1.0)], &[ext(2.0)]),                    // FLOGN
            (0x15, &[ext(1.0)], &[ext(2.0), ext(5.0), ext(0.1)]), // FLOG10
            (0x16, &[ext(1.0), ext(2.0)], &[ext(3.0), ext(10.0)]), // FLOG2
            (0x1C, &[ext(1.0)], &[ext(0.5)]),                    // FACOS
            (0x1D, &[Extended80::ZERO], &[ext(1.0)]),            // FCOS
            (0x1E, &[ext(3.0)], &[]),                            // FGETEXP
        ];
        for (command, exact, inexact) in cases {
            let function = Monadic::of_command(command).unwrap();
            let apply = |a| function.apply(a, Precision::Extended, RoundingMode::Nearest);
            for a in exact {
                assert!(!apply(*a).inexact, "{command:02X} {a:?}");
            }
            for a in inexact {
                assert!(apply(*a).inexact, "{command:02X} {a:?}");
            }
        }
        for n in 0..=27 {
            let power = call(0x12, Extended80::from_i32(n), full, near);
            let expected = 10u128.pow(n as u32);
            let shift = expected.leading_zeros();
            assert_eq!(power.value.mantissa, (expected << shift >> 64) as u64);
            assert_eq!(i32::from(power.value.exponent), 16383 + 127 - shift as i32);
            assert!(!power.inexact, "{n}");
        }
        assert!(Monadic::of_command(0x04).is_none());
    }

    #[test]
    fn functions_near_their_operand_keep_denormals() {
        let both = exception::UNDERFLOW | exception::INEXACT;
        let full = Precision::Extended;
        for sign in [false, true] {
            let at = |mantissa| Extended80::from_parts(sign, 0, mantissa);
            let operand = at(0x1234);
            // Whether the function is further from zero than its operand
            for (command, further) in [
                (0x02, true),  // FSINH
                (0x06, sign),  // FLOGNP1
                (0x08, !sign), // FETOXM1
                (0x09, false), // FTANH
                (0x0A, false), // FATAN
                (0x0C, true),  // FASIN
                (0x0D, true),  // FATANH
                (0x0E, false), // FSIN
                (0x0F, true),  // FTAN
            ] {
                let function = Monadic::of_command(command).unwrap();
                for (mode, away) in [
                    (MODES[0], None),
                    (MODES[1], Some(false)),
                    (MODES[2], Some(sign)),
                    (MODES[3], Some(!sign)),
                ] {
                    let expected = match away {
                        Some(true) if further => at(0x1235),
                        Some(false) if !further => at(0x1233),
                        _ => operand,
                    };
                    let result = function.apply(operand, full, mode);
                    assert_eq!(result.value, expected, "{command:02X} {sign} {mode:?}");
                    assert_eq!(result.exceptions(), both, "{command:02X}");
                }
                let zero = signed_zero(sign);
                assert_eq!(
                    function.apply(zero, full, MODES[0]),
                    exact(zero),
                    "{command:02X}"
                );
                // A normal operand that is a power of two, seen from below
                let small = Extended80::from_parts(sign, 1000, INTEGER_BIT);
                let result = function.apply(small, full, MODES[1]);
                let expected = if further {
                    small
                } else {
                    Extended80::from_parts(sign, 999, u64::MAX)
                };
                assert_eq!(result.value, expected, "{command:02X}");
                assert_eq!(result.exceptions(), exception::INEXACT);
            }
        }
    }

    #[test]
    fn exponentials_reach_both_ends_of_the_range() {
        let (full, near) = (Precision::Extended, RoundingMode::Nearest);
        let at = |exponent, mantissa| Extended80::from_parts(false, exponent, mantissa);
        let power = |a: f64| call(0x11, ext(a), full, near);
        assert_eq!(power(16383.0), exact(at(0x7FFE, INTEGER_BIT)));
        assert_eq!(power(-16383.0), exact(at(0, INTEGER_BIT)));
        assert_eq!(power(-16446.0).value, at(0, 1));
        assert_eq!(power(-16446.0).exceptions(), exception::UNDERFLOW);
        let both = exception::UNDERFLOW | exception::INEXACT;
        assert_eq!(power(-16446.5).value, at(0, 1)); // above half of it
        assert_eq!(power(-16446.5).exceptions(), both);
        assert_eq!(power(-16447.0).value, Extended80::ZERO);
        assert_eq!(power(16384.0).exceptions(), exception::OVERFLOW);
        for a in [1e6, 1e300] {
            assert!(power(a).overflow && power(-a).underflow);
            let infinity = Extended80::infinity(false);
            assert_eq!(call(0x10, ext(a), full, near).value, infinity);
            assert_eq!(call(0x10, ext(-a), full, near).value, Extended80::ZERO);
        }
        for k in -60..=60 {
            assert_eq!(power(f64::from(k)), exact(ext(2f64.powi(k))));
        }

        // Functions of e^a whose logarithm gives a back
        for a in [11000.0, 11356.5, -11000.0, -11380.0] {
            let back = value(call(0x14, call(0x10, ext(a), full, near).value, full, near).value);
            assert!((back - a).abs() < 1e-8, "{a} {back}");
        }
        for a in [70.0, 11000.0, 11357.0] {
            // sinh and cosh of 11357 are in range although e^11357 is not.
            for result in [
                call(0x02, ext(a), full, near),
                call(0x19, ext(-a), full, near),
            ] {
                let back = value(call(0x14, result.value, full, near).value) + 2f64.ln();
                assert!((back - a).abs() < 1e-8, "{a} {back}");
                assert_eq!(result.exceptions(), exception::INEXACT);
            }
        }
        assert!(call(0x10, ext(11357.0), full, near).overflow);
        assert!(call(0x10, ext(-11500.0), full, near).value.is_zero());
        assert!(call(0x02, ext(-11358.0), full, near).value == infinity(true));
        assert!(call(0x19, ext(-11358.0), full, near).overflow);
        assert!(call(0x08, ext(11357.0), full, near).overflow);
        assert!(call(0x12, ext(-4940.0), full, near).value.is_denormal());
        assert!(call(0x10, ext(100.0), Precision::Single, near).overflow);
        assert!(call(0x10, ext(-100.0), Precision::Single, near).underflow);
    }

    #[test]
    fn functions_with_a_limit_come_up_to_it() {
        let full = Precision::Extended;
        let infinity = Extended80::infinity(false);
        let below_one = Extended80::from_parts(false, BIAS - 1, u64::MAX);
        let one = ext(1.0);
        for a in [64.0, 12000.0, 1e300] {
            for (mode, positive, negative) in [
                (MODES[0], one, one),
                (MODES[1], below_one, below_one),
                (MODES[2], below_one, one),
                (MODES[3], one, below_one),
            ] {
                assert_eq!(
                    call(0x09, ext(a), full, mode).value,
                    positive,
                    "{a} {mode:?}"
                );
                assert_eq!(
                    call(0x09, ext(-a), full, mode).value,
                    negative.opposite(),
                    "{a} {mode:?}"
                );
                if a > 64.0 {
                    let result = call(0x08, ext(-a), full, mode).value;
                    assert_eq!(result, negative.opposite(), "{a} {mode:?}");
                }
            }
        }
        for (command, positive, negative) in [
            (0x02, infinity, infinity.opposite()), // FSINH
            (0x08, infinity, one.opposite()),      // FETOXM1
            (0x09, one, one.opposite()),           // FTANH
            (0x10, infinity, Extended80::ZERO),    // FETOX
            (0x11, infinity, Extended80::ZERO),    // FTWOTOX
            (0x12, infinity, Extended80::ZERO),    // FTENTOX
            (0x19, infinity, infinity),            // FCOSH
        ] {
            let function = Monadic::of_command(command).unwrap();
            for (a, limit) in [(infinity, positive), (infinity.opposite(), negative)] {
                let result = function.apply(a, full, MODES[0]);
                assert_eq!(result, exact(limit), "{command:02X}");
            }
        }
    }

    #[test]
    fn the_next_term_counts_as_soon_as_it_can_be_seen() {
        // sin(2^-30) is 2^-30 less 2^-90 / 6, which is 2 2/3 units in the last
        // place of the number below.
        let (full, near) = (Precision::Extended, RoundingMode::Nearest);
        let sine = Monadic::SINE.apply(ext(2f64.powi(-30)), full, near);
        let expected = Extended80::from_parts(false, BIAS - 31, u64::MAX - 2);
        assert_eq!(sine.value, expected);
    }

    #[test]
    fn logarithms_of_powers_are_exact() {
        let (full, near) = (Precision::Extended, RoundingMode::Nearest);
        for power in -1022..=1023 {
            let a = ext(2f64.powi(power));
            let expected = exact(Extended80::from_i32(power));
            assert_eq!(call(0x16, a, full, near), expected);
        }
        let unit = Extended80::from_parts(false, 0, 1);
        assert_eq!(call(0x16, unit, full, near), exact(ext(-16446.0)));
        for power in 0..=27 {
            let power = Extended80::from_i32(power);
            let a = call(0x12, power, full, near).value;
            assert_eq!(call(0x15, a, full, near), exact(power));
        }
    }

    #[test]
    fn operands_without_an_answer() {
        let (full, near) = (Precision::Extended, RoundingMode::Nearest);
        let (one, two) = (ext(1.0), ext(2.0));
        for (command, a) in [
            (0x06, two.opposite()), // FLOGNP1
            (0x06, infinity(true)),
            (0x0C, two), // FASIN
            (0x0C, infinity(false)),
            (0x0D, two.opposite()),    // FATANH
            (0x0E, infinity(false)),   // FSIN
            (0x0F, infinity(true)),    // FTAN
            (0x14, one.opposite()),    // FLOGN
            (0x15, infinity(true)),    // FLOG10
            (0x16, unit_below_zero()), // FLOG2
            (0x1C, two),               // FACOS
            (0x1D, infinity(true)),    // FCOS
        ] {
            let result = call(command, a, full, near);
            assert_eq!(result, exact(default_nan()), "{command:02X} {a:?}");
        }
        for (command, a, pole) in [
            (0x06, one.opposite(), infinity(true)),
            (0x0D, one, infinity(false)),
            (0x0D, one.opposite(), infinity(true)),
            (0x14, Extended80::ZERO, infinity(true)),
            (0x15, signed_zero(true), infinity(true)),
            (0x16, Extended80::ZERO, infinity(true)),
        ] {
            assert_eq!(call(command, a, full, near), exact(pole), "{command:02X}");
        }
    }

    fn unit_below_zero() -> Extended80 {
        Extended80::from_parts(true, 0, 1)
    }

    #[test]
    fn a_nan_goes_through_every_function() {
        let signaling = Extended80::from_parts(true, EXPONENT_MAX, 0x8000_0000_0000_0001);
        let quieted = Extended80::from_parts(true, EXPONENT_MAX, 0xC000_0000_0000_0001);
        for command in 0..0x40 {
            if let Some(function) = Monadic::of_command(command) {
                let result = function.apply(signaling, Precision::Single, MODES[0]);
                assert_eq!(result, exact(quieted), "{command:02X}");
            }
        }
    }
}
