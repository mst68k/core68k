//! Mac-style boot flow: reset from ROM, install a RAM vector, jump to RAM.

use core68k::bus::{Bus, BusError};
use core68k::cpu::{Cpu, CpuConfig, CpuVariant, FpuVariant, PrefetchModel};

struct Memory {
    ram: Vec<u8>,
    rom: Vec<u8>,
}

impl Memory {
    fn new() -> Self {
        Self {
            ram: vec![0; 0x40_0000],
            rom: vec![0; 0x1_0000],
        }
    }

    fn ram_long(&self, address: u32) -> u32 {
        u32::from_be_bytes([
            self.ram[address as usize],
            self.ram[address as usize + 1],
            self.ram[address as usize + 2],
            self.ram[address as usize + 3],
        ])
    }

    fn rom_word(&mut self, address: u32, value: u16) {
        let offset = address as usize - 0x40_0000;
        self.rom[offset] = (value >> 8) as u8;
        self.rom[offset + 1] = value as u8;
    }

    fn rom_long(&mut self, address: u32, value: u32) {
        self.rom_word(address, (value >> 16) as u16);
        self.rom_word(address + 2, value as u16);
    }
}

impl Bus for Memory {
    fn read_u8(&mut self, address: u32) -> Result<u8, BusError> {
        match address & 0x00FF_FFFF {
            0x00_0000..=0x3F_FFFF => Ok(self.ram[address as usize]),
            0x40_0000..=0x40_FFFF => Ok(self.rom[(address - 0x40_0000) as usize]),
            other => Err(BusError::bus(other)),
        }
    }
    fn read_u16(&mut self, address: u32) -> Result<u16, BusError> {
        let high = self.read_u8(address)?;
        let low = self.read_u8(address.wrapping_add(1))?;
        Ok(u16::from(high) << 8 | u16::from(low))
    }
    fn read_u32(&mut self, address: u32) -> Result<u32, BusError> {
        let high = self.read_u16(address)?;
        let low = self.read_u16(address.wrapping_add(2))?;
        Ok(u32::from(high) << 16 | u32::from(low))
    }
    fn write_u8(&mut self, address: u32, value: u8) -> Result<(), BusError> {
        match address & 0x00FF_FFFF {
            0x00_0000..=0x3F_FFFF => {
                self.ram[address as usize] = value;
                Ok(())
            }
            other => Err(BusError::bus(other)), // ROM is read-only
        }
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
    let mut bus = Memory::new();

    // Reset vectors in low RAM: supervisor stack and ROM entry point.
    bus.ram[0..4].copy_from_slice(&0x0000_0800u32.to_be_bytes());
    bus.ram[4..8].copy_from_slice(&0x0040_0000u32.to_be_bytes());

    // ROM: install a bus-error vector in RAM, leave a marker, jump to RAM.
    let mut address = 0x40_0000;
    for word in [0x23FCu16, 0x0000, 0x1000, 0x0000, 0x0008] {
        bus.rom_word(address, word);
        address += 2;
    }
    for word in [0x23FCu16, 0x0000, 0xCAFE, 0x0000, 0x0400] {
        bus.rom_word(address, word);
        address += 2;
    }
    bus.rom_word(address, 0x4EF9); // JMP $1000
    bus.rom_long(address + 2, 0x0000_1000);

    // RAM routine: increment a counter.
    bus.ram[0x1000] = 0x52; // ADDQ.L #1,(xxx).L
    bus.ram[0x1001] = 0xB9;
    bus.ram[0x1002..0x1006].copy_from_slice(&0x0000_0500u32.to_be_bytes());
    bus.ram[0x1006] = 0x4E; // NOP
    bus.ram[0x1007] = 0x71;

    let mut cpu = Cpu::new(CpuConfig {
        variant: CpuVariant::Mc68000,
        fpu: FpuVariant::None,
        prefetch_model: PrefetchModel::Fast,
    });
    cpu.reset(&mut bus).expect("reset");

    for _ in 0..32 {
        if cpu.registers().pc == 0x1000 {
            cpu.step(&mut bus).expect("ram routine");
            break;
        }
        cpu.step(&mut bus).expect("boot");
    }

    println!(
        "marker = {:#06X}, counter = {}, PC = {:#06X}",
        bus.ram_long(0x400),
        bus.ram_long(0x500),
        cpu.registers().pc
    );
    assert_eq!(bus.ram_long(0x400), 0xCAFE);
    assert_eq!(bus.ram_long(0x500), 1);
    assert!(bus.write_u8(0x40_0000, 0).is_err(), "ROM must be read-only");
}
