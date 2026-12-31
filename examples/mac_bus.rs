//! Mac-style memory map integration example.
//!
//! Map: 0x000000-0x3FFFFF RAM, 0x400000-0x40FFFF ROM,
//! 0xE80000-0xE8000F VIA. Everything else raises a bus error, which the
//! program turns into a vector-2 exception.

use core68k::bus::{Bus, BusError, FunctionCode};
use core68k::cpu::{Cpu, CpuConfig, CpuHalt, CpuVariant, FpuVariant, PrefetchModel};

struct MacBus {
    ram: Vec<u8>,
    rom: Vec<u8>,
    via: [u8; 16],
    rtc_seconds: u8,
    rtc_minutes: u8,
    rtc_hours: u8,
    rtc_day: u8,
    rtc_month: u8,
    rtc_year: u8,
    rtc_weekday: u8,
    rtc_command: u8,
    ier: u8,
    t1_latch: u16,
    t1_counter: u16,
    t1_running: bool,
    t2_latch: u16,
    t2_counter: u16,
    t2_running: bool,
    rtc_data_line: bool,
    rtc_tick_level: bool,
    rtc_data_edges: u32,
    ifr: u8,
    rtc_shift: u8,
    rtc_bits: u8,
    rtc_last_read: u8,
    rtc_serial_in: u8,
    rtc_command_shift: u8,
    rtc_command_bits: u8,
    rtc_write_bits: u8,
    rtc_write_value: u8,
}

impl MacBus {
    fn new() -> Self {
        Self {
            ram: vec![0; 0x40_0000],
            rom: vec![0; 0x1_0000],
            via: [0; 16],
            rtc_seconds: 0,
            rtc_minutes: 0,
            rtc_hours: 0,
            rtc_day: 1,
            rtc_month: 1,
            rtc_year: 0,
            rtc_weekday: 0,
            rtc_command: 0,
            ier: 0,
            t1_latch: 0,
            t1_counter: 0,
            t1_running: false,
            t2_latch: 0,
            t2_counter: 0,
            t2_running: false,
            rtc_data_line: false,
            rtc_tick_level: false,
            rtc_data_edges: 0,
            ifr: 0,
            rtc_shift: 0,
            rtc_bits: 0,
            rtc_last_read: 0,
            rtc_serial_in: 0,
            rtc_command_shift: 0,
            rtc_command_bits: 0,
            rtc_write_bits: 0,
            rtc_write_value: 0,
        }
    }

    /// VIA Timer 1 underflows drive the RTC clock line.
    fn tick(&mut self, cycles: u32) {
        if self.t2_running {
            let mut remaining = cycles;
            while remaining > 0 {
                if u32::from(self.t2_counter) > remaining {
                    self.t2_counter -= remaining as u16;
                    remaining = 0;
                } else {
                    remaining -= u32::from(self.t2_counter);
                    if self.t2_latch == 0 {
                        self.t2_running = false;
                        break;
                    }
                    self.t2_counter = self.t2_latch;
                    // Timer 2 drives the RTC serial clock.
                    self.rtc_clock();
                    self.rtc_data_edges += 1;
                    self.ifr |= 0x20;
                }
            }
        }
        if !self.t1_running {
            return;
        }
        let mut remaining = cycles;
        while remaining > 0 {
            if u32::from(self.t1_counter) > remaining {
                self.t1_counter -= remaining as u16;
                remaining = 0;
            } else {
                remaining -= u32::from(self.t1_counter);
                if self.t1_latch == 0 {
                    self.t1_running = false;
                    break;
                }
                self.t1_counter = self.t1_latch;
                // The timer toggles the RTC clock; the calendar advances on
                // the rising edge only.
                self.rtc_tick_level = !self.rtc_tick_level;
                if self.rtc_tick_level {
                    self.rtc_seconds += 1;
                    self.ifr |= 0x01;
                }
                if self.rtc_seconds == 60 {
                    self.rtc_seconds = 0;
                    self.rtc_minutes += 1;
                    if self.rtc_minutes == 60 {
                        self.rtc_minutes = 0;
                        self.rtc_hours += 1;
                        if self.rtc_hours == 24 {
                            self.rtc_hours = 0;
                            self.rtc_day += 1;
                            self.rtc_weekday = (self.rtc_weekday + 1) % 7;
                            if self.rtc_day > 31 {
                                self.rtc_day = 1;
                                self.rtc_month += 1;
                                if self.rtc_month > 12 {
                                    self.rtc_month = 1;
                                    self.rtc_year += 1;
                                }
                            }
                        }
                    }
                }
                self.ifr |= 0x40; // Timer 1 interrupt
            }
        }
    }

