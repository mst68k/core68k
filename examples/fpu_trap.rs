//! End-to-end 68000 + 68881 exception example.
//!
//! Enables the operand-error trap, computes `log(-1)` through a memory
//! operand, and lets the operand-error exception vector to a handler. With the
//! trap enabled the result is the handler's to supply: FP1 still holds -1.

use core68k::bus::{Bus, BusError};
use core68k::cpu::{Cpu, CpuConfig, CpuVariant, FpuVariant, PrefetchModel};
use core68k::fpu::Extended80;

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

    fn write_long(&mut self, address: u32, value: u32) {
        self.write_word(address, (value >> 16) as u16);
        self.write_word(address + 2, value as u16);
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
    let program = [
        (0x100u32, 0x203Cu16), // MOVE.L #$2000,D0
        (0x102, 0x0000),
        (0x104, 0x2000),
        (0x106, 0xF200), // FMOVE.L D0,FPCR
        (0x108, 0x9000),
        (0x10A, 0x41F9), // LEA $300,A0
        (0x10C, 0x0000),
        (0x10E, 0x0300),
        (0x110, 0xF210), // FMOVE.X (A0),FP1
        (0x112, 0x4880),
        (0x114, 0xF210), // FLOGN.X (A0),FP1
        (0x116, 0x4894),
        (0x118, 0xF280), // FNOP takes the pending trap
        (0x11A, 0x0000),
        (0x1200, 0x7E01), // handler: MOVEQ #1,D7
        (0x1202, 0x4E71),
    ];
    for (address, word) in program {
        memory.write_word(address, word);
    }
    memory.write_long(0xD0, 0x0000_1200); // operand-error vector
    let minus_one = Extended80::from_f64_bits((-1.0f64).to_bits());
    for (index, byte) in minus_one.to_memory().into_iter().enumerate() {
        memory.write_u8(0x300 + index as u32, byte).unwrap();
    }

    let mut cpu = Cpu::new(CpuConfig {
        variant: CpuVariant::Mc68000,
        fpu: FpuVariant::Mc68881,
        prefetch_model: PrefetchModel::Fast,
    });
    cpu.registers_mut().a[7] = 0x800;
    cpu.registers_mut().pc = 0x100;

    for _ in 0..100 {
        cpu.step(&mut memory).expect("no halt");
        if cpu.registers().pc == 0x1200 {
            cpu.step(&mut memory).expect("handler");
            break;
        }
    }

    println!(
        "D7 = {}, FPIAR = {:#06X}, EXC = {:#04X}, FP1 = {:?}",
        cpu.registers().d[7],
        cpu.fpu().fpiar,
        cpu.fpu().exception_status(),
        cpu.fpu().fp[1]
    );
    assert_eq!(cpu.registers().d[7], 1);
    assert_eq!(cpu.fpu().fpiar, 0x114);
    assert_eq!(cpu.fpu().fp[1], minus_one);
}
