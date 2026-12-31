//! Repeated VIA Timer 1 interrupts on a Mac-style bus.
//!
//! The main program arms the timer and waits in STOP. Each interrupt enters a
//! handler through a bus-supplied IACK vector, increments a RAM counter, clears
//! the VIA interrupt flag and returns with RTE.

use core68k::bus::{Bus, BusError};
use core68k::cpu::{Cpu, CpuConfig, CpuHalt, CpuVariant, FpuVariant, PrefetchModel};

const VIA: u32 = 0x00E8_0000;

struct ViaBus {
    ram: Vec<u8>,
    via: [u8; 16],
    latch: u16,
    counter: u16,
    running: bool,
    ier: u8,
    ifr: u8,
}

impl ViaBus {
    fn new() -> Self {
        Self {
            ram: vec![0; 0x1_0000],
            via: [0; 16],
            latch: 0,
            counter: 0,
            running: false,
            ier: 0,
            ifr: 0,
        }
    }

    fn via_irq(&self) -> bool {
        self.ifr & self.ier != 0
    }

    fn tick(&mut self, cycles: u16) {
        if !self.running {
            return;
        }
        if self.counter <= cycles {
            self.counter = self.latch;
            self.ifr |= 0x40; // Timer 1
        } else {
            self.counter -= cycles;
        }
    }

    fn byte(&mut self, address: u32) -> u8 {
        self.tick(4);
        if (VIA..VIA + 16).contains(&address) {
            let register = (address - VIA) as usize;
            match register {
                13 => {
                    let value = self.ifr;
                    self.ifr = 0;
                    value
                }
                14 => self.ier,
                _ => self.via[register],
            }
        } else {
            self.ram[(address as usize) & 0xFFFF]
        }
    }

    fn write_byte(&mut self, address: u32, value: u8) {
        self.tick(4);
        if (VIA..VIA + 16).contains(&address) {
            let register = (address - VIA) as usize;
            match register {
                6 => self.latch = (self.latch & 0xFF00) | u16::from(value),
                7 => self.latch = (self.latch & 0x00FF) | (u16::from(value) << 8),
                14 => {
                    if value & 0x80 != 0 {
                        self.ier |= value & 0x7F;
                    } else {
                        self.ier &= !(value & 0x7F);
                    }
                    if self.ier & 0x40 != 0 && !self.running {
                        self.counter = self.latch;
                        self.running = true;
                    }
                }
                _ => self.via[register] = value,
            }
        } else {
            self.ram[(address as usize) & 0xFFFF] = value;
        }
    }
}

impl Bus for ViaBus {
    fn read_u8(&mut self, address: u32) -> Result<u8, BusError> {
        Ok(self.byte(address))
    }
    fn read_u16(&mut self, address: u32) -> Result<u16, BusError> {
        let high = self.byte(address);
        let low = self.byte(address.wrapping_add(1));
        Ok(u16::from(high) << 8 | u16::from(low))
    }
    fn read_u32(&mut self, address: u32) -> Result<u32, BusError> {
        let high = self.read_u16(address)?;
        let low = self.read_u16(address.wrapping_add(2))?;
        Ok(u32::from(high) << 16 | u32::from(low))
    }
    fn write_u8(&mut self, address: u32, value: u8) -> Result<(), BusError> {
        self.write_byte(address, value);
        Ok(())
    }
    fn write_u16(&mut self, address: u32, value: u16) -> Result<(), BusError> {
        self.write_byte(address, (value >> 8) as u8);
        self.write_byte(address.wrapping_add(1), value as u8);
        Ok(())
    }
    fn write_u32(&mut self, address: u32, value: u32) -> Result<(), BusError> {
        self.write_u16(address, (value >> 16) as u16)?;
        self.write_u16(address.wrapping_add(2), value as u16)
    }
    fn interrupt_ack(&mut self, level: u8) -> Option<u8> {
        if level == 1 {
            Some(0x60)
        } else {
            None
        }
    }
}

fn main() {
    let mut bus = ViaBus::new();
    let mut cpu = Cpu::new(CpuConfig {
        variant: CpuVariant::Mc68000,
        fpu: FpuVariant::None,
        prefetch_model: PrefetchModel::Fast,
    });
    cpu.registers_mut().a[7] = 0x800;
    cpu.registers_mut().pc = 0x100;

    bus.ram[0x180..0x184].copy_from_slice(&0x0000_1000u32.to_be_bytes()); // IACK vector $60

    let program: &[(u32, &[u16])] = &[
        (0x100, &[0x13FC, 0x0020, 0x00E8, 0x0006]), // MOVE.B #$20,$E80006
        (0x108, &[0x13FC, 0x0000, 0x00E8, 0x0007]), // MOVE.B #$00,$E80007
        (0x110, &[0x13FC, 0x00C0, 0x00E8, 0x000E]), // MOVE.B #$C0,$E8000E
        (0x118, &[0x4E72, 0x2000]),                 // STOP #$2000
        (0x11C, &[0x60FA]),                         // BRA.S 0x118
        (0x1000, &[0x52B9, 0x0000, 0x0400]),        // ADDQ.L #1,$400
        (0x1006, &[0x1C39, 0x00E8, 0x000D]),        // MOVE.B $E8000D,D6
        (0x100C, &[0x4E73]),                        // RTE
    ];
    for (address, words) in program {
        for (index, word) in words.iter().enumerate() {
            bus.write_u16(address + 2 * index as u32, *word).unwrap();
        }
    }

    for _ in 0..100_000 {
        if bus.via_irq() {
            cpu.request_interrupt(1);
        }
        match cpu.step(&mut bus) {
            Ok(_) => {}
            Err(CpuHalt::Stopped) => bus.tick(4),
            Err(other) => panic!("unexpected halt: {other:?}"),
        }
        let counter = u32::from_be_bytes([
            bus.ram[0x400],
            bus.ram[0x401],
            bus.ram[0x402],
            bus.ram[0x403],
        ]);
        if counter >= 3 {
            break;
        }
    }

    let counter = u32::from_be_bytes([
        bus.ram[0x400],
        bus.ram[0x401],
        bus.ram[0x402],
        bus.ram[0x403],
    ]);
    println!(
        "interrupts handled = {counter}, PC = {:#06X}",
        cpu.registers().pc
    );
    assert!(counter >= 3);
}
