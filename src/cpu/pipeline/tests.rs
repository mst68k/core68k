//! The cache, the pipe and the clock, against M68020UM sections 4 and 8.

extern crate std;
use std::format;
use std::vec::Vec;

use super::*;
use crate::bus::BusError;
use crate::cpu::{CpuConfig, CpuVariant, PrefetchModel};
use crate::test_support::FlatBus;

/// Memory that remembers its instruction fetches, with wait states and a
/// region where instructions cannot be fetched.
struct Watched {
    memory: FlatBus,
    waits: u32,
    fetches: Vec<u32>,
    no_code_from: u32,
}

impl Bus for Watched {
    fn read_u8(&mut self, address: u32) -> Result<u8, BusError> {
        self.memory.read_u8(address)
    }
    fn read_u16(&mut self, address: u32) -> Result<u16, BusError> {
        self.memory.read_u16(address)
    }
    fn read_u32(&mut self, address: u32) -> Result<u32, BusError> {
        self.memory.read_u32(address)
    }
    fn write_u8(&mut self, address: u32, value: u8) -> Result<(), BusError> {
        self.memory.write_u8(address, value)
    }
    fn write_u16(&mut self, address: u32, value: u16) -> Result<(), BusError> {
        self.memory.write_u16(address, value)
    }
    fn write_u32(&mut self, address: u32, value: u32) -> Result<(), BusError> {
        self.memory.write_u32(address, value)
    }
    fn read_u32_fc(&mut self, address: u32, fc: FunctionCode) -> Result<u32, BusError> {
        if fc.is_program() {
            self.fetches.push(address);
            if address >= self.no_code_from {
                return Err(BusError::bus(address));
            }
        }
        self.memory.read_u32(address)
    }
    fn wait_states(&mut self, _: u32, _: AccessSize, _: FunctionCode, _: bool) -> u32 {
        self.waits
    }
}

/// An exact 68020 about to run `words` at `pc`, with the pipe full and nothing
/// left over for the clock. With `cached`, its first 64 words are in the cache.
fn machine(pc: u32, words: &[u16], cached: bool) -> (Cpu, Watched) {
    let mut memory = FlatBus::new();
    for vector in 0..64 {
        memory.write_u32(vector * 4, 0x40C0).unwrap();
    }
    // Returns from here lead to $20402040 with SR $2040.
    for address in (0x3000..0x3010).step_by(2) {
        memory.write_u16(address, 0x2040).unwrap();
    }
    for (index, word) in words.iter().enumerate() {
        memory.write_u16(pc + 2 * index as u32, *word).unwrap();
    }
    memory.write_u16(0x2100, 0x2700).unwrap();
    let mut bus = Watched {
        memory,
        waits: 0,
        fetches: Vec::new(),
        no_code_from: u32::MAX,
    };
    let mut cpu = Cpu::new(CpuConfig {
        variant: CpuVariant::Mc68020,
        fpu: FpuVariant::Mc68881,
        prefetch_model: PrefetchModel::Exact,
    });
    let registers = cpu.registers_mut();
    registers.sr = crate::cpu::sr::StatusRegister::from_bits(0x2700);
    registers.pc = pc;
    registers.a = [
        0x2080, 0x2100, 0x2200, 0x2300, 0x2400, 0x2500, 0x2600, 0x3000,
    ];
    if words[0] == 0x4E77 {
        // The long that RTR pops is aligned from here.
        registers.a[7] = 0x3002;
    }
    if cached {
        cpu.control.cacr = ENABLE;
        // The code and everywhere that it goes.
        for base in [pc & !3, 0x2080, 0x40C0, 0x2040_2040] {
            for long in (base..base + 0x40).step_by(4) {
                let data = bus.memory.read_u32(long).unwrap();
                let fc = FunctionCode::SUPERVISOR_PROGRAM;
                cpu.pipeline.cache.put(long, fc, data);
            }
        }
    }
    cpu.refill_pipe(&mut bus);
    cpu.pipeline.activity = Activity::NONE;
    bus.fetches.clear();
    (cpu, bus)
}

