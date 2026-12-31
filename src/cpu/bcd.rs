//! `ABCD`, `SBCD` and `NBCD`.
//!
//! The N and V flags are documented as undefined for BCD operations; the
//! formulas below reproduce the 68000's actual behavior.

use crate::bus::Bus;

use super::ea::{Ea, EaTarget};
use super::{Cpu, ExecError, Model, Size};

/// One byte of packed-BCD addition: `(dst + src + X)`, with the decimal carry.
fn bcd_add(dst: u8, src: u8, extend: bool) -> (u8, bool, bool, bool) {
    let x = u32::from(extend);
    let mut result = u32::from(dst) + u32::from(src) + x;
    let low = (u32::from(dst) & 0xF) + (u32::from(src) & 0xF) + x;
    if low > 9 {
        result += 6;
    }
    let carry = (result >> 4) > 9;
    if carry {
        result += 0x60;
    }
    let binary = (u32::from(dst) + u32::from(src) + x) & 0xFF;
    let result = (result & 0xFF) as u8;
    let overflow = ((!binary) & u32::from(result)) & 0x80 != 0;
    (result, result & 0x80 != 0, overflow, carry)
}

/// One byte of packed-BCD subtraction: `(dst - src - X)`, with the decimal borrow.
fn bcd_sub(dst: u8, src: u8, extend: bool) -> (u8, bool, bool, bool) {
    let x = i32::from(extend);
    let mut result = i32::from(dst) - i32::from(src) - x;
    let low = i32::from(dst & 0x0F) - i32::from(src & 0x0F) - x;
    let low_borrow = low < 0;
    if low_borrow {
        result -= 6;
    }
    // The high-nibble borrow, not the sign of the full result, decides the
    // final correction.
    let high = i32::from(dst >> 4) - i32::from(src >> 4) - i32::from(low_borrow);
    // The carry flag follows the full result's sign; the decimal correction
    // follows the high nibble.
    let borrow = result < 0;
    if high < 0 {
        result -= 0x60;
    }
    let binary = ((i32::from(dst) - i32::from(src) - x) & 0xFF) as u32;
    let result = (result & 0xFF) as u8;
    let overflow = (binary & !u32::from(result)) & 0x80 != 0;
    (result, result & 0x80 != 0, overflow, borrow)
}

/// `NBCD <ea>`: `0 - dst - X` in packed BCD.
fn bcd_negate(dst: u8, extend: bool) -> (u8, bool, bool, bool) {
    bcd_sub(0, dst, extend)
}

impl<M: Model> Cpu<M> {
    /// `ABCD Dy,Dx` and `ABCD -(Ay),-(Ax)`.
    #[inline(never)]
    pub(super) fn execute_abcd(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        self.execute_bcd(bus, opcode, true)
    }

    /// `SBCD Dy,Dx` and `SBCD -(Ay),-(Ax)`.
    #[inline(never)]
    pub(super) fn execute_sbcd(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        self.execute_bcd(bus, opcode, false)
    }

    #[inline(never)]
    fn execute_bcd(&mut self, bus: &mut impl Bus, opcode: u16, add: bool) -> Result<(), ExecError> {
        let destination = ((opcode >> 9) & 7) as u8;
        let source = (opcode & 7) as u8;

        let (dst, src, target) = if opcode & 0x0008 == 0 {
            (
                self.registers.d[destination as usize] as u8,
                self.registers.d[source as usize] as u8,
                None,
            )
        } else {
            let src = self.ea_read(bus, Ea::PreDec(source), Size::Byte)? as u8;
            // The destination's internal cycle overlaps the prefetch.
            self.now.predec_idle = 0;
            let target = self.ea_begin(bus, Ea::PreDec(destination), Size::Byte)?;
            let dst = self.read_sized(bus, address_of(target)?, Size::Byte)? as u8;
            (dst, src, Some(target))
        };

        let extend = self.registers.sr.ccr().x();
        let (result, n, v, carry) = if add {
            bcd_add(dst, src, extend)
        } else {
            bcd_sub(dst, src, extend)
        };

        if let Some(target) = target {
            let address = address_of(target)?;
            self.apply_bcd_flags(n, u32::from(result), v, carry);
            self.prefetch_during_internal(bus)?;
            let written = self.write_sized(bus, address, Size::Byte, u32::from(result));
            self.ea_end(target);
            written?;
        } else {
            let register = &mut self.registers.d[destination as usize];
            *register = (*register & 0xFFFF_FF00) | u32::from(result);
            self.apply_bcd_flags(n, u32::from(result), v, carry);
            self.idle_after_prefetch(bus, 2)?;
        }
        Ok(())
    }

    /// `NBCD <ea>`.
    #[inline(never)]
    pub(super) fn execute_nbcd(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        if !ea.is_data_alterable() {
            return Err(ExecError::Illegal);
        }
        let target = self.ea_begin(bus, ea, Size::Byte)?;
        let extend = self.registers.sr.ccr().x();
        match target {
            EaTarget::DataRegister(register) => {
                let dst = self.registers.d[register as usize] as u8;
                let (result, n, v, carry) = bcd_negate(dst, extend);
                self.apply_bcd_flags(n, u32::from(result), v, carry);
                self.registers.d[register as usize] =
                    (self.registers.d[register as usize] & 0xFFFF_FF00) | u32::from(result);
                self.idle_after_prefetch(bus, 2)?;
            }
            EaTarget::Memory { address, .. } => {
                let dst = self.read_sized(bus, address, Size::Byte)? as u8;
                let (result, n, v, carry) = bcd_negate(dst, extend);
                self.apply_bcd_flags(n, u32::from(result), v, carry);
                self.prefetch_during_internal(bus)?;
                let written = self.write_sized(bus, address, Size::Byte, u32::from(result));
                self.ea_end(target);
                written?;
            }
            EaTarget::AddressRegister(_) => return Err(ExecError::Illegal),
        }
        Ok(())
    }

    fn apply_bcd_flags(&mut self, n: bool, result: u32, v: bool, carry: bool) {
        let mut ccr = self.registers.sr.ccr();
        ccr.set_n(n);
        ccr.set_z(ccr.z() && result == 0);
        ccr.set_v(v);
        ccr.set_c(carry);
        ccr.set_x(carry);
        self.registers.sr.set_ccr(ccr);
    }
}

fn address_of(target: EaTarget) -> Result<u32, ExecError> {
    match target {
        EaTarget::Memory { address, .. } => Ok(address),
        _ => Err(ExecError::Illegal),
    }
}
