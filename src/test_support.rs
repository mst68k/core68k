//! Shared test utilities. Compiled only under `cfg(test)`.

use std::vec;
use std::vec::Vec;

use crate::bus::{Bus, BusError, FunctionCode};

/// A flat 64 KiB big-endian memory.
#[derive(Clone, PartialEq, Eq)]
pub struct FlatBus {
    memory: Vec<u8>,
    /// Vector returned by `interrupt_ack`, if any.
    pub interrupt_vector: Option<u8>,
}

impl FlatBus {
    /// 64 KiB of zeroed memory.
    pub fn new() -> Self {
        Self {
            memory: vec![0; 0x1_0000],
            interrupt_vector: None,
        }
    }

    fn index(address: u32) -> usize {
        (address as usize) & 0xFFFF
    }

    /// Read a word without going through the `Bus` trait (test convenience).
    pub fn peek_u16(&self, address: u32) -> u16 {
        let high = self.memory[Self::index(address)];
        let low = self.memory[Self::index(address.wrapping_add(1))];
        u16::from(high) << 8 | u16::from(low)
    }
}

impl Default for FlatBus {
    fn default() -> Self {
        Self::new()
    }
}

impl Bus for FlatBus {
    fn read_u8(&mut self, address: u32) -> Result<u8, BusError> {
        Ok(self.memory[Self::index(address)])
    }

    fn read_u16(&mut self, address: u32) -> Result<u16, BusError> {
        let high = self.memory[Self::index(address)];
        let low = self.memory[Self::index(address.wrapping_add(1))];
        Ok(u16::from(high) << 8 | u16::from(low))
    }

    fn read_u32(&mut self, address: u32) -> Result<u32, BusError> {
        let high = self.read_u16(address)?;
        let low = self.read_u16(address.wrapping_add(2))?;
        Ok(u32::from(high) << 16 | u32::from(low))
    }

    fn write_u8(&mut self, address: u32, value: u8) -> Result<(), BusError> {
        self.memory[Self::index(address)] = value;
        Ok(())
    }

    fn write_u16(&mut self, address: u32, value: u16) -> Result<(), BusError> {
        self.memory[Self::index(address)] = (value >> 8) as u8;
        self.memory[Self::index(address.wrapping_add(1))] = value as u8;
        Ok(())
    }

    fn write_u32(&mut self, address: u32, value: u32) -> Result<(), BusError> {
        self.write_u16(address, (value >> 16) as u16)?;
        self.write_u16(address.wrapping_add(2), value as u16)
    }

    fn read_u16_fc(&mut self, address: u32, _fc: FunctionCode) -> Result<u16, BusError> {
        self.read_u16(address)
    }

    fn write_u16_fc(
        &mut self,
        address: u32,
        value: u16,
        _fc: FunctionCode,
    ) -> Result<(), BusError> {
        self.write_u16(address, value)
    }

    fn interrupt_ack(&mut self, _level: u8) -> Option<u8> {
        self.interrupt_vector
    }
}