const EXAMPLE: [u16; 4] = [
    0x22C4, // MOVE.L D4,(A1)+
    0xDA84, // ADD.L D4,D5
    0x2511, // MOVE.L (A1),-(A2)
    0xDC85, // ADD.L D5,D6
];

fn run_example(pc: u32, cached: bool, waits: u32) -> [u32; 4] {
    let (mut cpu, mut bus) = machine(pc, &EXAMPLE, cached);
    bus.waits = waits;
    [(); 4].map(|()| cpu.step(&mut bus).unwrap().cycles)
}

#[test]
fn the_manuals_worked_examples_take_the_time_it_gives() {
    // M68020UM table 8-1: from an odd word and from an even one with the cache
    // off, then from the cache without and with a wait state.
    assert_eq!(run_example(0x1002, false, 0), [6, 0, 9, 1]);
    assert_eq!(run_example(0x1000, false, 0), [4, 3, 6, 3]);
    assert_eq!(run_example(0x1000, true, 0), [4, 0, 7, 1]);
    assert_eq!(run_example(0x1002, true, 1), [5, 0, 8, 0]);
}

/// Instructions, with their cache case and worst case added up by hand from
/// M68020UM tables 8.2.1 to 8.2.18.
const ALONE: &[(&str, &[u16], u32, u32)] = &[
    ("MOVE.L D0,D1", &[0x2200], 2, 3),
    ("MOVE.L D0,(A1)", &[0x2280], 4, 5),
    ("MOVE.L D0,-(A1)", &[0x2300], 5, 6),
    ("MOVE.L D0,8(A1)", &[0x2340, 8], 5, 7),
    ("MOVE.L D0,($2000).L", &[0x23C0, 0, 0x2000], 6, 9),
    ("MOVE.L (A0),D1", &[0x2210], 6, 7),
    ("MOVE.L (A0),(A1)+", &[0x22D0], 7, 9),
    ("MOVE.L 8(A0),-(A1)", &[0x2328, 8], 8, 11),
    ("MOVE.L ($2000).L,D1", &[0x2239, 0, 0x2000], 6, 10),
    ("MOVE.W #1,(A1)", &[0x32BC, 1], 6, 8),
    ("MOVE.L #1,8(A1)", &[0x237C, 0, 1, 8], 9, 10),
    ("MOVE.L 4(A0,D0),D1", &[0x2230, 0x0004], 9, 11),
    ("MOVE.L D0,4(A1,D0)", &[0x2380, 0x0004], 7, 9),
    ("MOVE.L (4.W,A0,D0),D1", &[0x2230, 0x0120, 4], 9, 12),
    ("MOVE.L (4.W,A0),D1", &[0x2230, 0x0160, 4], 11, 15),
    ("MOVE.L ([A0],D0),D1", &[0x2230, 0x0115], 14, 16),
    (
        "MOVE.L ([4.W,A0],D0,4.W),(A1)",
        &[0x22B0, 0x0126, 4, 4],
        19,
        24,
    ),
    (
        "MOVE.L (A0),([4.W,A1],D0,4.W)",
        &[0x2390, 0x0126, 4, 4],
        18,
        22,
    ),
    ("MOVEM.L (A0),D0-D3", &[0x4CD0, 0x000F], 2 + 24, 3 + 25),
    ("MOVEM.L D0-D3,-(A0)", &[0x48E0, 0xF000], 2 + 16, 3 + 17),
    ("MOVEP.L D0,8(A0)", &[0x01C8, 8], 17, 17),
    ("MOVEP.W 8(A0),D0", &[0x0108, 8], 12, 12),
    ("MOVE (A0),CCR", &[0x44D0], 8, 9),
    ("MOVE (A1),SR", &[0x46D1], 12, 15),
    ("MOVEC VBR,D0", &[0x4E7A, 0x0801], 6, 7),
    ("MOVEC D0,VBR", &[0x4E7B, 0x0801], 12, 13),
    ("EXG D0,D1", &[0xC141], 2, 3),
    ("SWAP D0", &[0x4840], 4, 4),
    ("ADD.L (A0),D1", &[0xD290], 6, 7),
    ("ADD.L D1,(A0)", &[0xD390], 8, 10),
    ("ADD.L D1,(4.W,A0)", &[0xD3B0, 0x0160, 4], 13, 18),
    ("CMPA.L D0,A1", &[0xB3C0], 4, 4),
    ("MULU.W D0,D1", &[0xC2C0], 27, 28),
    ("MULU.L D7,D2:D1", &[0x4C07, 0x2401], 45, 47),
    ("DIVU.W D1,D1", &[0x82C1], 44, 44),
    ("DIVS.L #$10000,D4:D3", &[0x4C7C, 0x3C04, 1, 0], 96, 99),
    ("MOVEQ #1,D0", &[0x7001], 2, 3),
    ("ADDQ.L #1,(A0)", &[0x5290], 8, 10),
    ("ADDI.L #1,D0", &[0x0680, 0, 1], 6, 8),
    ("ANDI.W #1,(A0)+", &[0x0258, 1], 10, 13),
    ("CMPI.L #1,8(A0)", &[0x0CA8, 0, 1, 8], 9, 13),
    ("ABCD D0,D1", &[0xC300], 4, 5),
    ("ABCD -(A0),-(A1)", &[0xC308], 16, 17),
    ("ADDX.L D0,D1", &[0xD380], 2, 3),
    ("ADDX.L -(A0),-(A1)", &[0xD388], 12, 13),
    ("CMPM.L (A0)+,(A1)+", &[0xB388], 9, 10),
    ("PACK D0,D1,#1", &[0x8340, 1], 6, 7),
    ("UNPK -(A0),-(A1),#1", &[0x8388, 1], 13, 13),
    ("CLR.L D0", &[0x4280], 2, 3),
    ("CLR.L (A0)", &[0x4290], 6, 8),
    ("NEG.L (A0)", &[0x4490], 8, 10),
    ("NOT.L D0", &[0x4680], 2, 3),
    ("EXT.L D0", &[0x48C0], 4, 4),
    ("NBCD D0", &[0x4800], 6, 6),
    ("SEQ D0", &[0x57C0], 4, 4),
    ("SEQ (A0)", &[0x57D0], 8, 8),
    ("TAS D0", &[0x4AC0], 4, 4),
    ("TAS (A0)", &[0x4AD0], 14, 15),
    ("TST.L (A0)", &[0x4A90], 6, 7),
    ("LSL.L #1,D0", &[0xE388], 4, 4),
    ("LSR.L D1,D0", &[0xE2A8], 6, 6),
    ("ASL.L #1,D0", &[0xE380], 8, 8),
    ("ASR.L #1,D0", &[0xE280], 6, 6),
    ("ROL.L #1,D0", &[0xE398], 8, 8),
    ("ROXR.L #1,D0", &[0xE290], 12, 12),
    ("LSL (A0)", &[0xE3D0], 9, 10),
    ("ASL (A0)", &[0xE1D0], 10, 11),
    ("ROR (A0)", &[0xE6D0], 11, 11),
    ("BTST #1,D0", &[0x0800, 1], 4, 5),
    ("BTST #1,(A0)", &[0x0810, 1], 8, 9),
    ("BSET D1,(A0)", &[0x03D0], 8, 9),
    ("BFTST D0{0:8}", &[0xE8C0, 8], 6, 7),
    ("BFCLR ($6000).W{0:8}", &[0xECF8, 8, 0x6000], 20, 21),
    ("BFINS D0,(A0){4:0}", &[0xEFD0, 0x0100], 22, 24),
    ("BFFFO (A0){0:8},D1", &[0xEDD0, 0x1008], 26, 27),
    ("BRA", &[0x6010], 6, 9),
    ("BNE.S", &[0x6610], 6, 9),
    ("BEQ.S", &[0x6710], 4, 5),
    ("BEQ.W", &[0x6700, 0x10], 6, 7),
    ("BEQ.L", &[0x67FF, 0, 0x10], 6, 9),
    ("DBF D1", &[0x51C9, 0xFFFE], 6, 9),
    ("DBF D0", &[0x51C8, 0xFFFE], 10, 10),
    ("DBT D0", &[0x50C8, 0xFFFE], 6, 7),
    ("ORI #0,SR", &[0x007C, 0], 12, 15),
    ("ORI #0,CCR", &[0x003C, 0], 12, 15),
    ("BSR", &[0x6110], 7, 13),
    ("CAS.L D0,D1,(A0)", &[0x0ED0, 0x0040], 17, 19),
    ("CHK.L (A0),D0", &[0x4110], 12, 12),
    ("CHK2.L (A0),D0", &[0x04D0, 0x0800], 22, 22),
    ("JMP (A0)", &[0x4ED0], 6, 9),
    ("JMP ($2080).L", &[0x4EF9, 0, 0x2080], 6, 9),
    ("JSR 8(A0)", &[0x4EA8, 8], 9, 15),
    ("LEA 8(A0),A1", &[0x43E8, 8], 4, 6),
    ("LINK A0,#8", &[0x4E50, 8], 5, 7),
    ("LINK.L A0,#8", &[0x4808, 0, 8], 6, 10),
    ("NOP", &[0x4E71], 2, 3),
    ("PEA (A0)", &[0x4850], 7, 8),
    ("RTD #8", &[0x4E74, 8], 10, 12),
    ("RTS", &[0x4E75], 10, 12),
    ("RTR", &[0x4E77], 14, 15),
    ("RTE", &[0x4E73], 21, 24),
    ("UNLK A0", &[0x4E58], 6, 7),
    ("RESET", &[0x4E70], 518, 519),
    ("TRAP #0", &[0x4E40], 20, 27),
    ("ILLEGAL", &[0x4AFC], 20, 27),
    ("A-line", &[0xA000], 20, 27),
    ("TRAPV, clear", &[0x4E76], 4, 5),
    ("TRAPT", &[0x50FC], 25, 32),
    ("TRAPF.L", &[0x51FB, 0, 0], 8, 10),
];