    /// Shift an RTC command over the VIA port-B clock/data lines.
    fn send_rtc_command(&mut self, command: u8) {
        for bit in (0..8).rev() {
            let data = ((command >> bit) & 1) << 1;
            self.write_byte(0xE8_0000, data).unwrap(); // clock low
            self.write_byte(0xE8_0000, data | 1).unwrap(); // rising edge
        }
    }

    fn rtc_clock(&mut self) {
        // One CB1 clock pulse; the shift register acts on the rising edge.
        self.rtc_data_line = !self.rtc_data_line;
        if self.rtc_data_line {
            self.shift_edge();
        }
    }

    fn shift_edge(&mut self) {
        // ACR bits 4-2 = 010 selects shift-in under an external (CB1) clock.
        if (self.via[11] >> 2) & 7 != 2 || self.rtc_bits == 0 {
            return;
        }
        let bit = (self.rtc_shift >> 7) & 1;
        self.rtc_shift <<= 1;
        self.rtc_bits -= 1;
        self.rtc_serial_in = (self.rtc_serial_in << 1) | bit;
    }

    fn via_irq(&self) -> bool {
        self.ifr & self.ier != 0
    }

    fn set_rtc_register(&mut self, index: u8, value: u8) {
        match index & 7 {
            0 => self.rtc_seconds = value % 60,
            1 => self.rtc_minutes = value % 60,
            2 => self.rtc_hours = value % 24,
            3 => self.rtc_day = value % 32,
            4 => self.rtc_month = value % 13,
            5 => self.rtc_year = value,
            6 => self.rtc_weekday = value % 7,
            _ => self.ier = value,
        }
    }

    fn rtc_register(&self, index: u8) -> u8 {
        match index & 7 {
            0 => self.rtc_seconds,
            1 => self.rtc_minutes,
            2 => self.rtc_hours,
            3 => self.rtc_day,
            4 => self.rtc_month,
            5 => self.rtc_year,
            6 => self.rtc_weekday,
            _ => self.ier,
        }
    }

    fn byte(&mut self, address: u32) -> Result<u8, BusError> {
        self.tick(4);
        let address = address & 0x00FF_FFFF;
        match address {
            0x00_0000..=0x3F_FFFF => Ok(self.ram[address as usize]),
            0x40_0000..=0x40_FFFF => Ok(self.rom[(address - 0x40_0000) as usize]),
            0xE8_0000..=0xE8_000F => {
                let register = (address - 0xE8_0000) as usize;
                if register == 0x0A {
                    // VIA shift register: the byte assembled from the RTC
                    // data line by Timer 2 clock edges.
                    Ok(self.rtc_serial_in)
                } else if register == 0 {
                    // Port B bit 1 is the RTC data line (an input).
                    Ok((self.via[0] & !0x02) | (u8::from(self.rtc_data_line) << 1))
                } else if register == 13 {
                    let value = self.ifr;
                    self.ifr = 0;
                    Ok(value)
                } else if register == 14 {
                    Ok(self.ier)
                } else {
                    Ok(self.via[register])
                }
            }
            _ => Err(BusError::bus(address)),
        }
    }

