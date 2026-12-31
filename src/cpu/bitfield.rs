//! 68020 bit field instructions (`BFTST`, `BFEXTU`, `BFEXTS`, `BFFFO`,
//! `BFCHG`, `BFCLR`, `BFSET`, `BFINS`).

use crate::bus::Bus;

use super::ea::{Ea, EaTarget};
use super::{Cpu, ExecError, Model, Size};

fn field_mask(width: u32) -> u64 {
    if width >= 32 {
        0xFFFF_FFFF
    } else {
        (1u64 << width) - 1
    }
}

/// Split a signed bit offset into a byte address and a 0-7 bit position.
fn byte_and_bit(address: u32, offset: i32) -> (u32, u32) {
    let mut address = address.wrapping_add((offset / 8) as u32);
    let mut bit = offset % 8;
    if bit < 0 {
        bit += 8;
        address = address.wrapping_sub(1);
    }
    (address, bit as u32)
}

impl<M: Model> Cpu<M> {
    /// Decode and execute a bit field instruction.
    #[inline(never)]
    pub(super) fn execute_bitfield(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        if !self.is_32_bit() {
            return Err(ExecError::Illegal);
        }
        // The bit field extension word precedes any EA extension words.
        let extension = self.fetch_word(bus)?;
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        if matches!(ea, Ea::An(_) | Ea::PostInc(_) | Ea::PreDec(_) | Ea::Imm) {
            return Err(ExecError::Illegal);
        }
        // BFCHG, BFCLR, BFSET and BFINS write the field back.
        if matches!((opcode >> 8) & 0xF, 0xA | 0xC | 0xE | 0xF) && !ea.is_alterable() {
            return Err(ExecError::Illegal);
        }

        let mut offset = i32::from((extension >> 6) & 0x1F);
        if extension & 0x0800 != 0 {
            offset = self.registers.d[(offset as usize) & 7] as i32;
        }
        let mut width = u32::from(extension & 0x1F);
        if extension & 0x0020 != 0 {
            width = self.registers.d[(width as usize) & 7];
        }
        let width = width.wrapping_sub(1) & 31;
        let width = width + 1;
        let register = ((extension >> 12) & 7) as usize;

        let target = self.ea_begin(bus, ea, Size::Long)?;
        let field = match target {
            EaTarget::DataRegister(base) => {
                // BFFFO counts from the offset as it is used here.
                offset &= 31;
                let value = self.registers.d[base as usize];
                Self::extract_register(value, offset, width)
            }
            EaTarget::Memory { address, .. } => self.extract_memory(bus, address, offset, width)?,
            EaTarget::AddressRegister(_) => return Err(ExecError::Illegal),
        };

        let operation = (opcode >> 8) & 0x0F;
        let tested = if operation == 0xF {
            // BFINS reports on the value it inserts, the rest on the old field.
            self.registers.d[register] & field_mask(width) as u32
        } else {
            field
        };
        self.set_bitfield_flags(tested, width);
        match operation {
            0x8 => Ok(()), // BFTST
            0x9 => {
                // BFEXTU
                self.registers.d[register] = field;
                Ok(())
            }
            0xA => self.modify_bitfield(bus, target, offset, width, !field),
            0xB => {
                // BFEXTS
                self.registers.d[register] = if width == 32 {
                    field
                } else {
                    ((field << (32 - width)) as i32 >> (32 - width)) as u32
                };
                Ok(())
            }
            0xC => self.modify_bitfield(bus, target, offset, width, 0), // BFCLR
            0xD => {
                // BFFFO
                let position = if field == 0 {
                    width
                } else {
                    field.leading_zeros() - (32 - width)
                };
                self.registers.d[register] = (offset as u32).wrapping_add(position);
                Ok(())
            }
            0xE => self.modify_bitfield(bus, target, offset, width, 0xFFFF_FFFF), // BFSET
            0xF => {
                // BFINS
                let source = self.registers.d[register];
                self.modify_bitfield(bus, target, offset, width, source)
            }
            _ => Err(ExecError::Illegal),
        }
    }

    fn extract_register(value: u32, offset: i32, width: u32) -> u32 {
        let rotated = value.rotate_left(offset.rem_euclid(32) as u32);
        rotated >> (32 - width)
    }

