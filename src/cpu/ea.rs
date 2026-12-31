//! Effective-address decoding and operand access.

use crate::bus::{Bus, BusErrorKind, FunctionCode};

use super::{Cpu, ExecError, Model, Size};

/// A decoded effective address.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Ea {
    /// `Dn`
    Dn(u8),
    /// `An`
    An(u8),
    /// `(An)`
    Indirect(u8),
    /// `(An)+`
    PostInc(u8),
    /// `-(An)`
    PreDec(u8),
    /// `(d16,An)`
    Disp16(u8),
    /// `(d8,An,Xn)`
    Index(u8),
    /// `(xxx).W`
    AbsW,
    /// `(xxx).L`
    AbsL,
    /// `(d16,PC)`
    PcDisp16,
    /// `(d8,PC,Xn)`
    PcIndex,
    /// `#imm`
    Imm,
}

impl Ea {
    /// Decode the 3-bit mode and 3-bit register fields.
    ///
    /// Returns `None` for encodings that are not valid on the 68000.
    #[inline]
    pub const fn decode(mode: u8, register: u8) -> Option<Self> {
        match mode {
            0 => Some(Self::Dn(register)),
            1 => Some(Self::An(register)),
            2 => Some(Self::Indirect(register)),
            3 => Some(Self::PostInc(register)),
            4 => Some(Self::PreDec(register)),
            5 => Some(Self::Disp16(register)),
            6 => Some(Self::Index(register)),
            7 => match register {
                0 => Some(Self::AbsW),
                1 => Some(Self::AbsL),
                2 => Some(Self::PcDisp16),
                3 => Some(Self::PcIndex),
                4 => Some(Self::Imm),
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether this is an address-register direct operand.
    pub const fn is_address_register(self) -> bool {
        matches!(self, Self::An(_))
    }

    /// Whether this is in the data category: anything but `An` (M68000PRM
    /// table 2-4).
    pub const fn is_data(self) -> bool {
        !self.is_address_register()
    }

    /// Whether this is in the alterable category: not immediate and not
    /// relative to the PC.
    pub const fn is_alterable(self) -> bool {
        !matches!(self, Self::PcDisp16 | Self::PcIndex | Self::Imm)
    }

    /// Whether this is both data and alterable, as most destinations must be.
    pub const fn is_data_alterable(self) -> bool {
        self.is_data() && self.is_alterable()
    }

    /// Whether this is an immediate operand.
    pub const fn is_immediate(self) -> bool {
        matches!(self, Self::Imm)
    }
}

/// How far `(An)+`/`-(An)` moves for an operand of this size.
///
/// A7 is special: byte operands still move the stack pointer by two so it
/// stays word-aligned.
pub(super) const fn increment(register: u8, size: Size) -> u32 {
    if register == 7 && matches!(size, Size::Byte) {
        2
    } else {
        size.bytes()
    }
}

impl Size {
    /// Size in bytes.
    pub const fn bytes(self) -> u32 {
        match self {
            Self::Byte => 1,
            Self::Word => 2,
            Self::Long => 4,
        }
    }
}

impl<M: Model> Cpu<M> {
    /// Read an effective address using the current supervisor/user context.
    pub(super) fn ea_read(
        &mut self,
        bus: &mut impl Bus,
        ea: Ea,
        size: Size,
    ) -> Result<u32, BusErrorKind> {
        match size {
            Size::Byte => self.ea_read_sized(bus, ea, Size::Byte),
            Size::Word => self.ea_read_sized(bus, ea, Size::Word),
            Size::Long => self.ea_read_sized(bus, ea, Size::Long),
        }
    }

    /// [`Cpu::ea_read`] for a caller that knows the size: inlined, so that the
    /// code is for that size alone.
    #[inline(always)]
    pub(super) fn ea_read_sized(
        &mut self,
        bus: &mut impl Bus,
        ea: Ea,
        size: Size,
    ) -> Result<u32, BusErrorKind> {
        match ea {
            Ea::Dn(register) => Ok(self.registers.d[register as usize] & size.mask()),
            Ea::An(register) => Ok(self.registers.a[register as usize] & size.mask()),
            Ea::Indirect(register) => {
                let address = self.registers.a[register as usize];
                self.read_sized(bus, address, size)
            }
            Ea::PostInc(register) => {
                let address = self.registers.a[register as usize];
                // The 68000 commits the increment before the access, so it
                // stays visible even if the access ends in a bus error.
                self.registers.a[register as usize] =
                    address.wrapping_add(increment(register, size));
                let result = self.read_sized(bus, address, size);
                if let Err(error) = result {
                    self.undo_increment(register, address, size, error);
                }
                result
            }
            Ea::PreDec(register) => {
                self.flush_extension_prefetch(bus)?;
                self.idle(bus, 2);
                let address =
                    self.registers.a[register as usize].wrapping_sub(increment(register, size));
                self.registers.a[register as usize] = address;
                let result = self.read_sized(bus, address, size);
                if matches!((size, result), (Size::Long, Err(BusErrorKind::Address)))
                    && !self.is_68000()
                {
                    // A 68010 has not changed the register yet.
                    self.registers.a[register as usize] = address.wrapping_add(4);
                }
                result
            }
            Ea::Disp16(register) => {
                let address = self.disp16_address(bus, register)?;
                self.read_sized(bus, address, size)
            }
            Ea::Index(register) => {
                let base = self.registers.a[register as usize];
                let address = self.index_address(bus, base, FunctionCode::USER_DATA)?;
                self.read_sized(bus, address, size)
            }
            Ea::AbsW => {
                let address = self.fetch_word(bus)? as i16 as i32 as u32;
                self.read_sized(bus, address, size)
            }
            Ea::AbsL => {
                let address = self.fetch_long(bus)?;
                self.read_sized(bus, address, size)
            }
            Ea::PcDisp16 => {
                let address = self.pc_disp16_address(bus)?;
                self.read_sized(bus, address, size)
            }
            Ea::PcIndex => {
                let base = self.registers.pc;
                let address = self.index_address(bus, base, FunctionCode::USER_PROGRAM)?;
                self.read_sized(bus, address, size)
            }
            Ea::Imm => match size {
                Size::Byte => Ok(u32::from(self.fetch_word(bus)? & 0x00FF)),
                Size::Word => Ok(u32::from(self.fetch_word(bus)?)),
                Size::Long => self.fetch_long(bus),
            },
        }
    }

    /// Write an effective address using the current supervisor/user context.
    pub(super) fn ea_write(
        &mut self,
        bus: &mut impl Bus,
        ea: Ea,
        size: Size,
        value: u32,
    ) -> Result<(), BusErrorKind> {
        match size {
            Size::Byte => self.ea_write_sized(bus, ea, Size::Byte, value),
            Size::Word => self.ea_write_sized(bus, ea, Size::Word, value),
            Size::Long => self.ea_write_sized(bus, ea, Size::Long, value),
        }
    }

    /// [`Cpu::ea_write`] for a caller that knows the size.
    #[inline(always)]
    pub(super) fn ea_write_sized(
        &mut self,
        bus: &mut impl Bus,
        ea: Ea,
        size: Size,
        value: u32,
    ) -> Result<(), BusErrorKind> {
        match ea {
            Ea::Dn(register) => {
                let mask = size.mask();
                let reg = &mut self.registers.d[register as usize];
                *reg = (*reg & !mask) | (value & mask);
                Ok(())
            }
            Ea::An(register) => {
                // Word writes to An are sign-extended; byte is illegal.
                self.registers.a[register as usize] = if matches!(size, Size::Word) {
                    size.sign_extend(value)
                } else {
                    value
                };
                Ok(())
            }
            Ea::Indirect(register) => {
                let address = self.registers.a[register as usize];
                self.write_sized(bus, address, size, value)
            }
            Ea::PostInc(register) => {
                let address = self.registers.a[register as usize];
                self.write_sized(bus, address, size, value)?;
                self.registers.a[register as usize] =
                    address.wrapping_add(increment(register, size));
                Ok(())
            }
            Ea::PreDec(register) => {
                self.prefetch_during_internal(bus)?;
                if matches!(size, Size::Long) && !self.is_32_bit() {
                    // The low word goes first, and the register moves once it
                    // is written.
                    let high_address = self.registers.a[register as usize].wrapping_sub(4);
                    self.write_word_data(bus, high_address.wrapping_add(2), value as u16)?;
                    self.registers.a[register as usize] = high_address;
                    self.write_word_data(bus, high_address, (value >> 16) as u16)
                } else {
                    let address =
                        self.registers.a[register as usize].wrapping_sub(increment(register, size));
                    self.registers.a[register as usize] = address;
                    self.write_sized(bus, address, size, value)
                }
            }
            Ea::Disp16(register) => {
                let address = self.disp16_address(bus, register)?;
                self.write_sized(bus, address, size, value)
            }
            Ea::Index(register) => {
                let base = self.registers.a[register as usize];
                let address = self.index_address(bus, base, FunctionCode::USER_DATA)?;
                self.write_sized(bus, address, size, value)
            }
            Ea::AbsW => {
                let address = self.fetch_word(bus)? as i16 as i32 as u32;
                self.write_sized(bus, address, size, value)
            }
            Ea::AbsL => {
                let address = self.fetch_long(bus)?;
                // After a memory source read the pending refill is deferred
                // until after the write; otherwise it runs first.
                if self.now.source_was_memory {
                    self.extension_pending = false;
                }
                self.write_sized(bus, address, size, value)
            }
            Ea::PcDisp16 => {
                let address = self.pc_disp16_address(bus)?;
                self.write_sized(bus, address, size, value)
            }
            Ea::PcIndex => {
                let base = self.registers.pc;
                let address = self.index_address(bus, base, FunctionCode::USER_PROGRAM)?;
                self.write_sized(bus, address, size, value)
            }
            // Immediate is not a writable destination; the decoder rejects it.
            Ea::Imm => Ok(()),
        }
    }

    #[inline(always)]
    fn disp16_address(&mut self, bus: &mut impl Bus, register: u8) -> Result<u32, BusErrorKind> {
        let base = self.registers.a[register as usize];
        let displacement = self.fetch_word(bus)? as i16 as i32 as u32;
        Ok(base.wrapping_add(displacement))
    }

    #[inline(always)]
    fn pc_disp16_address(&mut self, bus: &mut impl Bus) -> Result<u32, BusErrorKind> {
        let base = self.registers.pc;
        let displacement = self.fetch_word(bus)? as i16 as i32 as u32;
        self.set_operand_space(FunctionCode::USER_PROGRAM);
        Ok(base.wrapping_add(displacement))
    }

    /// Resolve a 68020 full-format extension word.
    ///
    /// Handles base/index suppression, word/long index, scale, word/long base
    /// displacement and the memory-indirect forms with outer displacement.
    ///
    /// The encodings the programmer's reference manual reserves (Tables 2-1
    /// and 2-2) raise an illegal instruction. It does not say what the part
    /// does with them; stopping shows up, where a made-up address would not.
    fn full_extension_address(
        &mut self,
        bus: &mut impl Bus,
        extension: u16,
        base: u32,
    ) -> Result<u32, BusErrorKind> {
        let index_suppressed = extension & 0x0040 != 0;
        let base_suppressed = extension & 0x0080 != 0;
        let reserved_selection = if index_suppressed {
            extension & 7 > 3
        } else {
            extension & 7 == 4
        };
        if extension & 0x0030 == 0 || extension & 0x0008 != 0 || reserved_selection {
            self.now.reserved_extension = true;
            return Err(BusErrorKind::Bus);
        }
        let mut address = if base_suppressed { 0 } else { base };

        let index = if index_suppressed {
            None
        } else {
            Some(self.full_index_value(extension))
        };

        // Base displacement: 01 = null, 10 = word, 11 = long.
        address = address.wrapping_add(match (extension >> 4) & 3 {
            0 | 1 => 0,
            2 => self.fetch_word(bus)? as i16 as i32 as u32,
            _ => self.fetch_long(bus)?,
        });

        let selection = extension & 7;
        let (preindexed, outer_size) = if index_suppressed {
            match selection {
                1..=3 => (false, selection - 1),
                _ => return Ok(address),
            }
        } else {
            match selection {
                1..=3 => (true, selection - 1),
                5..=7 => (false, selection - 5),
                _ => {
                    return Ok(address.wrapping_add(index.unwrap_or(0)));
                }
            }
        };

        // Outer displacement is fetched from the instruction stream even
        // though it is applied after the indirect read.
        let outer = match outer_size {
            0 => 0,
            1 => self.fetch_word(bus)? as i16 as i32 as u32,
            _ => self.fetch_long(bus)?,
        };

        let pointer_address = if preindexed {
            address.wrapping_add(index.unwrap_or(0))
        } else {
            address
        };
        let fc = self.operand_fc();
        let pointer = self.read32(bus, fc, pointer_address)?;
        self.charge(8);

        let mut result = pointer.wrapping_add(outer);
        if !preindexed {
            result = result.wrapping_add(index.unwrap_or(0));
        }
        Ok(result)
    }

    fn full_index_value(&self, extension: u16) -> u32 {
        let register = ((extension >> 12) & 7) as usize;
        let mut index = if extension & 0x8000 != 0 {
            self.registers.a[register]
        } else {
            self.registers.d[register]
        };
        if extension & 0x0800 == 0 {
            index = (index as i16 as i32) as u32;
        }
        let scale = 1u32 << ((extension >> 9) & 3);
        index.wrapping_mul(scale)
    }

    #[inline]
    fn index_address(
        &mut self,
        bus: &mut impl Bus,
        base: u32,
        space: FunctionCode,
    ) -> Result<u32, BusErrorKind> {
        let extension = self.fetch_word(bus)?;
        self.note_index(extension);
        self.set_operand_space(space);
        if self.is_32_bit() && extension & 0x0100 != 0 {
            return self.full_extension_address(bus, extension, base);
        }
        let idle = u32::from(self.now.index_idle);
        self.now.index_idle = 2;
        self.idle(bus, idle);
        let register = ((extension >> 12) & 7) as usize;
        let mut index = if extension & 0x8000 != 0 {
            self.registers.a[register]
        } else {
            self.registers.d[register]
        };
        if extension & 0x0800 == 0 {
            index = (index as i16 as i32) as u32; // word-sized index
        }
        if self.is_32_bit() {
            // The 68000 and 68010 ignore the scale field.
            index <<= (extension >> 9) & 3;
        }
        let displacement = (extension & 0x00FF) as i8 as i32 as u32;
        Ok(base.wrapping_add(index).wrapping_add(displacement))
    }

    pub(super) fn write_word_data(
        &mut self,
        bus: &mut impl Bus,
        address: u32,
        value: u16,
    ) -> Result<(), BusErrorKind> {
        self.flush_extension_prefetch(bus)?;
        let fc = self.data_fc();
        self.write16(bus, fc, address, value)?;
        self.charge(4);
        Ok(())
    }

    #[inline(always)]
    pub(super) fn read_sized(
        &mut self,
        bus: &mut impl Bus,
        address: u32,
        size: Size,
    ) -> Result<u32, BusErrorKind> {
        self.flush_extension_prefetch(bus)?;
        let fc = self.operand_fc();
        match size {
            Size::Byte => {
                let value = self.read8(bus, fc, address)?;
                self.charge(4);
                Ok(u32::from(value))
            }
            Size::Word => {
                let value = self.read16(bus, fc, address)?;
                self.charge(4);
                Ok(u32::from(value))
            }
            Size::Long => {
                let value = self.read32(bus, fc, address)?;
                self.charge(8);
                Ok(value)
            }
        }
    }

    #[inline(always)]
    pub(super) fn write_sized(
        &mut self,
        bus: &mut impl Bus,
        address: u32,
        size: Size,
        value: u32,
    ) -> Result<(), BusErrorKind> {
        self.flush_extension_prefetch(bus)?;
        let fc = self.data_fc();
        match size {
            Size::Byte => {
                self.write8(bus, fc, address, value as u8)?;
                self.charge(4);
            }
            Size::Word => {
                self.write16(bus, fc, address, value as u16)?;
                self.charge(4);
            }
            Size::Long => {
                self.write32(bus, fc, address, value)?;
                self.charge(8);
            }
        }
        Ok(())
    }

    /// Resolve an EA for a read-modify-write operation.
    ///
    /// Predecrement is applied immediately (the access uses the new address),
    /// while postincrement is returned so the caller can apply it after the
    /// write with [`Cpu::ea_end`].
    pub(super) fn ea_begin(
        &mut self,
        bus: &mut impl Bus,
        ea: Ea,
        size: Size,
    ) -> Result<EaTarget, ExecError> {
        let target = match ea {
            Ea::Dn(register) => EaTarget::DataRegister(register),
            Ea::An(register) => EaTarget::AddressRegister(register),
            Ea::Indirect(register) => EaTarget::Memory {
                address: self.registers.a[register as usize],
                postincrement: None,
            },
            Ea::PostInc(register) => EaTarget::Memory {
                address: self.registers.a[register as usize],
                postincrement: Some((register, increment(register, size))),
            },
            Ea::PreDec(register) => {
                self.flush_extension_prefetch(bus)?;
                let idle = u32::from(self.now.predec_idle);
                self.now.predec_idle = 2;
                self.idle(bus, idle);
                let address =
                    self.registers.a[register as usize].wrapping_sub(increment(register, size));
                self.registers.a[register as usize] = address;
                EaTarget::Memory {
                    address,
                    postincrement: None,
                }
            }
            Ea::Disp16(register) => EaTarget::Memory {
                address: self.disp16_address(bus, register)?,
                postincrement: None,
            },
            Ea::Index(register) => {
                let base = self.registers.a[register as usize];
                let address = self.index_address(bus, base, FunctionCode::USER_DATA)?;
                EaTarget::Memory {
                    address,
                    postincrement: None,
                }
            }
            Ea::AbsW => {
                let address = self.fetch_word(bus)? as i16 as i32 as u32;
                EaTarget::Memory {
                    address,
                    postincrement: None,
                }
            }
            Ea::AbsL => {
                let address = self.fetch_long(bus)?;
                EaTarget::Memory {
                    address,
                    postincrement: None,
                }
            }
            Ea::PcDisp16 => {
                let address = self.pc_disp16_address(bus)?;
                EaTarget::Memory {
                    address,
                    postincrement: None,
                }
            }
            Ea::PcIndex => {
                let base = self.registers.pc;
                let address = self.index_address(bus, base, FunctionCode::USER_PROGRAM)?;
                EaTarget::Memory {
                    address,
                    postincrement: None,
                }
            }
            Ea::Imm => return Err(ExecError::Illegal),
        };
        Ok(target)
    }

    /// Take back the increment of `An`, which was `address`, if `error` is one
    /// that stops the 68000 from making it.
    ///
    /// That is an address error. The 68010 takes back only a long's.
    #[cold]
    fn undo_increment(&mut self, register: u8, address: u32, size: Size, error: BusErrorKind) {
        if error == BusErrorKind::Address && (self.is_68000() || matches!(size, Size::Long)) {
            self.registers.a[register as usize] = address;
        }
    }

    /// [`Cpu::ea_end`] for an operand that could not be read.
    #[cold]
    pub(super) fn ea_abandon(&mut self, target: EaTarget, size: Size, error: BusErrorKind) {
        self.ea_end(target);
        if let EaTarget::Memory {
            address,
            postincrement: Some((register, _)),
        } = target
        {
            self.undo_increment(register, address, size, error);
        }
    }

    /// Complete a read-modify-write EA: apply postincrement, if any.
    pub(super) fn ea_end(&mut self, target: EaTarget) {
        if let EaTarget::Memory {
            address,
            postincrement: Some((register, increment)),
        } = target
        {
            self.registers.a[register as usize] = address.wrapping_add(increment);
        }
    }
}

/// Where a read-modify-write operand lives.
#[derive(Clone, Copy, Debug)]
pub(super) enum EaTarget {
    /// `Dn`
    DataRegister(u8),
    /// `An`
    AddressRegister(u8),
    /// A memory operand at `address`; `postincrement` is applied after the
    /// write.
    Memory {
        /// Effective address of the operand.
        address: u32,
        /// `(register, amount)` for `(An)+`, applied by [`Cpu::ea_end`].
        postincrement: Option<(u8, u32)>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::{BusError, FunctionCode};
    use crate::cpu::exceptions::Exception;
    use crate::cpu::{CpuConfig, CpuVariant, FpuVariant, PrefetchModel};
    use crate::test_support::FlatBus;

    fn cpu_68020() -> Cpu {
        let mut cpu = Cpu::new(CpuConfig {
            variant: CpuVariant::Mc68020,
            fpu: FpuVariant::None,
            prefetch_model: PrefetchModel::Fast,
        });
        cpu.registers_mut().pc = 0x100;
        cpu
    }

    /// Resolve the `(An)`-based indexed mode whose extension word is at PC.
    fn indexed(cpu: &mut Cpu, bus: &mut FlatBus) -> u32 {
        let base = cpu.registers().a[0];
        cpu.index_address(bus, base, FunctionCode::USER_DATA)
            .unwrap()
    }

    /// Step `words` at $100 on `variant` with `A0` = $1000 and `D1` = 4, over
    /// memory in which every long from $1000 to $1FFC holds its own address.
    fn step_over_address_map(variant: CpuVariant, words: &[u16]) -> Cpu {
        let mut bus = FlatBus::new();
        for (word, address) in words.iter().zip((0x100u32..).step_by(2)) {
            bus.write_u16(address, *word).unwrap();
        }
        for address in (0x1000..0x2000).step_by(4) {
            bus.write_u32(address, address).unwrap();
        }
        let mut cpu = Cpu::new(CpuConfig {
            variant,
            fpu: FpuVariant::None,
            prefetch_model: PrefetchModel::Fast,
        });
        cpu.registers_mut().pc = 0x100;
        cpu.registers_mut().a[0] = 0x1000;
        cpu.registers_mut().d[1] = 4;
        cpu.step(&mut bus).unwrap();
        cpu
    }

    #[test]
    fn a_16_bit_displacement_is_never_an_extension_format() {
        // Bit 8 marks the full format only in the indexed modes' extension
        // word; in (d16,An) and (d16,PC) it is part of the displacement.
        for variant in [CpuVariant::Mc68000, CpuVariant::Mc68020] {
            // MOVE.L ($0100,A0),D2
            let cpu = step_over_address_map(variant, &[0x2428, 0x0100]);
            assert_eq!(cpu.registers().d[2], 0x1100, "{variant:?}");
            assert_eq!(cpu.registers().pc, 0x104);
            // MOVE.L ($0FFE,PC),D2, counted from the extension word at $102
            let cpu = step_over_address_map(variant, &[0x243A, 0x0FFE]);
            assert_eq!(cpu.registers().d[2], 0x1100, "{variant:?}");
        }
        // Both displacements are signed.
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xFF00).unwrap();
        let mut cpu = cpu_68020();
        cpu.registers_mut().a[0] = 0x1000;
        assert_eq!(cpu.disp16_address(&mut bus, 0), Ok(0x0F00));
        cpu.registers_mut().pc = 0x100;
        assert_eq!(cpu.pc_disp16_address(&mut bus), Ok(0));
    }

    #[test]
    fn brief_format_index_is_scaled_on_the_68020_only() {
        // MOVE.L (8,A0,D1.L*scale),D2
        for (extension, scaled) in [
            (0x1808, 0x100C),
            (0x1A08, 0x1010),
            (0x1C08, 0x1018),
            (0x1E08, 0x1028),
        ] {
            let cpu = step_over_address_map(CpuVariant::Mc68020, &[0x2430, extension]);
            assert_eq!(cpu.registers().d[2], scaled, "{extension:04X}");
            let cpu = step_over_address_map(CpuVariant::Mc68000, &[0x2430, extension]);
            assert_eq!(cpu.registers().d[2], 0x100C, "{extension:04X}");
        }
        // ($7E,PC,D1.W*8), counted from the extension word at $100
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0x167E).unwrap();
        let mut cpu = cpu_68020();
        cpu.registers_mut().d[1] = 4;
        let address = cpu.index_address(&mut bus, 0x100, FunctionCode::USER_DATA);
        assert_eq!(address, Ok(0x100 + 0x7E + 4 * 8));
    }

    #[test]
    fn reserved_full_format_encodings_are_illegal() {
        // LEA (bd,A0,Xn),A2 with: a base displacement size of 0, bit 3 set,
        // and I/IS 100 (or 1xx with the index suppressed).
        for (extension, illegal) in [
            (0x0100, true),
            (0x0118, true),
            (0x0114, true),
            (0x0154, true),
            (0x0157, true),
            (0x0110, false),
            (0x0150, false),
            (0x0117, false),
            (0x0153, false),
        ] {
            let mut bus = FlatBus::new();
            for (index, word) in [0x45F0, extension].into_iter().enumerate() {
                bus.write_u16(0x100 + 2 * index as u32, word).unwrap();
            }
            let mut cpu = cpu_68020();
            cpu.registers_mut().a[0] = 0x1000;
            cpu.registers_mut().pc = 0x100;
            let mut raised = None;
            cpu.step_with(&mut bus, |cpu, _, exception| {
                raised = Some((exception, cpu.registers().pc));
                true
            })
            .unwrap();
            let expected = illegal.then_some((Exception::IllegalInstruction, 0x100));
            assert_eq!(raised, expected, "{extension:04X}");
        }
    }

    #[test]
    fn full_format_scaled_index_and_word_displacement() {
        let mut bus = FlatBus::new();
        let mut cpu = cpu_68020();
        cpu.registers_mut().a[0] = 0x1000;
        cpu.registers_mut().d[1] = 4;
        // D1.L, scale 2, full format, word base displacement.
        bus.write_u16(0x100, 0x1B20).unwrap();
        bus.write_u16(0x102, 0x0010).unwrap();
        let address = indexed(&mut cpu, &mut bus);
        assert_eq!(address, 0x1000 + 4 * 2 + 0x10);
        assert_eq!(cpu.registers().pc, 0x104);
    }

    #[test]
    fn full_format_index_suppression_and_long_displacement() {
        let mut bus = FlatBus::new();
        let mut cpu = cpu_68020();
        cpu.registers_mut().a[0] = 0x2000;
        // Full format, index suppressed, long base displacement.
        bus.write_u16(0x100, 0x0170).unwrap();
        bus.write_u32(0x102, 0x0000_1234).unwrap();
        let address = indexed(&mut cpu, &mut bus);
        assert_eq!(address, 0x3234);
    }

    #[test]
    fn full_format_base_suppression() {
        let mut bus = FlatBus::new();
        let mut cpu = cpu_68020();
        cpu.registers_mut().a[0] = 0x9000;
        cpu.registers_mut().d[1] = 0x10;
        // D1.L, scale 1, full format, base suppressed, word displacement.
        bus.write_u16(0x100, 0x19A0).unwrap();
        bus.write_u16(0x102, 0x0004).unwrap();
        let address = indexed(&mut cpu, &mut bus);
        assert_eq!(address, 0x14);
    }

    #[test]
    fn full_format_word_index_is_sign_extended() {
        let mut bus = FlatBus::new();
        let mut cpu = cpu_68020();
        cpu.registers_mut().d[1] = 0xFFFF_8000;
        // D1.W, scale 1, full format, base suppressed, no displacement.
        bus.write_u16(0x100, 0x1190).unwrap();
        let address = indexed(&mut cpu, &mut bus);
        assert_eq!(address, 0xFFFF_8000);
    }

    #[test]
    fn addressing_is_32_bit_on_68020() {
        struct ProbeBus {
            address: u32,
        }
        impl Bus for ProbeBus {
            fn read_u8(&mut self, a: u32) -> Result<u8, BusError> {
                self.address = a;
                Ok(0)
            }
            fn read_u16(&mut self, a: u32) -> Result<u16, BusError> {
                self.address = a;
                Ok(0)
            }
            fn read_u32(&mut self, a: u32) -> Result<u32, BusError> {
                self.address = a;
                Ok(0)
            }
            fn write_u8(&mut self, _: u32, _: u8) -> Result<(), BusError> {
                Ok(())
            }
            fn write_u16(&mut self, _: u32, _: u16) -> Result<(), BusError> {
                Ok(())
            }
            fn write_u32(&mut self, _: u32, _: u32) -> Result<(), BusError> {
                Ok(())
            }
            fn read_u16_fc(&mut self, a: u32, _: FunctionCode) -> Result<u16, BusError> {
                self.address = a;
                Ok(0)
            }
        }
        let mut bus = ProbeBus { address: 0 };
        let mut cpu = cpu_68020();
        cpu.read_sized(&mut bus, 0x1234_5678, Size::Word).unwrap();
        assert_eq!(bus.address, 0x1234_5678);
    }

    #[test]
    fn full_format_memory_indirect_preindexed() {
        let mut bus = FlatBus::new();
        let mut cpu = cpu_68020();
        cpu.registers_mut().a[0] = 0x1000;
        cpu.registers_mut().d[1] = 4;
        // D1.L, scale 1, full, word BD, I/IS=010 (preindex, word outer).
        bus.write_u16(0x100, 0x1922).unwrap();
        bus.write_u16(0x102, 0x0010).unwrap(); // base displacement
        bus.write_u16(0x104, 0x0008).unwrap(); // outer displacement
        bus.write_u32(0x1014, 0x0000_2000).unwrap(); // indirect pointer
        let address = indexed(&mut cpu, &mut bus);
        assert_eq!(address, 0x2008);
    }

    #[test]
    fn full_format_memory_indirect_postindexed() {
        let mut bus = FlatBus::new();
        let mut cpu = cpu_68020();
        cpu.registers_mut().a[0] = 0x1000;
        cpu.registers_mut().d[1] = 4;
        // D1.L, scale 1, full, word BD, I/IS=110 (postindex, word outer).
        bus.write_u16(0x100, 0x1926).unwrap();
        bus.write_u16(0x102, 0x0010).unwrap();
        bus.write_u16(0x104, 0x0008).unwrap();
        bus.write_u32(0x1010, 0x0000_2000).unwrap();
        let address = indexed(&mut cpu, &mut bus);
        assert_eq!(address, 0x200C);
    }

    #[test]
    fn full_format_memory_indirect_with_index_suppressed() {
        let mut bus = FlatBus::new();
        let mut cpu = cpu_68020();
        cpu.registers_mut().a[0] = 0x1000;
        // IS set, I/IS=001 (indirect, null outer), null BD.
        bus.write_u16(0x100, 0x0151).unwrap();
        bus.write_u32(0x1000, 0x0000_3000).unwrap();
        let address = indexed(&mut cpu, &mut bus);
        assert_eq!(address, 0x3000);
    }
}