    fn write_byte(&mut self, address: u32, value: u8) -> Result<(), BusError> {
        self.tick(4);
        let address = address & 0x00FF_FFFF;
        match address {
            0x00_0000..=0x3F_FFFF => self.ram[address as usize] = value,
            0xE8_0000..=0xE8_000F => {
                let register = (address - 0xE8_0000) as usize;
                if register == 0x0A {
                    // VIA shift register: bit 7 selects a write, otherwise a
                    // read command. Data is shifted one bit per access.
                    if self.rtc_write_bits > 0 {
                        self.rtc_write_value = (self.rtc_write_value << 1) | (value & 1);
                        self.rtc_write_bits -= 1;
                        if self.rtc_write_bits == 0 {
                            let index = self.rtc_command & 7;
                            let written = self.rtc_write_value;
                            self.set_rtc_register(index, written);
                        }
                    } else if value & 0x80 != 0 {
                        self.rtc_command = value & 0x7F;
                        self.rtc_write_bits = 8;
                        self.rtc_write_value = 0;
                    } else {
                        self.rtc_command = value;
                        self.rtc_shift = self.rtc_register(value & 7);
                        self.rtc_bits = 8;
                        self.rtc_last_read = self.rtc_shift;
                        self.rtc_serial_in = 0;
                    }
                } else {
                    match register {
                        0 => {
                            let previous = self.via[0];
                            self.via[0] = value;
                            if previous & 1 == 0 && value & 1 != 0 {
                                // Rising clock edge: shift the data bit in.
                                self.rtc_command_shift =
                                    (self.rtc_command_shift << 1) | ((value >> 1) & 1);
                                self.rtc_command_bits += 1;
                                if self.rtc_command_bits == 8 {
                                    let command = self.rtc_command_shift;
                                    self.rtc_command_bits = 0;
                                    if command & 0x80 == 0 {
                                        self.rtc_shift = self.rtc_register(command & 7);
                                        self.rtc_bits = 8;
                                        self.rtc_last_read = self.rtc_shift;
                                        self.rtc_serial_in = 0;
                                    }
                                }
                            }
                        }
                        8 => self.t2_latch = (self.t2_latch & 0xFF00) | u16::from(value),
                        9 => {
                            self.t2_counter = self.t2_latch;
                            self.t2_running = true;
                        }
                        13 => {
                            self.ifr &= !value;
                        }
                        14 => {
                            if value & 0x80 != 0 {
                                self.ier |= value & 0x7F;
                            } else {
                                self.ier &= !(value & 0x7F);
                            }
                        }
                        6 => self.t1_latch = (self.t1_latch & 0xFF00) | u16::from(value),
                        7 => self.t1_latch = (self.t1_latch & 0x00FF) | (u16::from(value) << 8),
                        5 => {
                            self.t1_counter = self.t1_latch;
                            self.t1_running = true;
                        }
                        _ => self.via[register] = value,
                    }
                }
            }
            _ => return Err(BusError::bus(address)),
        }
        Ok(())
    }
}

