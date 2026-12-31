//! Status register and condition-code register.

use core::fmt;

/// The low five bits of the status register: `X N Z V C`.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct Ccr(u8);

impl Ccr {
    /// Extend flag.
    pub const X: u8 = 0x10;
    /// Negative flag.
    pub const N: u8 = 0x08;
    /// Zero flag.
    pub const Z: u8 = 0x04;
    /// Overflow flag.
    pub const V: u8 = 0x02;
    /// Carry flag.
    pub const C: u8 = 0x01;

    /// Build a CCR from its raw bits, ignoring the upper three bits.
    pub const fn from_bits(bits: u8) -> Self {
        Self(bits & 0x1F)
    }

    /// Build a CCR from individual flags.
    pub const fn from_flags(x: bool, n: bool, z: bool, v: bool, c: bool) -> Self {
        let mut bits = 0u8;
        if x {
            bits |= Self::X;
        }
        if n {
            bits |= Self::N;
        }
        if z {
            bits |= Self::Z;
        }
        if v {
            bits |= Self::V;
        }
        if c {
            bits |= Self::C;
        }
        Self(bits)
    }

    /// Raw bits.
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Whether the extend flag is set.
    pub const fn x(self) -> bool {
        self.0 & Self::X != 0
    }
    /// Whether the negative flag is set.
    pub const fn n(self) -> bool {
        self.0 & Self::N != 0
    }
    /// Whether the zero flag is set.
    pub const fn z(self) -> bool {
        self.0 & Self::Z != 0
    }
    /// Whether the overflow flag is set.
    pub const fn v(self) -> bool {
        self.0 & Self::V != 0
    }
    /// Whether the carry flag is set.
    pub const fn c(self) -> bool {
        self.0 & Self::C != 0
    }

    /// Set or clear the extend flag.
    pub fn set_x(&mut self, value: bool) {
        self.set(Self::X, value);
    }
    /// Set or clear the negative flag.
    pub fn set_n(&mut self, value: bool) {
        self.set(Self::N, value);
    }
    /// Set or clear the zero flag.
    pub fn set_z(&mut self, value: bool) {
        self.set(Self::Z, value);
    }
    /// Set or clear the overflow flag.
    pub fn set_v(&mut self, value: bool) {
        self.set(Self::V, value);
    }
    /// Set or clear the carry flag.
    pub fn set_c(&mut self, value: bool) {
        self.set(Self::C, value);
    }

    fn set(&mut self, bit: u8, value: bool) {
        if value {
            self.0 |= bit;
        } else {
            self.0 &= !bit;
        }
    }
}

impl From<u8> for Ccr {
    fn from(bits: u8) -> Self {
        Self::from_bits(bits)
    }
}

impl From<Ccr> for u8 {
    fn from(ccr: Ccr) -> Self {
        ccr.bits()
    }
}

impl fmt::Debug for Ccr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Ccr({}{}{}{}{})",
            if self.x() { 'X' } else { '-' },
            if self.n() { 'N' } else { '-' },
            if self.z() { 'Z' } else { '-' },
            if self.v() { 'V' } else { '-' },
            if self.c() { 'C' } else { '-' },
        )
    }
}

/// The 16-bit 68000 status register.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct StatusRegister(u16);

impl StatusRegister {
    /// Carry flag.
    pub const C: u16 = 0x0001;
    /// Overflow flag.
    pub const V: u16 = 0x0002;
    /// Zero flag.
    pub const Z: u16 = 0x0004;
    /// Negative flag.
    pub const N: u16 = 0x0008;
    /// Extend flag.
    pub const X: u16 = 0x0010;
    /// Interrupt priority mask.
    pub const IPL_MASK: u16 = 0x0700;
    /// Supervisor state.
    pub const S: u16 = 0x2000;
    /// Master state (68020): the supervisor stack is the master one.
    pub const M: u16 = 0x1000;
    /// Trace on change of flow (68020).
    pub const T0: u16 = 0x4000;
    /// Trace every instruction; the 68000's only trace bit.
    pub const T1: u16 = 0x8000;

