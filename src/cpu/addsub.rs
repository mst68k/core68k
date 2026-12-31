//! `ADD`/`ADDI`/`ADDQ` execution.
//!
//! `ADDA` and `ADDX` are separate opcode groups in the vector corpus and are
//! handled with their own files later.

use crate::bus::{Bus, BusErrorKind};

use super::ea::{Ea, EaTarget};
use super::flags;
use super::{Cpu, ExecError, Model, Size};

fn data_size(opmode: u16) -> Size {
    match opmode & 3 {
        0 => Size::Byte,
        1 => Size::Word,
        _ => Size::Long,
    }
}

impl<M: Model> Cpu<M> {
    /// `ADD <ea>,Dn`, `ADD Dn,<ea>`.
    #[inline(never)]
    pub(super) fn execute_add(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<(), ExecError> {
        let opmode = (opcode >> 6) & 7;
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        let register = ((opcode >> 9) & 7) as usize;

        match opmode {
            // ADD <ea>,Dn
            0..=2 => {
                let size = data_size(opmode);
                if matches!(size, Size::Byte) && matches!(ea, Ea::An(_)) {
                    return Err(ExecError::Illegal);
                }
                let source = self.ea_read(bus, ea, size)?;
                let destination = self.registers.d[register];
                let ccr = flags::add_flags(destination, source, size, false);
                let result = destination.wrapping_add(source);
                self.registers.d[register] = (destination & !size.mask()) | (result & size.mask());
                self.registers.sr.set_ccr(ccr);
                if matches!(size, Size::Long) {
                    let cycles = if matches!(ea, Ea::Dn(_) | Ea::An(_) | Ea::Imm) {
                        4
                    } else {
                        2
                    };
                    self.idle_after_prefetch(bus, cycles)?;
                }
                Ok(())
            }
            // ADD Dn,<ea>, or ADDX in its register/predecrement forms.
            4..=6 => {
                let size = data_size(opmode);
                let destination = register as u8;
                match ea {
                    Ea::Dn(source) => self.execute_x(bus, size, destination, source, false, false),
                    Ea::An(source) => self.execute_x(bus, size, destination, source, true, false),
                    _ if !ea.is_alterable() => Err(ExecError::Illegal),
                    _ => {
                        let source = self.registers.d[register];
                        self.arith_to_ea(bus, ea, size, source, false)
                    }
                }
            }
            // ADDA <ea>,An
            3 | 7 => {
                let size = if opmode == 3 { Size::Word } else { Size::Long };
                let value = self.ea_read(bus, ea, size)?;
                self.registers.a[register] =
                    self.registers.a[register].wrapping_add(size.sign_extend(value));
                let trailing = if matches!(size, Size::Long)
                    && !matches!(ea, Ea::Dn(_) | Ea::An(_) | Ea::Imm)
                {
                    2
                } else {
                    4
                };
                self.idle_after_prefetch(bus, trailing)?;
                Ok(())
            }
            _ => Err(ExecError::Illegal),
        }
    }

    /// `ADDI #imm,<ea>`.
    #[inline(never)]
    pub(super) fn execute_addi(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        let size = match (opcode >> 6) & 3 {
            0 => Size::Byte,
            1 => Size::Word,
            2 => Size::Long,
            _ => return Err(ExecError::Illegal),
        };
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        if !ea.is_data_alterable() {
            return Err(ExecError::Illegal);
        }
        let immediate = match size {
            Size::Byte => u32::from(self.fetch_word(bus)? & 0x00FF),
            Size::Word => u32::from(self.fetch_word(bus)?),
            Size::Long => self.fetch_long(bus)?,
        };
        self.arith_to_ea(bus, ea, size, immediate, false)
    }

    /// `ADDQ #data,<ea>`.
    #[inline(never)]
    pub(super) fn execute_addq(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        let value = (opcode >> 9) & 7;
        let value = if value == 0 { 8 } else { u32::from(value) };
        let size = match (opcode >> 6) & 3 {
            0 => Size::Byte,
            1 => Size::Word,
            2 => Size::Long,
            _ => return Err(ExecError::Illegal),
        };
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        if !ea.is_alterable() || (matches!(size, Size::Byte) && ea.is_address_register()) {
            return Err(ExecError::Illegal);
        }
        if let Ea::An(register) = ea {
            // ADDQ to An is always a 32-bit add and affects no flags.
            self.registers.a[register as usize] =
                self.registers.a[register as usize].wrapping_add(value);
            self.idle_after_prefetch(bus, 4)?;
            return Ok(());
        }
        self.arith_to_ea(bus, ea, size, value, false)
    }

    /// `SUB <ea>,Dn`, `SUB Dn,<ea>`.
    #[inline(never)]
    pub(super) fn execute_sub(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<(), ExecError> {
        let opmode = (opcode >> 6) & 7;
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        let register = ((opcode >> 9) & 7) as usize;

        match opmode {
            // SUB <ea>,Dn
            0..=2 => {
                let size = data_size(opmode);
                if matches!(size, Size::Byte) && matches!(ea, Ea::An(_)) {
                    return Err(ExecError::Illegal);
                }
                let source = self.ea_read(bus, ea, size)?;
                let destination = self.registers.d[register];
                let ccr = flags::sub_flags(destination, source, size, false);
                let result = destination.wrapping_sub(source);
                self.registers.d[register] = (destination & !size.mask()) | (result & size.mask());
                self.registers.sr.set_ccr(ccr);
                if matches!(size, Size::Long) {
                    let cycles = if matches!(ea, Ea::Dn(_) | Ea::An(_) | Ea::Imm) {
                        4
                    } else {
                        2
                    };
                    self.idle_after_prefetch(bus, cycles)?;
                }
                Ok(())
            }
            // SUB Dn,<ea>, or SUBX in its register/predecrement forms.
            4..=6 => {
                let size = data_size(opmode);
                let destination = register as u8;
                match ea {
                    Ea::Dn(source) => self.execute_x(bus, size, destination, source, false, true),
                    Ea::An(source) => self.execute_x(bus, size, destination, source, true, true),
                    _ if !ea.is_alterable() => Err(ExecError::Illegal),
                    _ => {
                        let source = self.registers.d[register];
                        self.arith_to_ea(bus, ea, size, source, true)
                    }
                }
            }
            // SUBA <ea>,An
            3 | 7 => {
                let size = if opmode == 3 { Size::Word } else { Size::Long };
                let value = self.ea_read(bus, ea, size)?;
                self.registers.a[register] =
                    self.registers.a[register].wrapping_sub(size.sign_extend(value));
                let trailing = if matches!(size, Size::Long)
                    && !matches!(ea, Ea::Dn(_) | Ea::An(_) | Ea::Imm)
                {
                    2
                } else {
                    4
                };
                self.idle_after_prefetch(bus, trailing)?;
                Ok(())
            }
            _ => Err(ExecError::Illegal),
        }
    }

    /// `SUBI #imm,<ea>`.
    #[inline(never)]
    pub(super) fn execute_subi(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        let size = match (opcode >> 6) & 3 {
            0 => Size::Byte,
            1 => Size::Word,
            2 => Size::Long,
            _ => return Err(ExecError::Illegal),
        };
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        if !ea.is_data_alterable() {
            return Err(ExecError::Illegal);
        }
        let immediate = match size {
            Size::Byte => u32::from(self.fetch_word(bus)? & 0x00FF),
            Size::Word => u32::from(self.fetch_word(bus)?),
            Size::Long => self.fetch_long(bus)?,
        };
        self.arith_to_ea(bus, ea, size, immediate, true)
    }

    /// `SUBQ #data,<ea>`.
    #[inline(never)]
    pub(super) fn execute_subq(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        let value = (opcode >> 9) & 7;
        let value = if value == 0 { 8 } else { u32::from(value) };
        let size = match (opcode >> 6) & 3 {
            0 => Size::Byte,
            1 => Size::Word,
            2 => Size::Long,
            _ => return Err(ExecError::Illegal),
        };
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        if !ea.is_alterable() || (matches!(size, Size::Byte) && ea.is_address_register()) {
            return Err(ExecError::Illegal);
        }
        if let Ea::An(register) = ea {
            self.registers.a[register as usize] =
                self.registers.a[register as usize].wrapping_sub(value);
            self.idle_after_prefetch(bus, 4)?;
            return Ok(());
        }
        self.arith_to_ea(bus, ea, size, value, true)
    }

    fn read_word_data(&mut self, bus: &mut impl Bus, address: u32) -> Result<u16, BusErrorKind> {
        let fc = self.data_fc();
        let value = self.read16(bus, fc, address)?;
        self.charge(4);
        Ok(value)
    }

    /// Read the `-(Ay)` source of `ADDX`/`SUBX`.
    ///
    /// The 68000 reads a long as two words, the low one first, and moves the
    /// register between them.
    fn read_x_source(
        &mut self,
        bus: &mut impl Bus,
        source: u8,
        size: Size,
    ) -> Result<u32, ExecError> {
        if matches!(size, Size::Long) && !self.is_32_bit() {
            self.idle(bus, 2);
            // Low word first at A-2, then high at A-4.
            let high_address = self.registers.a[source as usize].wrapping_sub(4);
            let low = self.read_word_data(bus, high_address.wrapping_add(2))?;
            self.registers.a[source as usize] = high_address;
            let high = self.read_word_data(bus, high_address)?;
            Ok(u32::from(high) << 16 | u32::from(low))
        } else {
            Ok(self.ea_read(bus, Ea::PreDec(source), size)?)
        }
    }

    /// Shared `ADDX`/`SUBX` implementation.
    ///
    /// `predecrement` selects the `-(Ay),-(Ax)` form; `subtract` selects
    /// `SUBX`. Both forms carry the extend bit in and use sticky `Z`.
    #[inline(never)]
    fn execute_x(
        &mut self,
        bus: &mut impl Bus,
        size: Size,
        destination: u8,
        source: u8,
        predecrement: bool,
        subtract: bool,
    ) -> Result<(), ExecError> {
        let prior = self.registers.sr.ccr();
        if predecrement {
            let source_value = self.read_x_source(bus, source, size)?;
            if matches!(size, Size::Long) && !self.is_32_bit() {
                // As for the source.
                let high_address = self.registers.a[destination as usize].wrapping_sub(4);
                let low_address = high_address.wrapping_add(2);
                let low = self.read_word_data(bus, low_address)?;
                self.registers.a[destination as usize] = high_address;
                let high = self.read_word_data(bus, high_address)?;
                let destination_value = u32::from(high) << 16 | u32::from(low);
                let (ccr, result) =
                    x_result(destination_value, source_value, size, prior, subtract);
                self.registers.sr.set_ccr(ccr);
                // Low word is written first; a prefetch runs between writes.
                self.write_word_data(bus, low_address, result as u16)?;
                self.prefetch_during_internal(bus)?;
                self.write_word_data(bus, high_address, (result >> 16) as u16)?;
            } else {
                // The destination's predecrement cycle overlaps the prefetch.
                self.now.predec_idle = 0;
                let target = self.ea_begin(bus, Ea::PreDec(destination), size)?;
                let address = match target {
                    EaTarget::Memory { address, .. } => address,
                    _ => return Err(ExecError::Illegal),
                };
                let destination_value = self.read_sized(bus, address, size)?;
                let (ccr, result) =
                    x_result(destination_value, source_value, size, prior, subtract);
                self.registers.sr.set_ccr(ccr);
                self.prefetch_during_internal(bus)?;
                let written = self.write_rmw(bus, address, size, result);
                self.ea_end(target);
                written?;
            }
        } else {
            let destination_value = self.registers.d[destination as usize];
            let source_value = self.registers.d[source as usize];
            let (ccr, result) = x_result(destination_value, source_value, size, prior, subtract);
            self.registers.d[destination as usize] =
                (destination_value & !size.mask()) | (result & size.mask());
            self.registers.sr.set_ccr(ccr);
            if matches!(size, Size::Long) {
                self.idle_after_prefetch(bus, 4)?;
            }
        }
        Ok(())
    }

    fn arith_to_ea(
        &mut self,
        bus: &mut impl Bus,
        ea: Ea,
        size: Size,
        value: u32,
        subtract: bool,
    ) -> Result<(), ExecError> {
        let target = self.ea_begin(bus, ea, size)?;
        let calculate = |destination: u32| {
            if subtract {
                (
                    flags::sub_flags(destination, value, size, false),
                    destination.wrapping_sub(value),
                )
            } else {
                (
                    flags::add_flags(destination, value, size, false),
                    destination.wrapping_add(value),
                )
            }
        };
        match target {
            EaTarget::DataRegister(register) => {
                let destination = self.registers.d[register as usize];
                let (ccr, result) = calculate(destination);
                self.registers.d[register as usize] =
                    (destination & !size.mask()) | (result & size.mask());
                self.registers.sr.set_ccr(ccr);
                if matches!(size, Size::Long) {
                    let trailing =
                        if matches!(size, Size::Long) && !matches!(ea, Ea::Dn(_) | Ea::An(_)) {
                            2
                        } else {
                            4
                        };
                    self.idle_after_prefetch(bus, trailing)?;
                }
            }
            EaTarget::AddressRegister(register) => {
                let pointer = &mut self.registers.a[register as usize];
                *pointer = if subtract {
                    pointer.wrapping_sub(value)
                } else {
                    pointer.wrapping_add(value)
                };
            }
            EaTarget::Memory { address, .. } => {
                let destination = match self.read_sized(bus, address, size) {
                    Ok(value) => value,
                    Err(error) => {
                        self.ea_abandon(target, size, error);
                        return Err(error.into());
                    }
                };
                let (ccr, result) = calculate(destination);
                // Flags are updated before the write can fault.
                self.registers.sr.set_ccr(ccr);
                self.prefetch_during_internal(bus)?;
                let written = self.write_rmw(bus, address, size, result);
                // A read-modify-write commits (An)+ even when the write faults.
                self.ea_end(target);
                written?;
            }
        }
        Ok(())
    }
}

fn x_result(
    destination: u32,
    source: u32,
    size: Size,
    prior: super::sr::Ccr,
    subtract: bool,
) -> (super::sr::Ccr, u32) {
    if subtract {
        (
            flags::subx_flags(destination, source, size, prior),
            destination
                .wrapping_sub(source)
                .wrapping_sub(prior.x() as u32),
        )
    } else {
        (
            flags::addx_flags(destination, source, size, prior),
            destination
                .wrapping_add(source)
                .wrapping_add(prior.x() as u32),
        )
    }
}