    fn insert_register(value: u32, offset: i32, width: u32, field: u32) -> u32 {
        let mask = u32::MAX << (32 - width);
        let offset = offset.rem_euclid(32) as u32;
        let rotated_mask = mask.rotate_right(offset);
        let rotated_field = (field << (32 - width)).rotate_right(offset);
        (value & !rotated_mask) | (rotated_field & rotated_mask)
    }

    fn extract_memory(
        &mut self,
        bus: &mut impl Bus,
        address: u32,
        offset: i32,
        width: u32,
    ) -> Result<u32, super::BusErrorKind> {
        let (start, bit) = byte_and_bit(address, offset);
        let bytes = (bit + width).div_ceil(8);
        let fc = self.operand_fc();
        let mut buffer = 0u64;
        for index in 0..bytes {
            let byte = self.read8(bus, fc, start.wrapping_add(index))?;
            buffer = (buffer << 8) | u64::from(byte);
        }
        let shift = bytes * 8 - bit - width;
        Ok(((buffer >> shift) & field_mask(width)) as u32)
    }

    fn modify_bitfield(
        &mut self,
        bus: &mut impl Bus,
        target: EaTarget,
        offset: i32,
        width: u32,
        field: u32,
    ) -> Result<(), ExecError> {
        match target {
            EaTarget::DataRegister(base) => {
                let value = self.registers.d[base as usize];
                self.registers.d[base as usize] =
                    Self::insert_register(value, offset, width, field);
                Ok(())
            }
            EaTarget::Memory { address, .. } => {
                self.modify_memory(bus, address, offset, width, field)?;
                Ok(())
            }
            EaTarget::AddressRegister(_) => Err(ExecError::Illegal),
        }
    }

    fn modify_memory(
        &mut self,
        bus: &mut impl Bus,
        address: u32,
        offset: i32,
        width: u32,
        field: u32,
    ) -> Result<(), super::BusErrorKind> {
        let (start, bit) = byte_and_bit(address, offset);
        let bytes = (bit + width).div_ceil(8);
        let fc = self.data_fc();
        let mut original = [0u8; 5];
        let mut buffer = 0u64;
        for index in 0..bytes {
            let byte = self.read8(bus, fc, start.wrapping_add(index))?;
            original[index as usize] = byte;
            buffer = (buffer << 8) | u64::from(byte);
        }
        let shift = bytes * 8 - bit - width;
        let mask = field_mask(width) << shift;
        buffer = (buffer & !mask) | ((u64::from(field) & field_mask(width)) << shift);
        for index in 0..bytes {
            let byte = (buffer >> (8 * (bytes - 1 - index))) as u8;
            if byte != original[index as usize] {
                self.write8(bus, fc, start.wrapping_add(index), byte)?;
            }
        }
        Ok(())
    }