    /// A register with every bit clear (user mode, IPL 0).
    pub const fn new() -> Self {
        Self(0)
    }

    /// Build from raw bits.
    pub const fn from_bits(bits: u16) -> Self {
        Self(bits)
    }

    /// Raw bits.
    pub const fn bits(self) -> u16 {
        self.0
    }

    /// The condition-code portion.
    pub const fn ccr(self) -> Ccr {
        Ccr::from_bits((self.0 & 0x1F) as u8)
    }

    /// Replace the condition-code portion.
    pub fn set_ccr(&mut self, ccr: Ccr) {
        self.0 = (self.0 & !0x1F) | u16::from(ccr.bits());
    }

    /// Whether the CPU is in supervisor mode.
    pub const fn supervisor(self) -> bool {
        self.0 & Self::S != 0
    }

    /// Set or clear supervisor mode.
    pub fn set_supervisor(&mut self, value: bool) {
        if value {
            self.0 |= Self::S;
        } else {
            self.0 &= !Self::S;
        }
    }

    /// Whether tracing is enabled (`T1` or `T0`).
    pub const fn trace(self) -> bool {
        self.0 & (Self::T0 | Self::T1) != 0
    }

    /// Whether the active supervisor stack is the master stack.
    pub const fn master(self) -> bool {
        self.0 & Self::M != 0
    }

    /// Clear both trace bits.
    pub fn clear_trace(&mut self) {
        self.0 &= !(Self::T0 | Self::T1);
    }

    /// The current interrupt priority mask (0-7).
    pub const fn interrupt_mask(self) -> u8 {
        ((self.0 & Self::IPL_MASK) >> 8) as u8
    }

    /// Set the interrupt priority mask (0-7).
    pub fn set_interrupt_mask(&mut self, level: u8) {
        self.0 = (self.0 & !Self::IPL_MASK) | (u16::from(level & 7) << 8);
    }
}

impl Default for StatusRegister {
    fn default() -> Self {
        Self(0x2700)
    }
}

impl From<u16> for StatusRegister {
    fn from(bits: u16) -> Self {
        Self(bits)
    }
}

impl From<StatusRegister> for u16 {
    fn from(sr: StatusRegister) -> Self {
        sr.bits()
    }
}

impl fmt::Debug for StatusRegister {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "StatusRegister({:#06X} {:?} ipl={} {}{})",
            self.0,
            self.ccr(),
            self.interrupt_mask(),
            if self.supervisor() { "S" } else { "U" },
            if self.trace() { " T" } else { "" },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{Ccr, StatusRegister};

    #[test]
    fn ccr_round_trip() {
        let ccr = Ccr::from_flags(true, false, true, false, true);
        assert_eq!(ccr.bits(), Ccr::X | Ccr::Z | Ccr::C);
        assert!(ccr.x() && ccr.z() && ccr.c());
        assert!(!ccr.n() && !ccr.v());
        assert_eq!(Ccr::from_bits(0xFF).bits(), 0x1F);
    }

    #[test]
    fn sr_ccr_is_low_five_bits() {
        let mut sr = StatusRegister::from_bits(0xFFFF);
        assert_eq!(sr.ccr().bits(), 0x1F);
        sr.set_ccr(Ccr::from_bits(0));
        assert_eq!(sr.bits(), 0xFFE0);
        assert!(sr.supervisor());
        assert_eq!(sr.interrupt_mask(), 7);
    }

    #[test]
    fn sr_interrupt_mask_and_trace() {
        let mut sr = StatusRegister::new();
        sr.set_interrupt_mask(3);
        assert_eq!(sr.bits(), 0x0300);
        assert_eq!(sr.interrupt_mask(), 3);
        sr.set_interrupt_mask(9);
        assert_eq!(sr.interrupt_mask(), 1);
        assert!(!sr.trace());
        sr.0 |= StatusRegister::T0;
        assert!(sr.trace());
        sr.clear_trace();
        assert!(!sr.trace());
    }
}
