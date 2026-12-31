//! The user-visible register file.
//!
//! `a[7]` always holds the *active* stack pointer. While the CPU is in
//! supervisor mode that is the supervisor stack pointer and [`Registers::usp`]
//! holds the user stack pointer; in user mode it is the reverse, with
//! [`Registers::isp`] holding the supervisor stack pointer. Keeping exactly
//! one active A7 makes `-(SP)`/`(SP)+`/`PEA` uniform and is why every mode
//! change goes through [`Registers::set_supervisor`].

use super::sr::StatusRegister;

/// The 68000 register file.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Registers {
    /// Data registers `D0`-`D7`.
    pub d: [u32; 8],
    /// Address registers `A0`-`A7`; `A7` is the active stack pointer.
    pub a: [u32; 8],
    /// User stack pointer (inactive while in supervisor mode).
    pub usp: u32,
    /// Interrupt stack pointer, the 68000's supervisor stack pointer (inactive
    /// in user mode, and on the 68020 in master state).
    pub isp: u32,
    /// Master stack pointer (68020; inactive unless `S` and `M` are both set).
    pub msp: u32,
    /// Program counter.
    pub pc: u32,
    /// Status register. Writing `S` or `M` here directly leaves `A7` as it is;
    /// use [`Registers::set_sr`] to change stack pointers with them.
    pub sr: StatusRegister,
}

impl Registers {
    /// A register file in supervisor mode with all registers zeroed.
    pub const fn new() -> Self {
        Self {
            d: [0; 8],
            a: [0; 8],
            usp: 0,
            isp: 0,
            msp: 0,
            pc: 0,
            sr: StatusRegister::from_bits(0x2700),
        }
    }

    /// The inactive stack pointer (USP in supervisor mode, SSP in user mode).
    pub const fn inactive_stack_pointer(&self) -> u32 {
        if self.sr.supervisor() {
            self.usp
        } else {
            self.isp
        }
    }

    /// Where the active stack pointer is kept while another one is active.
    fn active_bank(&mut self) -> &mut u32 {
        if !self.sr.supervisor() {
            &mut self.usp
        } else if self.sr.master() {
            &mut self.msp
        } else {
            &mut self.isp
        }
    }

    /// Replace the status register, changing A7 to the stack pointer that the
    /// new `S` and `M` bits select.
    pub fn set_sr(&mut self, sr: StatusRegister) {
        const SELECT: u16 = StatusRegister::S | StatusRegister::M;
        if (self.sr.bits() ^ sr.bits()) & SELECT == 0 {
            self.sr = sr;
            return;
        }
        *self.active_bank() = self.a[7];
        self.sr = sr;
        self.a[7] = *self.active_bank();
    }

    /// Set the `S` bit, changing stack pointers if that changes it.
    pub fn set_supervisor(&mut self, supervisor: bool) {
        let mut sr = self.sr;
        sr.set_supervisor(supervisor);
        self.set_sr(sr);
    }

    /// Enter supervisor mode, swapping stack pointers if necessary.
    pub fn enter_supervisor(&mut self) {
        self.set_supervisor(true);
    }

    /// Leave supervisor mode, swapping stack pointers if necessary.
    pub fn leave_supervisor(&mut self) {
        self.set_supervisor(false);
    }
}

impl Default for Registers {
    fn default() -> Self {
        Self::new()
    }
}

/// The registers of the 68010 and later that only `MOVEC` reaches, apart from
/// the stack pointers.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct ControlRegisters {
    /// Source function code, for `MOVES` from memory.
    pub sfc: u8,
    /// Destination function code, for `MOVES` to memory.
    pub dfc: u8,
    /// Vector base: where the exception vectors are.
    pub vbr: u32,
    /// Cache control (68020).
    pub cacr: u32,
    /// Cache address (68020).
    pub caar: u32,
}

impl ControlRegisters {
    /// Every register zero, as a reset leaves them.
    pub const fn new() -> Self {
        Self {
            sfc: 0,
            dfc: 0,
            vbr: 0,
            cacr: 0,
            caar: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Registers;

    #[test]
    fn stack_pointer_swaps_only_on_mode_change() {
        let mut regs = Registers::new();
        regs.a[7] = 0x0800; // active SSP
        regs.usp = 0x0400;

        regs.enter_supervisor(); // already supervisor: no change
        assert_eq!(regs.a[7], 0x0800);
        assert_eq!(regs.usp, 0x0400);

        regs.leave_supervisor();
        assert_eq!(regs.a[7], 0x0400);
        assert_eq!(regs.isp, 0x0800);

        regs.enter_supervisor();
        assert_eq!(regs.a[7], 0x0800);
        assert_eq!(regs.usp, 0x0400);
    }
}
