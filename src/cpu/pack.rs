//! `PACK` and `UNPK` (68020+ BCD pack/unpack).

use crate::bus::Bus;

use super::ea::increment;
use super::{Cpu, ExecError, Model, Size};

impl<M: Model> Cpu<M> {
    /// `PACK Dx,Dy,#adjust` or `PACK -(Ax),-(Ay),#adjust`.
    #[inline(never)]
    pub(super) fn execute_pack(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        if !self.is_32_bit() {
            return Err(ExecError::Illegal);
        }
        let adjustment = u32::from(self.fetch_word(bus)?);
        let source = (opcode & 7) as usize;
        let destination = ((opcode >> 9) & 7) as usize;

        if opcode & 0x0008 == 0 {
            let value = self.registers.d[source].wrapping_add(adjustment);
            let packed = ((value >> 4) & 0x00F0) | (value & 0x000F);
            self.registers.d[destination] = (self.registers.d[destination] & 0xFFFF_FF00) | packed;
        } else {
            let fc = self.data_fc();
            let first_address =
                self.registers.a[source].wrapping_sub(increment(source as u8, Size::Byte));
            self.registers.a[source] = first_address;
            let first = self.read8(bus, fc, first_address)?;
            let second_address =
                self.registers.a[source].wrapping_sub(increment(source as u8, Size::Byte));
            self.registers.a[source] = second_address;
            let second = self.read8(bus, fc, second_address)?;
            // The byte at the lower address, fetched second, is the high one.
            let value = (u32::from(second) << 8 | u32::from(first)).wrapping_add(adjustment);
            let packed = ((value >> 4) & 0x00F0) | (value & 0x000F);
            let address = self.registers.a[destination]
                .wrapping_sub(increment(destination as u8, Size::Byte));
            self.registers.a[destination] = address;
            self.write8(bus, fc, address, packed as u8)?;
        }
        Ok(())
    }

    /// `UNPK Dx,Dy,#adjust` or `UNPK -(Ax),-(Ay),#adjust`.
    #[inline(never)]
    pub(super) fn execute_unpk(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        if !self.is_32_bit() {
            return Err(ExecError::Illegal);
        }
        let adjustment = u32::from(self.fetch_word(bus)?);
        let source = (opcode & 7) as usize;
        let destination = ((opcode >> 9) & 7) as usize;

        if opcode & 0x0008 == 0 {
            let value = self.registers.d[source];
            let unpacked = (((value << 4) & 0x0F00) | (value & 0x000F)).wrapping_add(adjustment);
            self.registers.d[destination] =
                (self.registers.d[destination] & 0xFFFF_0000) | (unpacked & 0xFFFF);
        } else {
            let fc = self.data_fc();
            let source_address =
                self.registers.a[source].wrapping_sub(increment(source as u8, Size::Byte));
            self.registers.a[source] = source_address;
            let byte = self.read8(bus, fc, source_address)?;
            let unpacked = (((u32::from(byte) << 4) & 0x0F00) | (u32::from(byte) & 0x000F))
                .wrapping_add(adjustment);
            let low_address = self.registers.a[destination]
                .wrapping_sub(increment(destination as u8, Size::Byte));
            self.registers.a[destination] = low_address;
            self.write8(bus, fc, low_address, unpacked as u8)?;
            let high_address = self.registers.a[destination]
                .wrapping_sub(increment(destination as u8, Size::Byte));
            self.registers.a[destination] = high_address;
            self.write8(bus, fc, high_address, (unpacked >> 8) as u8)?;
        }
        Ok(())
    }
}