#[test]
fn an_instruction_alone_takes_its_cache_case_from_the_cache() {
    let mut wrong = Vec::new();
    for (name, words, cached, _) in ALONE {
        let (mut cpu, mut bus) = machine(0x1000, words, true);
        cpu.registers_mut().d[1] = 1;
        let cycles = cpu.step(&mut bus).unwrap().cycles;
        if cycles != *cached {
            wrong.push(format!("{name}: {cycles}, not {cached}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Instructions that average more than their worst case here. In the pipe a
/// fetch that has the bus holds a read up for two clocks, and one that is no use
/// after a jump holds the refill up for three; the sums for these have one clock
/// for that, or none.
const OVER: [(&str, u32); 11] = [
    ("MOVE.L #1,8(A1)", 1),
    ("MOVE (A1),SR", 1),
    ("ROR (A0)", 1),
    ("BTST #1,(A0)", 1),
    ("CHK.L (A0),D0", 1),
    ("CHK2.L (A0),D0", 2),
    ("JMP ($2080).L", 2),
    ("RTD #8", 2),
    ("RTS", 1),
    ("RTR", 1),
    ("RTE", 1),
];

#[test]
fn an_instruction_alone_is_within_its_bounds_without_the_cache() {
    // The manual calls its times bounds. M68030UM 11.3.3 says that its worst
    // cases are the mean of those from an even word and from an odd one.
    let mut over = Vec::new();
    for (name, words, cached, worst) in ALONE {
        let [even, odd] = [0x1000, 0x1002].map(|pc| {
            let (mut cpu, mut bus) = machine(pc, words, false);
            cpu.registers_mut().d[1] = 1;
            cpu.step(&mut bus).unwrap().cycles
        });
        assert!(even.min(odd) >= *cached, "{name}: {even} and {odd}");
        let mean = (even + odd).div_ceil(2);
        if mean > *worst {
            over.push((*name, mean - worst));
        }
    }
    assert_eq!(over, OVER);
}

/// Run `count` instructions.
fn run(cpu: &mut Cpu, bus: &mut Watched, count: usize) {
    for _ in 0..count {
        cpu.step(bus).unwrap();
    }
}

#[test]
fn a_word_is_fetched_once_and_three_ahead() {
    let (mut cpu, mut bus) = machine(0x1000, &[0x4E71; 12], false);
    let ahead = [0x1004, 0x1008, 0x1008, 0x100C, 0x100C];
    for (count, last) in ahead.into_iter().enumerate() {
        cpu.step(&mut bus).unwrap();
        if count != 0 {
            assert_eq!(bus.fetches.last(), Some(&last), "after {}", count + 1);
        }
    }
    assert_eq!(bus.fetches, [0x1008, 0x100C]);
}

#[test]
fn code_changed_behind_the_pipe_runs_as_it_was() {
    // MOVE.W D0,(A0) over the word two further on, which the pipe has, then the
    // same over one that it has not.
    for (target, expected) in [(0x1004, 0), (0x1008, 1)] {
        let code = [0x3080, 0x4E71, 0x4E71, 0x4E71, 0x4E71];
        let (mut cpu, mut bus) = machine(0x1000, &code, false);
        cpu.registers_mut().d = [0x7201, 0, 0, 0, 0, 0, 0, 0]; // MOVEQ #1,D1
        cpu.registers_mut().a[0] = target;
        run(&mut cpu, &mut bus, 5);
        assert_eq!(cpu.registers().d[1], expected, "{target:X}");
    }
}

/// A loop at $1000 that counts `D1` up, with the cache on as `cacr` says, run
/// three times. Then its `ADDQ` is made to add 2, `change` is run at `address`,
/// and the loop once more. Returns what the last time round added.
fn run_loop(cacr: u32, address: u32, change: &[u16]) -> u32 {
    run_loop_on(CpuVariant::Mc68020, cacr, address, change)
}

/// [`run_loop`] on a 68020 or a 68EC020.
fn run_loop_on(variant: CpuVariant, cacr: u32, address: u32, change: &[u16]) -> u32 {
    let mut code = Vec::from([0x5281, 0x4E71, 0x4E71, 0x60F8]); // BRA $1000
    code.resize((address - 0x1000) as usize / 2, 0x4E71);
    code.extend_from_slice(change);
    let (mut cpu, mut bus) = machine(0x1000, &code, false);
    cpu.config.variant = variant;
    cpu.control.cacr = cacr;
    run(&mut cpu, &mut bus, 12);
    bus.memory.write_u16(0x1000, 0x5481).unwrap();
    cpu.registers_mut().pc = address;
    cpu.registers_mut().d[0] = CLEAR | cacr;
    cpu.registers_mut().d[2] = CLEAR_ENTRY | cacr;
    cpu.registers_mut().d[3] = 0x1100;
    while cpu.registers().pc < address + 2 * change.len() as u32 {
        cpu.step(&mut bus).unwrap();
    }
    let before = cpu.registers().d[1];
    cpu.registers_mut().pc = 0x1000;
    cpu.step(&mut bus).unwrap();
    cpu.registers().d[1] - before
}

#[test]
fn the_cache_keeps_changed_code_until_it_is_cleared() {
    let nop = [0x4E71];
    assert_eq!(run_loop(0, 0x1140, &nop), 2, "off");
    assert_eq!(run_loop(ENABLE, 0x1140, &nop), 1, "on");
    assert_eq!(
        run_loop(ENABLE | FREEZE, 0x1140, &nop),
        2,
        "frozen when empty"
    );
    let clear = [0x4E7B, 0x0002]; // MOVEC D0,CACR
    assert_eq!(run_loop(ENABLE, 0x1140, &clear), 2, "cleared");
    // MOVEC D3,CAAR and MOVEC D2,CACR: the index is A7-A2 alone.
    let clear_entry = [0x4E7B, 0x3802, 0x4E7B, 0x2002];
    assert_eq!(
        run_loop(ENABLE, 0x1140, &clear_entry),
        2,
        "its entry cleared"
    );
    // MOVEC D4,CACR with 0: a full cache that is off is not looked in.
    let turn_off = [0x4E7B, 0x4002];
    assert_eq!(run_loop(ENABLE, 0x1140, &turn_off), 2, "turned off");
    // NOPs at $1100, where the entry of $1000 goes too.
    assert_eq!(run_loop(ENABLE, 0x1100, &nop), 2, "its entry used again");
}

#[test]
fn a_68ec020_clears_its_cache_too() {
    let run = |change: &[u16]| run_loop_on(CpuVariant::Mc68EC020, ENABLE, 0x1140, change);
    assert_eq!(run(&[0x4E71]), 1, "kept");
    assert_eq!(run(&[0x4E7B, 0x0002]), 2, "cleared");
    assert_eq!(
        run(&[0x4E7B, 0x3802, 0x4E7B, 0x2002]),
        2,
        "its entry cleared"
    );
}

#[test]
fn turning_the_cache_off_keeps_its_contents() {
    let fc = FunctionCode::SUPERVISOR_PROGRAM;
    // MOVEC D0,CACR with 0, then 1.
    let code = [0x4E7B, 0x0002, 0x7001, 0x4E7B, 0x0002, 0x4E71];
    let (mut cpu, mut bus) = machine(0x1000, &code, false);
    cpu.pipeline.cache.put(0x2000, fc, 0x1234_5678);
    run(&mut cpu, &mut bus, 3);
    assert_eq!(cpu.control.cacr, ENABLE);
    assert_eq!(cpu.pipeline.cache.get(0x2000, fc), Some(0x1234_5678));
    // The user's program is another address space, its data the same one.
    assert_eq!(
        cpu.pipeline.cache.get(0x2000, FunctionCode::USER_PROGRAM),
        None
    );
    cpu.reset(&mut bus).unwrap();
    assert_eq!(cpu.pipeline.cache.get(0x2000, fc), None);
}

#[test]
fn a_bus_error_on_a_fetch_waits_until_the_word_is_used() {
    // BRA.S over a place where nothing can be fetched, and NOPs into it.
    for (second, faults) in [(0x60F0, false), (0x4E71, true)] {
        let (mut cpu, mut bus) = machine(0x1FF8, &[0x4E71, second, 0x4E71, 0x4E71], false);
        bus.memory.write_u16(0x1FEC, 0x4E71).unwrap();
        bus.no_code_from = 0x2000;
        for _ in 0..4 {
            cpu.step(&mut bus).unwrap();
        }
        assert!(bus.fetches.contains(&0x2000));
        assert_ne!(cpu.registers().pc, 0x40C0);
        if faults {
            cpu.step(&mut bus).unwrap();
            assert_eq!(cpu.registers().pc, 0x40C0);
            assert_eq!(cpu.fault.address, 0x2000);
            // A short frame, whose status word has the stage that faulted.
            let sp = cpu.registers().a[7];
            let format = bus.memory.read_u16(sp + 6).unwrap() >> 12;
            assert!(matches!(format, 0xA | 0xB), "{format:X}");
        }
    }
}

#[test]
fn a_host_that_moves_the_pc_gets_the_code_there() {
    let (mut cpu, mut bus) = machine(0x1000, &[0x7001; 8], false);
    cpu.step(&mut bus).unwrap();
    bus.memory.write_u16(0x3000, 0x7402).unwrap();
    cpu.registers_mut().pc = 0x3000;
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().d[2], 2);
    // And one that changes the code says so.
    bus.memory.write_u16(0x3002, 0x7603).unwrap();
    cpu.flush_instruction_cache();
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().d[3], 3);
}

#[test]
fn wait_states_and_misalignment_take_bus_time() {
    let time = |words: &[u16], address: u32, waits: u32| {
        let (mut cpu, mut bus) = machine(0x1000, words, true);
        cpu.registers_mut().a[0] = address;
        bus.waits = waits;
        cpu.step(&mut bus).unwrap().cycles
    };
    let load = [0x2210]; // MOVE.L (A0),D1
    assert_eq!(time(&load, 0x2080, 0), 6);
    assert_eq!(time(&load, 0x2080, 2), 8);
    assert_eq!(time(&load, 0x2082, 0), 9);
    assert_eq!(time(&load, 0x2082, 2), 13);
    let store = [0x2081]; // MOVE.L D1,(A0)
    assert_eq!(time(&store, 0x2080, 2), 6);
    assert_eq!(time(&store, 0x2083, 2), 11);
    let word = [0x3210]; // MOVE.W (A0),D1
    assert_eq!(time(&word, 0x2081, 0), 6);
    assert_eq!(time(&word, 0x2083, 0), 9);
}

#[test]
fn a_predecrement_write_leaves_the_processor_free_at_its_start() {
    // MOVE.L D4,-(A1), then ADD.L D4,D5 wholly under its write: the 68030's
    // tail for it (M68030UM 11.6.6) and the clock its writes are shorter by.
    let (mut cpu, mut bus) = machine(0x1000, &[0x2304, 0xDA84], true);
    let times = [(); 2].map(|()| cpu.step(&mut bus).unwrap().cycles);
    assert_eq!(times, [5, 0]);
}

#[test]
fn an_exception_fills_the_pipe_from_its_handler() {
    // With the cache off its time is the manual's worst case: both long words
    // of the refill follow the last write.
    for (code, worst) in [(0x4E40, 27), (0x4AFC, 27), (0x50FC, 32)] {
        let (mut cpu, mut bus) = machine(0x1000, &[code], false);
        // The three words from $40C2 are in two long words.
        for vector in 0..64 {
            bus.memory.write_u32(vector * 4, 0x40C2).unwrap();
        }
        assert_eq!(cpu.step(&mut bus).unwrap().cycles, worst, "{code:04X}");
        assert_eq!(bus.fetches, [0x40C0, 0x40C4], "{code:04X}");
    }
}

#[test]
fn an_exception_the_host_takes_has_no_time() {
    // An A-line word, and a CHK that has read its bound from (A0).
    for code in [0xA000, 0x4110] {
        let (mut cpu, mut bus) = machine(0x1000, &[code], true);
        cpu.registers_mut().d[0] = u32::MAX;
        let step = cpu.step_with(&mut bus, |_, _, _| true).unwrap();
        assert_eq!(step.cycles, 0, "{code:04X}");
    }
}

#[test]
fn the_processor_goes_on_while_a_68881_works() {
    let fadd = [0xF200, 0x0422]; // FADD.X FP1,FP0
    let code = [fadd[0], fadd[1], 0x7001, 0x7002, fadd[0], fadd[1]];
    let times = |fpu| {
        let (mut cpu, mut bus) = machine(0x1000, &code, true);
        cpu.config.fpu = fpu;
        [(); 4].map(|()| cpu.step(&mut bus).unwrap().cycles)
    };
    // MC68881UM 8.5.1: 51 clocks, the processor free after 17, and on the 68882
    // 56 that the next can begin 17 before the end of.
    assert_eq!(times(FpuVariant::Mc68881), [17, 2, 2, 51 - 21 + 17]);
    assert_eq!(times(FpuVariant::Mc68882), [17, 2, 2, 56 - 17 - 21 + 17]);
}

#[test]
fn every_opcode_does_the_same_in_both_models() {
    for extension in [0x0000u16, 0x1234, 0x0926, 0x8571, 0xA4F3] {
        for opcode in 0..=0xFFFFu16 {
            let code = [opcode, extension, 0x0102, 0x2040, 0x2080, 0x4E71];
            let [exact, fast] = [PrefetchModel::Exact, PrefetchModel::Fast].map(|model| {
                let (mut cpu, mut bus) = machine(0x1000, &code, false);
                cpu.config.prefetch_model = model;
                cpu.registers_mut().d = [4, 0x80, 2, 1, 0xFFFF, 0x7FFF_FFFF, 8, 3];
                let step = cpu.step(&mut bus);
                if model == PrefetchModel::Exact {
                    let cycles = step.map_or(1, |step| step.cycles);
                    assert!((1..2200).contains(&cycles), "{opcode:04X}: {cycles}");
                }
                let mut memory = FlatBus::new();
                core::mem::swap(&mut memory, &mut bus.memory);
                (*cpu.registers(), step.is_ok(), memory)
            });
            assert_eq!(exact.0, fast.0, "{opcode:04X} {extension:04X}");
            assert_eq!(exact.1, fast.1, "{opcode:04X} {extension:04X}");
            assert!(exact.2 == fast.2, "{opcode:04X} {extension:04X}: memory");
        }
    }
}
