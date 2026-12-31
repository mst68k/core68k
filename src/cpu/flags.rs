//! Pure flag-calculation helpers.
//!
//! Every rule that sets `X N Z V C` lives here as a function over plain
//! integers, so it can be tested without a CPU or a bus. Instruction
//! implementations should call these rather than open-coding flag logic.

use super::sr::Ccr;
use super::Size;

/// Flags for `dst + src + X` (plain `ADD`/`ADDA` pass `x = false`).
///
/// Returns a complete CCR, so `X` and `C` are both the unsigned carry.
#[inline]
pub fn add_flags(dst: u32, src: u32, size: Size, x: bool) -> Ccr {
    let mask = size.mask();
    let a = dst & mask;
    let b = src & mask;
    let carry_in = u64::from(x);
    let sum = u64::from(a) + u64::from(b) + carry_in;
    let result = (sum as u32) & mask;
    let carry = sum > u64::from(mask);
    let overflow = (!(a ^ b) & (a ^ result) & size.sign_bit()) != 0;
    Ccr::from_flags(
        carry,
        result & size.sign_bit() != 0,
        result == 0,
        overflow,
        carry,
    )
}

/// Flags for `ADDX`: like [`add_flags`] but `Z` is sticky.
///
/// `Z` is cleared when the result is non-zero and left unchanged otherwise;
/// it is never set by a multi-precision add.
#[inline]
pub fn addx_flags(dst: u32, src: u32, size: Size, prior: Ccr) -> Ccr {
    let mut ccr = add_flags(dst, src, size, prior.x());
    ccr.set_z(prior.z() && ccr.z());
    ccr
}

/// Flags for `dst - src - X` (plain `SUB`/`SUBA` pass `x = false`).
///
/// Returns a complete CCR, so `X` and `C` are both the unsigned borrow.
#[inline]
pub fn sub_flags(dst: u32, src: u32, size: Size, x: bool) -> Ccr {
    let mask = size.mask();
    let a = dst & mask;
    let b = src & mask;
    let borrow_in = u64::from(x);
    let difference = i64::from(a) - i64::from(b) - borrow_in as i64;
    let result = (difference as u32) & mask;
    let borrow = u64::from(a) < u64::from(b) + borrow_in;
    let overflow = ((a ^ b) & (a ^ result) & size.sign_bit()) != 0;
    Ccr::from_flags(
        borrow,
        result & size.sign_bit() != 0,
        result == 0,
        overflow,
        borrow,
    )
}

/// Flags for `SUBX`: like [`sub_flags`] but `Z` is sticky.
#[inline]
pub fn subx_flags(dst: u32, src: u32, size: Size, prior: Ccr) -> Ccr {
    let mut ccr = sub_flags(dst, src, size, prior.x());
    ccr.set_z(prior.z() && ccr.z());
    ccr
}

/// Flags for `NEGX`, i.e. `0 - dst - X`, with sticky `Z`.
#[inline]
pub fn negx_flags(dst: u32, size: Size, prior: Ccr) -> Ccr {
    let mut ccr = sub_flags(0, dst, size, prior.x());
    ccr.set_z(prior.z() && ccr.z());
    ccr
}

/// Flags for `CMP`: the subtraction flags except that `X` is preserved.
#[inline]
pub fn cmp_flags(dst: u32, src: u32, size: Size, prior: Ccr) -> Ccr {
    let mut ccr = sub_flags(dst, src, size, false);
    ccr.set_x(prior.x());
    ccr
}

/// Flags for logic operations (`AND`, `OR`, `EOR`, `MOVE`, `NOT`, ...):
/// `N`/`Z` from the result, `V`/`C` cleared and `X` unchanged.
#[inline]
pub fn logic_flags(result: u32, size: Size, prior: Ccr) -> Ccr {
    Ccr::from_flags(
        prior.x(),
        result & size.sign_bit() != 0,
        (result & size.mask()) == 0,
        false,
        false,
    )
}

/// Flags for `TST`: `N`/`Z` from the result, `V`/`C` cleared, `X` unchanged.
#[inline]
pub fn tst_flags(result: u32, size: Size, prior: Ccr) -> Ccr {
    logic_flags(result, size, prior)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu::sr::Ccr;

    fn flags(ccr: Ccr) -> (bool, bool, bool, bool, bool) {
        (ccr.x(), ccr.n(), ccr.z(), ccr.v(), ccr.c())
    }

    #[test]
    fn add_carry_and_overflow() {
        // 0x7F + 0x01: signed overflow, no unsigned carry (byte).
        assert_eq!(
            flags(add_flags(0x7F, 0x01, Size::Byte, false)),
            (false, true, false, true, false)
        );
        // 0xFF + 0x01: unsigned carry, no signed overflow (byte).
        assert_eq!(
            flags(add_flags(0xFF, 0x01, Size::Byte, false)),
            (true, false, true, false, true)
        );
        // Long wraparound.
        assert_eq!(
            flags(add_flags(0xFFFF_FFFF, 0x1, Size::Long, false)),
            (true, false, true, false, true)
        );
        // With carry-in.
        assert_eq!(
            flags(add_flags(0x0, 0x0, Size::Word, true)),
            (false, false, false, false, false)
        );
    }

    #[test]
    fn sub_borrow_and_overflow() {
        // 0x80 - 0x01 = 0x7F: signed overflow, no borrow.
        assert_eq!(
            flags(sub_flags(0x80, 0x01, Size::Byte, false)),
            (false, false, false, true, false)
        );
        // 0x00 - 0x01: borrow, result -1.
        assert_eq!(
            flags(sub_flags(0x00, 0x01, Size::Byte, false)),
            (true, true, false, false, true)
        );
        // Equal operands.
        assert_eq!(
            flags(sub_flags(0x1234, 0x1234, Size::Word, false)),
            (false, false, true, false, false)
        );
    }

    #[test]
    fn addx_subx_sticky_zero() {
        // Prior Z set, result zero: Z stays set.
        let prior = Ccr::from_flags(false, false, true, false, false);
        assert!(addx_flags(1, 0xFFFF_FFFF, Size::Long, prior).z());
        // Prior Z set, result non-zero: Z cleared.
        assert!(!addx_flags(1, 0, Size::Long, prior).z());
        // Prior Z clear, result zero: Z stays clear.
        let prior = Ccr::from_flags(false, false, false, false, false);
        assert!(!subx_flags(1, 1, Size::Long, prior).z());
    }

    #[test]
    fn negx_of_zero_with_extend() {
        let prior = Ccr::from_flags(true, false, true, false, false);
        let ccr = negx_flags(0, Size::Byte, prior);
        assert_eq!(flags(ccr), (true, true, false, false, true));
    }

    #[test]
    fn logic_preserves_extend() {
        let prior = Ccr::from_flags(true, false, false, true, true);
        let ccr = logic_flags(0x8000_0000, Size::Long, prior);
        assert_eq!(flags(ccr), (true, true, false, false, false));
        let ccr = logic_flags(0, Size::Word, prior);
        assert_eq!(flags(ccr), (true, false, true, false, false));
    }
}