    fn set_bitfield_flags(&mut self, field: u32, width: u32) {
        let mut ccr = self.registers.sr.ccr();
        ccr.set_n(field & (1 << (width - 1)) != 0);
        ccr.set_z(field == 0);
        ccr.set_v(false);
        ccr.set_c(false);
        self.registers.sr.set_ccr(ccr);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu::{CpuConfig, CpuVariant, FpuVariant, PrefetchModel};
    use crate::test_support::FlatBus;

    fn cpu_at(pc: u32) -> Cpu {
        let mut cpu = Cpu::new(CpuConfig {
            variant: CpuVariant::Mc68020,
            fpu: FpuVariant::None,
            prefetch_model: PrefetchModel::Fast,
        });
        cpu.registers_mut().pc = pc;
        cpu.registers_mut().a[7] = 0x800;
        cpu
    }

    #[test]
    fn bfextu_register() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xE9C0).unwrap(); // BFEXTU D0{offset:width},D1
        bus.write_u16(0x102, 0x1108).unwrap(); // D1, offset 4, width 8
        let mut cpu = cpu_at(0x100);
        cpu.registers_mut().d[0] = 0x1234_5678;
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().d[1], 0x23);
    }

    #[test]
    fn bfexts_sign_extends() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xEBC0).unwrap();
        bus.write_u16(0x102, 0x1108).unwrap();
        let mut cpu = cpu_at(0x100);
        cpu.registers_mut().d[0] = 0x8ABC_0000;
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().d[1], 0xFFFF_FFAB);
    }

    #[test]
    fn bfset_and_bfclr() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xEEC0).unwrap(); // BFSET
        bus.write_u16(0x102, 0x0008).unwrap(); // offset 0, width 8
        let mut cpu = cpu_at(0x100);
        cpu.registers_mut().d[0] = 0x00FF_0000;
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().d[0], 0xFFFF_0000);

        bus.write_u16(0x104, 0xECC0).unwrap(); // BFCLR
        bus.write_u16(0x106, 0x0008).unwrap();
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().d[0], 0x00FF_0000);
    }

    #[test]
    fn a_whole_register_field_wraps_at_its_offset() {
        // BFINS D1,D0{8:32}: bit 31 of D1 goes to bit 8 from the top.
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xEFC0).unwrap();
        bus.write_u16(0x102, 0x1200).unwrap();
        let mut cpu = cpu_at(0x100);
        cpu.registers_mut().d[1] = 0x1234_5678;
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().d[0], 0x7812_3456);

        // BFCHG D0{8:32} complements the register whatever the offset.
        bus.write_u16(0x104, 0xEAC0).unwrap();
        bus.write_u16(0x106, 0x0200).unwrap();
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().d[0], !0x7812_3456);
    }

    #[test]
    fn bfins_inserts_source_register() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xEFC0).unwrap(); // BFINS D1,D0{offset:width}
        bus.write_u16(0x102, 0x1208).unwrap(); // source D1, offset 8, width 8
        let mut cpu = cpu_at(0x100);
        cpu.registers_mut().d[0] = 0x1234_5678;
        cpu.registers_mut().d[1] = 0xAB;
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().d[0], 0x12AB_5678);
    }

    #[test]
    fn bfffo_finds_first_set_bit() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xEDC0).unwrap();
        bus.write_u16(0x102, 0x1000).unwrap(); // D1, offset 0, width 32
        let mut cpu = cpu_at(0x100);
        cpu.registers_mut().d[0] = 0x0000_8000;
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().d[1], 16);
    }

    #[test]
    fn bfffo_counts_from_the_offset_within_a_register() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xEDC0).unwrap();
        bus.write_u16(0x102, 0x1880).unwrap(); // BFFFO D0{D2:32},D1
        let mut cpu = cpu_at(0x100);
        cpu.registers_mut().d[0] = 0x0000_8000;
        cpu.registers_mut().d[2] = 0xFFFF_FFE4; // 4, modulo 32
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().d[1], 4 + 12);
    }

    #[test]
    fn bfextu_memory_crosses_bytes() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xE9D0).unwrap(); // BFEXTU (A0){...},D1
        bus.write_u16(0x102, 0x1108).unwrap();
        bus.write_u8(0x200, 0x12).unwrap();
        bus.write_u8(0x201, 0x34).unwrap();
        let mut cpu = cpu_at(0x100);
        cpu.registers_mut().a[0] = 0x200;
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().d[1], 0x23);
    }

    #[test]
    fn extb_long_sign_extends_byte() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0x49C0).unwrap(); // EXTB.L D0
        let mut cpu = cpu_at(0x100);
        cpu.registers_mut().d[0] = 0x0000_0080;
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().d[0], 0xFFFF_FF80);
    }

    #[test]
    fn bfins_flags_describe_the_inserted_value() {
        // BFINS D1,D0{0:8}: the old field, the source, and N and Z after.
        for (old, source, n, z) in [
            (0x0000_0000, 0x0000_0080, true, false),
            (0xFF00_0000, 0xFFFF_FF00, false, true),
            (0xFF00_0000, 0xFFFF_FF7F, false, false),
        ] {
            let mut bus = FlatBus::new();
            bus.write_u16(0x100, 0xEFC0).unwrap();
            bus.write_u16(0x102, 0x1008).unwrap();
            let mut cpu = cpu_at(0x100);
            cpu.registers_mut().d[0] = old;
            cpu.registers_mut().d[1] = source;
            cpu.step(&mut bus).unwrap();
            let ccr = cpu.registers().sr.ccr();
            assert_eq!((ccr.n(), ccr.z()), (n, z), "{source:08X}");
        }
    }
}