impl Bus for MacBus {
    fn read_u8(&mut self, address: u32) -> Result<u8, BusError> {
        self.byte(address)
    }
    fn read_u16(&mut self, address: u32) -> Result<u16, BusError> {
        let high = self.byte(address)?;
        let low = self.byte(address.wrapping_add(1))?;
        Ok(u16::from(high) << 8 | u16::from(low))
    }
    fn read_u32(&mut self, address: u32) -> Result<u32, BusError> {
        let high = self.read_u16(address)?;
        let low = self.read_u16(address.wrapping_add(2))?;
        Ok(u32::from(high) << 16 | u32::from(low))
    }
    fn write_u8(&mut self, address: u32, value: u8) -> Result<(), BusError> {
        self.write_byte(address, value)
    }
    fn write_u16(&mut self, address: u32, value: u16) -> Result<(), BusError> {
        self.write_byte(address, (value >> 8) as u8)?;
        self.write_byte(address.wrapping_add(1), value as u8)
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
}

fn main() {
    let mut bus = MacBus::new();
    let mut cpu = Cpu::new(CpuConfig {
        variant: CpuVariant::Mc68000,
        fpu: FpuVariant::None,
        prefetch_model: PrefetchModel::Fast,
    });
    cpu.registers_mut().a[7] = 0x800;
    cpu.registers_mut().pc = 0x100;

    // ROM contents and the bus-error handler vector.
    bus.rom[0..2].copy_from_slice(&0xBEEFu16.to_be_bytes());
    bus.ram[0x0008..0x000C].copy_from_slice(&0x0000_1000u32.to_be_bytes());

    let program: &[(u32, &[u16])] = &[
        (0x100, &[0x7042]),                 // MOVEQ #$42,D0
        (0x102, &[0x13C0, 0x00E8, 0x0000]), // MOVE.B D0,$E80000
        (0x108, &[0x1239, 0x00E8, 0x0000]), // MOVE.B $E80000,D1
        (0x10E, &[0x3439, 0x0040, 0x0000]), // MOVE.W $400000,D2
        (0x114, &[0x3639, 0x0050, 0x0000]), // MOVE.W $500000,D3 (unmapped)
        (0x11A, &[0x4E71]),                 // NOP
        (0x1000, &[0x7801]),                // handler: MOVEQ #1,D4
    ];
    for (address, words) in program {
        for (index, word) in words.iter().enumerate() {
            bus.write_u16(address + 2 * index as u32, *word).unwrap();
        }
    }

    for _ in 0..100 {
        cpu.step(&mut bus).expect("no halt");
        if cpu.registers().pc == 0x1000 {
            cpu.step(&mut bus).expect("handler");
            break;
        }
    }

    println!(
        "D1 (VIA) = {:#04X}, D2 (ROM) = {:#06X}, D4 (handler) = {}, PC = {:#06X}",
        cpu.registers().d[1],
        cpu.registers().d[2],
        cpu.registers().d[4],
        cpu.registers().pc
    );
    assert_eq!(cpu.registers().d[1], 0x40); // PB1 is the RTC input
    assert_eq!(cpu.registers().d[2], 0xBEEF);
    assert_eq!(cpu.registers().d[4], 1);
    assert_eq!(cpu.registers().pc, 0x1002);

    // Second phase: let the RTC tick and spin until the seconds register moves.
    // Second phase: the VIA timer drives the RTC interrupt line, and the
    // program waits in STOP until the handler runs.
    bus.ram[0x64..0x68].copy_from_slice(&0x0000_1000u32.to_be_bytes());
    let rtc_program: &[(u32, &[u16])] = &[
        (0x200, &[0x13FC, 0x0008, 0x00E8, 0x0006]), // MOVE.B #$08,$E80006
        (0x208, &[0x13FC, 0x0000, 0x00E8, 0x0007]), // MOVE.B #$00,$E80007
        (0x210, &[0x13FC, 0x0000, 0x00E8, 0x0005]), // MOVE.B #$00,$E80005 (start)
        (0x218, &[0x13FC, 0x0081, 0x00E8, 0x000E]), // MOVE.B #$81,$E8000E
        (0x220, &[0x4E72, 0x2000]),                 // STOP #$2000
        (0x1000, &[0x7001]),                        // handler: MOVEQ #1,D0
    ];
    for (address, words) in rtc_program {
        for (index, word) in words.iter().enumerate() {
            bus.write_u16(address + 2 * index as u32, *word).unwrap();
        }
    }
    cpu.registers_mut().pc = 0x200;
    cpu.registers_mut().a[7] = 0x700;
    let mut interrupted = false;
    for _ in 0..10_000 {
        if bus.via_irq() {
            cpu.request_interrupt(1);
        }
        match cpu.step(&mut bus) {
            Ok(info) => {
                if info.pc_after == 0x1000 {
                    cpu.step(&mut bus).expect("handler");
                    interrupted = true;
                    break;
                }
            }
            Err(CpuHalt::Stopped) => bus.tick(4),
            Err(other) => panic!("unexpected halt: {other:?}"),
        }
    }
    println!(
        "RTC IRQ handled = {}, D0 = {}, seconds = {}, minutes = {}",
        interrupted,
        cpu.registers().d[0],
        bus.rtc_seconds,
        bus.rtc_minutes
    );
    assert!(interrupted);
    assert_eq!(cpu.registers().d[0], 1);
    assert!(bus.rtc_seconds > 0 || bus.rtc_minutes > 0);

    // Stop the clock so the write/read-back check is deterministic.
    bus.t1_running = false;

    // Serial write of minutes = 42, then read it back.
    bus.write_u8(0xE8_000A, 0x81).unwrap();
    for bit in (0..8).rev() {
        bus.write_u8(0xE8_000A, (42u8 >> bit) & 1).unwrap();
    }
    assert_eq!(bus.rtc_minutes, 42);
    bus.send_rtc_command(1);
    bus.via[11] = 0x08;
    for _ in 0..16 {
        bus.rtc_clock();
    }
    let minutes = bus.rtc_serial_in;
    println!("RTC minutes written/read = {minutes}");
    assert_eq!(minutes, 42);

    // Read every RTC register back over the serial shift path.
    for register in [0u8, 1, 2, 3, 4, 5, 6, 7] {
        bus.send_rtc_command(register);
        bus.via[11] = 0x08;
        let expected = bus.rtc_last_read;
        for _ in 0..16 {
            bus.rtc_clock();
        }
        let byte = bus.rtc_serial_in;
        println!("RTC register {register} = {byte}");
        assert_eq!(byte, expected);
    }

    // Third phase: VIA Timer 2 toggles the RTC data line while the CPU runs.
    let timer_program: &[(u32, &[u16])] = &[
        (0x300, &[0x13FC, 0x0008, 0x00E8, 0x000B]), // MOVE.B #$08,$E8000B (ACR)
        (0x308, &[0x13FC, 0x0020, 0x00E8, 0x0008]), // MOVE.B #$20,$E80008
        (0x310, &[0x13FC, 0x0000, 0x00E8, 0x0009]), // MOVE.B #$00,$E80009
        (0x318, &[0x13FC, 0x0000, 0x00E8, 0x000A]), // MOVE.B #0,$E8000A
        (0x320, &[0x7A64]),                         // MOVEQ #100,D5
        (0x322, &[0x51CD, 0xFFFE]),                 // DBF D5,*
        (0x326, &[0x1439, 0x00E8, 0x000A]),         // MOVE.B $E8000A,D2
        (0x32C, &[0x4E71]),                         // NOP
    ];
    for (address, words) in timer_program {
        for (index, word) in words.iter().enumerate() {
            bus.write_u16(address + 2 * index as u32, *word).unwrap();
        }
    }
    cpu.registers_mut().pc = 0x300;
    cpu.registers_mut().a[7] = 0x700;
    for _ in 0..1000 {
        cpu.step(&mut bus).expect("no halt");
        if cpu.registers().pc >= 0x32C {
            break;
        }
    }
    println!(
        "RTC data-line edges = {}, serial byte = {}, latched = {}",
        bus.rtc_data_edges,
        cpu.registers().d[2] & 0xFF,
        bus.rtc_last_read
    );
    assert!(bus.rtc_data_edges >= 8);
    bus.t2_running = false;
    let port_b = bus.read_u8(0xE8_0000).unwrap();
    println!(
        "RTC data line = {}, VIA PB1 = {}",
        bus.rtc_data_line,
        (port_b >> 1) & 1
    );
    assert_eq!((port_b >> 1) & 1, u8::from(bus.rtc_data_line));
    assert_eq!(cpu.registers().d[2] & 0xFF, u32::from(bus.rtc_last_read));

    // Calendar rollover at the end of year 99.
    bus.rtc_seconds = 59;
    bus.rtc_minutes = 59;
    bus.rtc_hours = 23;
    bus.rtc_day = 31;
    bus.rtc_month = 12;
    bus.rtc_year = 99;
    bus.t1_latch = 1;
    bus.t1_counter = 1;
    bus.t1_running = true;
    bus.rtc_tick_level = false;
    bus.tick(1);
    println!(
        "calendar rollover = {:02}/{:02}/{:02} {:02}:{:02}:{:02}",
        bus.rtc_year, bus.rtc_month, bus.rtc_day, bus.rtc_hours, bus.rtc_minutes, bus.rtc_seconds
    );
    assert_eq!(
        (
            bus.rtc_year,
            bus.rtc_month,
            bus.rtc_day,
            bus.rtc_hours,
            bus.rtc_minutes,
            bus.rtc_seconds
        ),
        (100, 1, 1, 0, 0, 0)
    );
}
