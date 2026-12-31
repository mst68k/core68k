//! `MOVEM` and `MOVEP`.

use crate::bus::{Bus, BusErrorKind};

use super::ea::{Ea, EaTarget};
use super::{Cpu, ExecError, Model, Size};

impl<M: Model> Cpu<M> {
    /// `MOVEM` in either direction.
    ///
    /// `to_memory` selects register-to-memory; `long` selects the 32-bit form.
    #[inline(never)]
    pub(super) fn execute_movem(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
        to_memory: bool,
        long: bool,
    ) -> Result<(), ExecError> {
        let size = if long { Size::Long } else { Size::Word };
        let bytes = if long { 4 } else { 2 };
        let mask = self.fetch_word(bus)?;
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;

        if to_memory {
            match ea {
                Ea::PreDec(register) => {
                    // For predecrement the mask is read in reverse: bit 0
                    // selects A7 and bit 15 selects D0. The base register
                    // stores its value from instruction start, not the
                    // running decremented pointer; the 68020 stores that
                    // value less one operand.
                    let mut stored_base = self.registers.a[register as usize];
                    if self.is_32_bit() {
                        stored_base = stored_base.wrapping_sub(bytes);
                    }
                    for index in (0..16).rev() {
                        if mask & (1 << (15 - index)) == 0 {
                            continue;
                        }
                        let value = if index == u16::from(register) + 8 {
                            stored_base
                        } else {
                            self.movem_register(index)
                        };
                        if long && !self.is_32_bit() {
                            // Long pushes are two word writes, low word first.
                            let low_address = self.registers.a[register as usize].wrapping_sub(2);
                            self.write_word_data(bus, low_address, value as u16)?;
                            self.registers.a[register as usize] = low_address;
                            let high_address = low_address.wrapping_sub(2);
                            self.write_word_data(bus, high_address, (value >> 16) as u16)?;
                            self.registers.a[register as usize] = high_address;
                        } else {
                            let address = self.registers.a[register as usize].wrapping_sub(bytes);
                            self.write_sized(bus, address, size, value)?;
                            self.registers.a[register as usize] = address;
                        }
                    }
                    Ok(())
                }
                Ea::PostInc(_) | Ea::PcDisp16 | Ea::PcIndex | Ea::Imm | Ea::Dn(_) | Ea::An(_) => {
                    Err(ExecError::Illegal)
                }
                _ => {
                    let mut address = self.movem_base_address(bus, ea, size)?;
                    for index in 0..16 {
                        if mask & (1 << index) == 0 {
                            continue;
                        }
                        let value = self.movem_register(index);
                        self.write_sized(bus, address, size, value)?;
                        address = address.wrapping_add(bytes);
                    }
                    Ok(())
                }
            }
        } else {
            match ea {
                Ea::PostInc(register) => {
                    // Read through a local pointer; the register is committed
                    // at the end, with the pending increment also committed if
                    // a transfer faults.
                    let mut address = self.registers.a[register as usize];
                    for index in 0..16 {
                        if mask & (1 << index) == 0 {
                            continue;
                        }
                        let current = address;
                        address = address.wrapping_add(bytes);
                        match self.read_sized(bus, current, size) {
                            Ok(value) => self.store_movem_register(index, value, size),
                            Err(error) => {
                                // A bus error leaves one word committed.
                                let committed = match error {
                                    BusErrorKind::Bus => 2,
                                    BusErrorKind::Address => 0,
                                };
                                self.registers.a[register as usize] =
                                    current.wrapping_add(committed);
                                return Err(error.into());
                            }
                        }
                    }
                    self.registers.a[register as usize] = address;
                    if self.exact() {
                        // The 68000 performs one extra, discarded word read.
                        let fc = self.operand_fc();
                        let _ = self.read16(bus, fc, address)?;
                        self.charge(4);
                    }
                    Ok(())
                }
                Ea::PreDec(_) | Ea::Imm | Ea::Dn(_) | Ea::An(_) => Err(ExecError::Illegal),
                _ => {
                    let mut address = self.movem_base_address(bus, ea, size)?;
                    for index in 0..16 {
                        if mask & (1 << index) == 0 {
                            continue;
                        }
                        let value = self.read_sized(bus, address, size)?;
                        address = address.wrapping_add(bytes);
                        self.store_movem_register(index, value, size);
                    }
                    if self.exact() {
                        let fc = self.operand_fc();
                        let _ = self.read16(bus, fc, address)?;
                        self.charge(4);
                    }
                    Ok(())
                }
            }
        }
    }

    fn movem_base_address(
        &mut self,
        bus: &mut impl Bus,
        ea: Ea,
        size: Size,
    ) -> Result<u32, ExecError> {
        match self.ea_begin(bus, ea, size)? {
            EaTarget::Memory { address, .. } => Ok(address),
            _ => Err(ExecError::Illegal),
        }
    }

    fn movem_register(&self, index: u16) -> u32 {
        if index < 8 {
            self.registers.d[index as usize]
        } else {
            self.registers.a[index as usize - 8]
        }
    }

    fn store_movem_register(&mut self, index: u16, value: u32, size: Size) {
        let value = if matches!(size, Size::Word) {
            size.sign_extend(value)
        } else {
            value
        };
        if index < 8 {
            self.registers.d[index as usize] = value;
        } else {
            self.registers.a[index as usize - 8] = value;
        }
    }

    /// `MOVEP` in either direction.
    #[inline(never)]
    pub(super) fn execute_movep(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        let data_register = ((opcode >> 9) & 7) as usize;
        let address_register = (opcode & 7) as usize;
        let mode = ((opcode >> 6) & 3) as u8;
        let to_memory = mode & 2 != 0;
        let long = mode & 1 != 0;
        let displacement = self.fetch_word(bus)? as i16 as i32 as u32;
        // The displacement word's refill runs before the byte transfers.
        self.flush_extension_prefetch(bus)?;
        let base = self.registers.a[address_register].wrapping_add(displacement);
        let words = if long { 4 } else { 2 };
        let fc = self.data_fc();

        if to_memory {
            let value = self.registers.d[data_register];
            for index in 0..words {
                let shift = 8 * (words - 1 - index);
                let byte = (value >> shift) as u8;
                self.write8(bus, fc, base.wrapping_add(2 * index), byte)?;
                self.charge(4);
            }
        } else {
            let mut value = 0u32;
            for index in 0..words {
                let byte = self.read8(bus, fc, base.wrapping_add(2 * index))?;
                self.charge(4);
                value = value << 8 | u32::from(byte);
            }
            if long {
                self.registers.d[data_register] = value;
            } else {
                self.registers.d[data_register] =
                    (self.registers.d[data_register] & 0xFFFF_0000) | value;
            }
        }
        Ok(())
    }
}
