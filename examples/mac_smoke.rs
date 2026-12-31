//! End-to-end smoke test: run a hand-assembled 68000 loop.
//!
//! ```text
//!         MOVEQ   #5,D0          ; 7005
//!         MOVEQ   #0,D1          ; 7200
//! loop:   ADD.W   D0,D1          ; D240
//!         SUBQ.W  #1,D0          ; 5340
//!         BNE.S   loop           ; 66FA
//! ```
//!
//! At the end D1 = 5 + 4 + 3 + 2 + 1 = 15.

use core68k::bus::{Bus, BusError};
use core68k::cpu::{Cpu, CpuConfig, PrefetchModel};

/// A flat 64 KiB big-endian memory.
struct Memory {
    bytes: Vec<u8>,
}

impl Memory {
    fn new() -> Self {
        Self {
            bytes: vec![0; 0x1_0000],
        }
    }

    fn write_word(&mut self, address: u32, value: u16) {
        self.bytes[address as usize] = (value >> 8) as u8;
        self.bytes[address as usize + 1] = value as u8;
    }
}

impl Bus for Memory {
    fn read_u8(&mut self, address: u32) -> Result<u8, BusError> {
        Ok(self.bytes[(address as usize) & 0xFFFF])
    }
    fn read_u16(&mut self, address: u32) -> Result<u16, BusError> {
        let high = self.bytes[(address as usize) & 0xFFFF];
        let low = self.bytes[(address as usize + 1) & 0xFFFF];
        Ok(u16::from(high) << 8 | u16::from(low))
    }
    fn read_u32(&mut self, address: u32) -> Result<u32, BusError> {
        let high = self.read_u16(address)?;
        let low = self.read_u16(address.wrapping_add(2))?;
        Ok(u32::from(high) << 16 | u32::from(low))
    }
    fn write_u8(&mut self, address: u32, value: u8) -> Result<(), BusError> {
        self.bytes[(address as usize) & 0xFFFF] = value;
        Ok(())
    }
    fn write_u16(&mut self, address: u32, value: u16) -> Result<(), BusError> {
        self.write_u8(address, (value >> 8) as u8)?;
        self.write_u8(address.wrapping_add(1), value as u8)
    }
    fn write_u32(&mut self, address: u32, value: u32) -> Result<(), BusError> {
        self.write_u16(address, (value >> 16) as u16)?;
        self.write_u16(address.wrapping_add(2), value as u16)
    }
}

fn main() {
    let mut memory = Memory::new();
    let program = [0x7005u16, 0x7200, 0xD240, 0x5340, 0x66FA];
    for (index, word) in program.iter().enumerate() {
        memory.write_word(0x100 + 2 * index as u32, *word);
    }

    let mut cpu = Cpu::new(CpuConfig {
        variant: core68k::cpu::CpuVariant::Mc68000,
        fpu: core68k::cpu::FpuVariant::None,
        prefetch_model: PrefetchModel::Fast,
    });
    cpu.registers_mut().pc = 0x100;
    cpu.registers_mut().a[7] = 0x800;

    for _ in 0..100 {
        cpu.step(&mut memory).expect("no halt");
        if cpu.registers().pc >= 0x10A {
            break;
        }
    }

    let result = cpu.registers().d[1];
    println!("D0 = {}, D1 = {}", cpu.registers().d[0], result);
    assert_eq!(result, 15, "1+2+3+4+5");
}
