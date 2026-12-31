//! Privilege, stack pointers, tracing, exception frames and the differences
//! between the processors, checked against the *MC68020 User's Manual* (section
//! 6) and the *M68000 Family Programmer's Reference Manual* (appendix B).

use super::*;
use crate::test_support::FlatBus;

const ALL: [CpuVariant; 3] = [
    CpuVariant::Mc68000,
    CpuVariant::Mc68010,
    CpuVariant::Mc68020,
];

/// Each vector `n` leads to `$4000 + n * $10`.
fn handler(vector: u32) -> u32 {
    0x4000 + vector * 0x10
}

/// A CPU about to run `words` at `$100`, with SR `sr` and the active stack at
/// `$2000`.
fn setup(variant: CpuVariant, sr: u16, words: &[u16]) -> (Cpu, FlatBus) {
    let mut bus = FlatBus::new();
    for vector in 0..64 {
        bus.write_u32(vector * 4, handler(vector)).unwrap();
        bus.write_u16(handler(vector), 0x4E71).unwrap();
    }
    for (i, word) in words.iter().enumerate() {
        bus.write_u16(0x100 + i as u32 * 2, *word).unwrap();
    }
    let mut cpu = Cpu::new(CpuConfig {
        variant,
        fpu: FpuVariant::None,
        prefetch_model: PrefetchModel::Fast,
    });
    let registers = cpu.registers_mut();
    registers.set_sr(StatusRegister::from_bits(sr));
    registers.pc = 0x100;
    registers.usp = 0x1800;
    registers.isp = 0x2800;
    registers.msp = 0x3000;
    registers.a[7] = 0x2000;
    (cpu, bus)
}

fn words(bus: &mut FlatBus, address: u32, count: u32) -> Vec<u16> {
    (0..count)
        .map(|i| bus.read_u16(address + i * 2).unwrap())
        .collect()
}

extern crate std;
use std::format;
use std::vec::Vec;

/// Run one instruction and return the vector it took, if any.
fn vector_taken(variant: CpuVariant, sr: u16, instruction: &[u16]) -> Option<u32> {
    let (mut cpu, mut bus) = setup(variant, sr, instruction);
    cpu.step(&mut bus).unwrap();
    (0..64).find(|&vector| cpu.registers().pc == handler(vector))
}

#[test]
fn the_three_stack_pointers() {
    let (mut cpu, mut bus) = setup(
        CpuVariant::Mc68020,
        0x2700,
        &[
            0x4E7A, 0x0803, // MOVEC MSP,D0
            0x4E7A, 0x1804, // MOVEC ISP,D1
            0x46FC, 0x3700, // MOVE #$3700,SR: master state
            0x4E7A, 0x2803, // MOVEC MSP,D2
            0x4E7A, 0x3804, // MOVEC ISP,D3
            0x4E7B, 0xF804, // MOVEC A7,ISP
            0x46FC, 0x0700, // MOVE #$0700,SR: user state
        ],
    );
    for _ in 0..2 {
        cpu.step(&mut bus).unwrap();
    }
    assert_eq!(cpu.registers().d[..2], [0x3000, 0x2000]);
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().a[7], 0x3000);
    cpu.registers_mut().a[7] = 0x2FF0;
    for _ in 0..4 {
        cpu.step(&mut bus).unwrap();
    }
    let registers = cpu.registers();
    assert_eq!(registers.d[2..4], [0x2FF0, 0x2000]);
    assert_eq!(registers.a[7], 0x1800);
    assert_eq!((registers.isp, registers.msp), (0x2FF0, 0x2FF0));
}

#[test]
fn only_the_68020_has_the_m_and_t0_bits() {
    for variant in ALL {
        let expected = if variant == CpuVariant::Mc68020 {
            0xF71F
        } else {
            0xA71F
        };
        for words in [[0x46FC, 0xFFFF], [0x007C, 0xFFFF], [0x4E72, 0xFFFF]] {
            let (mut cpu, mut bus) = setup(variant, 0x2700, &words);
            cpu.step(&mut bus).unwrap();
            assert_eq!(cpu.registers().sr.bits(), expected, "{variant:?}");
        }
    }
}

#[test]
fn control_registers_each_processor_has() {
    for (control, has_68010) in [
        (0x000u16, true),
        (0x001, true),
        (0x002, false),
        (0x800, true),
        (0x801, true),
        (0x802, false),
        (0x803, false),
        (0x804, false),
    ] {
        for opcode in [0x4E7A, 0x4E7B] {
            let run = |variant| vector_taken(variant, 0x2700, &[opcode, control]);
            assert_eq!(run(CpuVariant::Mc68000), Some(4));
            assert_eq!(run(CpuVariant::Mc68010).is_none(), has_68010);
            assert_eq!(run(CpuVariant::Mc68020), None);
        }
    }
    // Not a 68020 register.
    let run = |control| vector_taken(CpuVariant::Mc68020, 0x2700, &[0x4E7A, control]);
    assert_eq!(run(0x003), Some(4));
    assert_eq!(run(0x805), Some(4));
}

#[test]
fn function_code_registers_hold_three_bits() {
    let words = [
        0x4E7B, 0x0000, 0x4E7A, 0x1000, 0x4E7B, 0x0002, 0x4E7A, 0x2002,
    ];
    let (mut cpu, mut bus) = setup(CpuVariant::Mc68020, 0x2700, &words);
    cpu.registers_mut().d[0] = 0xFFFF_FFFF;
    for _ in 0..4 {
        cpu.step(&mut bus).unwrap();
    }
    assert_eq!(cpu.registers().d[1], 7);
    assert_eq!(cpu.registers().d[2], 3); // CACR: the clear bits read as zero
}

#[test]
fn an_ec_processor_has_the_cache_control_bits_of_the_full_one() {
    for (variant, expected) in [
        (CpuVariant::Mc68020, 0x0000_0003),
        (CpuVariant::Mc68EC020, 0x0000_0003),
        (CpuVariant::Mc68030, 0x0000_3313),
        (CpuVariant::Mc68EC030, 0x0000_3313),
        (CpuVariant::Mc68040, 0x8000_8000),
        (CpuVariant::Mc68EC040, 0x8000_8000),
    ] {
        // MOVEC D0,CACR and MOVEC CACR,D2
        let words = [0x4E7B, 0x0002, 0x4E7A, 0x2002];
        let (mut cpu, mut bus) = setup(variant, 0x2700, &words);
        cpu.registers_mut().d[0] = 0xFFFF_FFFF;
        cpu.step(&mut bus).unwrap();
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().d[2], expected, "{variant:?}");
    }
}

#[test]
fn which_processor_has_which_instruction() {
    use CpuVariant::{Mc68000, Mc68010, Mc68020};
    let cases: [(&[u16], [bool; 3]); 8] = [
        (&[0xE9C0, 0x0008], [false, false, true]), // BFEXTU D0{0:8},D0
        (&[0x4E74, 0x0000], [false, true, true]),  // RTD #0
        (&[0x42C0], [false, true, true]),          // MOVE CCR,D0
        (&[0x42FA, 0x0000], [false, false, false]), // MOVE CCR,(d16,PC)
        (&[0x51FA, 0x0000], [false, false, true]), // TRAPF.W
        (&[0x51FB, 0x0000, 0x0000], [false, false, true]), // TRAPF.L
        (&[0x0E3A, 0x0000, 0x0000], [false, false, false]), // MOVES.B (d16,PC)
        (&[0x4848], [false, false, false]),        // BKPT with nothing to answer
    ];
    for (words, has) in cases {
        for (variant, has) in [Mc68000, Mc68010, Mc68020].into_iter().zip(has) {
            let vector = vector_taken(variant, 0x2700, words);
            assert_eq!(vector, (!has).then_some(4), "{:04X} {variant:?}", words[0]);
        }
    }
}

/// A bus that answers breakpoints.
struct Breakpoints {
    memory: FlatBus,
    answer: u16,
    asked: Vec<u8>,
}

impl Bus for Breakpoints {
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
    fn breakpoint_ack(&mut self, number: u8) -> Option<u16> {
        self.asked.push(number);
        Some(self.answer)
    }
}

#[test]
fn a_breakpoint_runs_what_the_bus_answers() {
    // BKPT #5 with a word after it. What the bus has in its place, and where
    // the 68020 goes on: past the word if that instruction uses it.
    let cases = [
        (0x7007, Some(0x102)), // MOVEQ #7,D0
        (0x303C, Some(0x104)), // MOVE.W #imm,D0
        (0x4AFC, None),        // ILLEGAL
        (0x484D, None),        // the same BKPT again
    ];
    for variant in ALL {
        for (answer, next) in cases {
            let (mut cpu, memory) = setup(variant, 0x2700, &[0x484D, 7]);
            let mut bus = Breakpoints {
                memory,
                answer,
                asked: Vec::new(),
            };
            cpu.registers_mut().d[0] = 0;
            let handler = bus.memory.read_u32(4 * 4).unwrap();
            cpu.step(&mut bus).unwrap();
            let name = format!("{answer:04X} on {variant:?}");
            match variant {
                CpuVariant::Mc68000 => assert!(bus.asked.is_empty(), "{name}"),
                _ => assert_eq!(bus.asked, [5], "{name}"),
            }
            match next.filter(|_| variant == CpuVariant::Mc68020) {
                Some(next) => {
                    assert_eq!(cpu.registers().pc, next, "{name}");
                    assert_eq!(cpu.registers().d[0], 7, "{name}");
                }
                None => {
                    assert_eq!(cpu.registers().pc, handler, "{name}");
                    let sp = cpu.registers().a[7];
                    assert_eq!(bus.memory.read_u32(sp + 2).unwrap(), 0x100, "{name}");
                }
            }
        }
    }
}

#[test]
fn move_from_sr_is_privileged_from_the_68010() {
    for (variant, expected) in ALL.into_iter().zip([None, Some(8), Some(8)]) {
        assert_eq!(vector_taken(variant, 0, &[0x40C0]), expected);
    }
}

/// Run one instruction that takes `vector` on the 68020 and return its frame.
fn frame_of(words_at_pc: &[u16], count: u32) -> Vec<u16> {
    let (mut cpu, mut bus) = setup(CpuVariant::Mc68020, 0x2702, words_at_pc);
    cpu.registers_mut().d[1] = 0xFFFF;
    cpu.step(&mut bus).unwrap();
    let sp = cpu.registers().a[7];
    assert_eq!(sp, 0x2000 - count * 2);
    words(&mut bus, sp, count)
}

#[test]
fn frames_that_point_past_the_instruction() {
    // SR, PC of the next instruction, format and vector, this instruction.
    let expect = |sr, next, vector: u16| [sr, 0, next, 0x2000 | vector << 2, 0, 0x100];
    // DIVU and CHK change the flags first.
    assert_eq!(frame_of(&[0x82C0], 6)[1..], expect(0, 0x102, 5)[1..]); // DIVU D0,D1
    assert_eq!(frame_of(&[0x4E76], 6), expect(0x2702, 0x102, 7)); // TRAPV
    assert_eq!(frame_of(&[0x50FB, 0, 0], 6), expect(0x2702, 0x106, 7)); // TRAPT.L
    let chk = frame_of(&[0x43BC, 0x0001], 6); // CHK #1,D1 with D1 < 0
    assert_eq!(chk[1..], expect(0, 0x104, 6)[1..]);
}

#[test]
fn frames_of_four_words() {
    assert_eq!(frame_of(&[0x4E41], 4), [0x2702, 0, 0x102, 33 << 2]); // TRAP #1
    assert_eq!(frame_of(&[0x4AFC], 4), [0x2702, 0, 0x100, 4 << 2]); // ILLEGAL
    assert_eq!(frame_of(&[0xA000], 4), [0x2702, 0, 0x100, 10 << 2]);
    assert_eq!(frame_of(&[0xF200, 0], 4), [0x2702, 0, 0x100, 11 << 2]);
}

#[test]
fn divide_by_zero_stacks_the_next_instruction_after_the_68000() {
    for variant in ALL {
        let (mut cpu, mut bus) = setup(variant, 0x2700, &[0x82FC, 0x0000]); // DIVU #0,D1
        cpu.step(&mut bus).unwrap();
        let sp = cpu.registers().a[7];
        let expected = if variant == CpuVariant::Mc68000 {
            0x100
        } else {
            0x104
        };
        assert_eq!(bus.read_u32(sp + 2).unwrap(), expected, "{variant:?}");
    }
}

#[test]
fn the_68010_stacks_a_format_word_and_uses_the_vbr() {
    let (mut cpu, mut bus) = setup(CpuVariant::Mc68010, 0x2700, &[0x4E7B, 0x0801, 0x4E41]);
    cpu.registers_mut().d[0] = 0x6000;
    bus.write_u32(0x6000 + 33 * 4, 0x7000).unwrap();
    bus.write_u16(0x7000, 0x4E73).unwrap(); // RTE
    cpu.step(&mut bus).unwrap(); // MOVEC D0,VBR
    cpu.step(&mut bus).unwrap(); // TRAP #1
    assert_eq!(cpu.registers().pc, 0x7000);
    assert_eq!(cpu.registers().a[7], 0x1FF8);
    assert_eq!(words(&mut bus, 0x1FF8, 4), [0x2700, 0, 0x106, 33 << 2]);
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().pc, 0x106);
    assert_eq!(cpu.registers().a[7], 0x2000);
}

#[test]
fn an_interrupt_in_master_state_moves_to_the_interrupt_stack() {
    let (mut cpu, mut bus) = setup(CpuVariant::Mc68020, 0x3000, &[0x4E71]);
    bus.write_u16(handler(26), 0x4E73).unwrap(); // RTE
    cpu.request_interrupt(2);
    cpu.step(&mut bus).unwrap();
    let registers = cpu.registers();
    assert_eq!(registers.sr.bits(), 0x2200);
    assert_eq!((registers.a[7], registers.msp), (0x27F8, 0x1FF8));
    assert_eq!(words(&mut bus, 0x1FF8, 4), [0x3000, 0, 0x100, 26 << 2]);
    let throwaway = [0x3000, 0, 0x100, 0x1000 | 26 << 2];
    assert_eq!(words(&mut bus, 0x27F8, 4), throwaway);
    // RTE unwinds both.
    cpu.step(&mut bus).unwrap();
    let registers = cpu.registers();
    assert_eq!((registers.pc, registers.sr.bits()), (0x100, 0x3000));
    assert_eq!((registers.a[7], registers.isp), (0x2000, 0x2800));
}

#[test]
fn rte_drops_the_whole_frame() {
    for (format, size) in [(0u16, 8u32), (2, 12), (9, 20), (10, 32), (11, 92)] {
        let (mut cpu, mut bus) = setup(CpuVariant::Mc68020, 0x2700, &[0x4E73]);
        for (i, word) in [0x2004, 0, 0x300, format << 12].into_iter().enumerate() {
            bus.write_u16(0x2000 + i as u32 * 2, word).unwrap();
        }
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().a[7], 0x2000 + size, "format {format}");
        assert_eq!(cpu.registers().pc, 0x300);
        assert_eq!(cpu.registers().sr.bits(), 0x2004);
    }
}

#[test]
fn rte_takes_a_format_error_for_a_frame_it_does_not_know() {
    let formats = |variant, known: &[u16]| {
        for format in 0..16u16 {
            let (mut cpu, mut bus) = setup(variant, 0x2700, &[0x4E73]);
            bus.write_u16(0x2000, 0x2700).unwrap();
            bus.write_u16(0x2004, 0x300).unwrap();
            bus.write_u16(0x2006, format << 12).unwrap();
            bus.write_u16(0x200E, 0x8000).unwrap(); // after a throwaway frame
            cpu.step(&mut bus).unwrap();
            let known = known.contains(&format);
            let pc = if known { 0x300 } else { handler(14) };
            assert_eq!(cpu.registers().pc, pc, "{variant:?} format {format}");
        }
    };
    formats(CpuVariant::Mc68010, &[0, 8]);
    formats(CpuVariant::Mc68020, &[0, 2, 9, 10, 11]);
}

#[test]
fn a_stack_of_throwaway_frames_ends() {
    let (mut cpu, mut bus) = setup(CpuVariant::Mc68020, 0x2700, &[0x4E73]);
    for i in 0..64 {
        bus.write_u16(0x2000 + i * 8, 0x2700).unwrap();
        bus.write_u16(0x2006 + i * 8, 0x1000).unwrap();
    }
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().pc, handler(14));
}

/// Step until a handler runs and return the instruction its frame points past.
fn traced(sr: u16, instruction: &[u16]) -> Option<(u32, u32)> {
    let (mut cpu, mut bus) = setup(CpuVariant::Mc68020, sr, instruction);
    bus.write_u32(0x2000, 0x300).unwrap(); // for RTS
    cpu.registers_mut().d[0] = 5; // for DBRA
    cpu.step(&mut bus).unwrap();
    let next = cpu.registers().pc;
    cpu.step(&mut bus).unwrap();
    if cpu.registers().pc != handler(9) {
        return None;
    }
    let sp = cpu.registers().a[7];
    assert_eq!(bus.read_u16(sp + 6).unwrap(), 0x2024);
    assert_eq!(bus.read_u32(sp + 2).unwrap(), next);
    Some((next, bus.read_u32(sp + 8).unwrap()))
}

#[test]
fn t1_traces_every_instruction_and_t0_changes_of_flow() {
    const T1: u16 = 0xA700;
    const T0: u16 = 0x6700;
    for (words, next, flow) in [
        (&[0x4E71u16][..], 0x102, false), // NOP
        (&[0x7001], 0x102, false),        // MOVEQ
        (&[0x6710], 0x102, false),        // BEQ, not taken
        (&[0x6610], 0x112, true),         // BNE, taken
        (&[0x4ED0], 0, true),             // JMP (A0)
        (&[0x4E75], 0x300, true),         // RTS
        (&[0x51C8, 0x0010], 0x112, true), // DBRA D0
        (&[0x46FC, 0x2700], 0x104, true), // MOVE #,SR
        (&[0x4E40], handler(32), true),   // TRAP #0
    ] {
        let expected = Some((next, 0x100));
        let mut cpu_words = words.to_vec();
        cpu_words.resize(4, 0x4E71);
        assert_eq!(traced(T1, &cpu_words), expected, "T1 {:04X}", words[0]);
        let expected = flow.then_some((next, 0x100));
        assert_eq!(traced(T0, &cpu_words), expected, "T0 {:04X}", words[0]);
        assert_eq!(traced(0x2700, &cpu_words), None);
    }
}

#[test]
fn what_does_not_run_is_not_traced() {
    for words in [&[0x4AFC][..], &[0xA000], &[0xF200, 0]] {
        assert_eq!(traced(0xA700, words), None, "{:04X}", words[0]);
    }
}

#[test]
fn setting_the_trace_bit_traces_from_the_next_instruction() {
    for variant in ALL {
        let (mut cpu, mut bus) = setup(variant, 0x2700, &[0x46FC, 0xA700, 0x4E71]);
        cpu.step(&mut bus).unwrap(); // MOVE #$A700,SR
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().pc, 0x106, "{variant:?}");
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().pc, handler(9), "{variant:?}");
    }
}

#[test]
fn a_traced_stop_does_not_stop() {
    let (mut cpu, mut bus) = setup(CpuVariant::Mc68020, 0xA700, &[0x4E72, 0x2500]);
    cpu.step(&mut bus).unwrap();
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().pc, handler(9));
    let sp = cpu.registers().a[7];
    assert_eq!(words(&mut bus, sp, 3), [0x2500, 0, 0x104]);
}

/// RAM with nothing at `$9000` to `$9FFF`.
struct Hole(FlatBus);

impl Hole {
    fn check(address: u32) -> Result<(), BusError> {
        if (0x9000..0xA000).contains(&address) {
            return Err(BusError::bus(address));
        }
        Ok(())
    }
}

impl Bus for Hole {
    fn read_u8(&mut self, a: u32) -> Result<u8, BusError> {
        Self::check(a).and_then(|()| self.0.read_u8(a))
    }
    fn read_u16(&mut self, a: u32) -> Result<u16, BusError> {
        Self::check(a).and_then(|()| self.0.read_u16(a))
    }
    fn read_u32(&mut self, a: u32) -> Result<u32, BusError> {
        Self::check(a).and_then(|()| self.0.read_u32(a))
    }
    fn write_u8(&mut self, a: u32, v: u8) -> Result<(), BusError> {
        Self::check(a).and_then(|()| self.0.write_u8(a, v))
    }
    fn write_u16(&mut self, a: u32, v: u16) -> Result<(), BusError> {
        Self::check(a).and_then(|()| self.0.write_u16(a, v))
    }
    fn write_u32(&mut self, a: u32, v: u32) -> Result<(), BusError> {
        Self::check(a).and_then(|()| self.0.write_u32(a, v))
    }
}

#[test]
fn a_68020_bus_error_frame_describes_the_access() {
    for (opcode, status) in [
        (0x10D8u16, 0x0155u16), // MOVE.B (A0)+,(A0)+: byte read
        (0x30D8, 0x0165),       // MOVE.W
        (0x20D8, 0x0145),       // MOVE.L
        (0x4258, 0x0125),       // CLR.W (A0)+: word write
        (0x4AD8, 0x01D5),       // TAS (A0)+: the read of a locked pair
        (0x0AD8, 0x01D5),       // CAS.B D0,D0,(A0)+
        (0x7008, 0),
    ] {
        let (mut cpu, bus) = setup(CpuVariant::Mc68020, 0x2700, &[opcode]);
        let mut bus = Hole(bus);
        cpu.registers_mut().a[0] = 0x9010;
        cpu.step(&mut bus).unwrap();
        if status == 0 {
            assert_eq!(cpu.registers().pc, 0x102);
            continue;
        }
        assert_eq!(cpu.registers().pc, handler(2));
        // Nothing the instruction did to the registers is left.
        assert_eq!(cpu.registers().a[0], 0x9010);
        let sp = cpu.registers().a[7];
        assert_eq!(sp, 0x2000 - 92);
        assert_eq!(words(&mut bus.0, sp, 4), [0x2700, 0, 0x100, 0xB008]);
        assert_eq!(bus.0.read_u16(sp + 0x0A).unwrap(), status, "{opcode:04X}");
        assert_eq!(bus.0.read_u32(sp + 0x10).unwrap(), 0x9010);
    }
}

#[test]
fn a_repaired_bus_error_runs_the_instruction_again() {
    // MOVE.W (A0)+,(A1)+ with a destination that is not there at first.
    let (mut cpu, bus) = setup(CpuVariant::Mc68020, 0x2700, &[0x32D8]);
    let mut bus = Hole(bus);
    bus.0.write_u16(handler(2), 0x4E73).unwrap(); // RTE
    bus.0.write_u16(0x8000, 0xBEEF).unwrap();
    cpu.registers_mut().a[0] = 0x8000;
    cpu.registers_mut().a[1] = 0x9FFE;
    cpu.step(&mut bus).unwrap();
    cpu.step(&mut bus.0).unwrap();
    assert_eq!(cpu.registers().a[7], 0x2000);
    cpu.step(&mut bus.0).unwrap();
    assert_eq!(cpu.registers().a[..2], [0x8002, 0xA000]);
    assert_eq!(bus.0.read_u16(0x9FFE).unwrap(), 0xBEEF);
}

#[test]
fn an_instruction_fetch_fault_is_reported_against_the_pipe() {
    let (mut cpu, bus) = setup(CpuVariant::Mc68020, 0x2700, &[0x4ED0]); // JMP (A0)
    let mut bus = Hole(bus);
    cpu.registers_mut().a[0] = 0x9010;
    cpu.step(&mut bus).unwrap();
    cpu.step(&mut bus).unwrap();
    let sp = cpu.registers().a[7];
    assert_eq!(words(&mut bus.0, sp, 4), [0x2700, 0, 0x9010, 0xB008]);
    assert_eq!(bus.0.read_u16(sp + 0x0A).unwrap(), 0xA000);
    assert_eq!(bus.0.read_u32(sp + 0x24).unwrap(), 0x9012);
}

#[test]
fn an_odd_branch_target_is_an_address_error_on_every_processor() {
    for (variant, size) in ALL.into_iter().zip([14, 58, 92]) {
        let (mut cpu, mut bus) = setup(variant, 0x2700, &[0x4ED0]); // JMP (A0)
        cpu.registers_mut().a[0] = 0x301;
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().pc, handler(3), "{variant:?}");
        assert_eq!(cpu.registers().a[7], 0x2000 - size, "{variant:?}");
    }
}

#[test]
fn a_68010_bus_error_frame() {
    let (mut cpu, bus) = setup(CpuVariant::Mc68010, 0x2700, &[0x1010]); // MOVE.B (A0),D0
    let mut bus = Hole(bus);
    cpu.registers_mut().a[0] = 0x9010;
    cpu.step(&mut bus).unwrap();
    let sp = cpu.registers().a[7];
    assert_eq!(sp, 0x2000 - 58);
    assert_eq!(bus.0.read_u16(sp + 6).unwrap(), 0x8008);
    assert_eq!(bus.0.read_u16(sp + 8).unwrap(), 0x1305);
    assert_eq!(bus.0.read_u32(sp + 10).unwrap(), 0x9010);
}

#[test]
fn a_bus_error_while_taking_a_trap_is_taken_instead() {
    // The trap's vector is where nothing answers.
    let (mut cpu, bus) = setup(CpuVariant::Mc68020, 0x2700, &[0x4E7B, 0x0801, 0x4E41]);
    let mut bus = Hole(bus);
    cpu.registers_mut().d[0] = 0x9000 - 33 * 4;
    bus.0.write_u32(0x9000 - 31 * 4, 0x7000).unwrap(); // its vector 2
    cpu.step(&mut bus).unwrap();
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().pc, 0x7000);
}

#[test]
fn link_a7_pushes_the_stack_pointer_as_it_was() {
    for words in [&[0x4E57u16, 0xFFF0][..], &[0x480F, 0xFFFF, 0xFFF0]] {
        let (mut cpu, mut bus) = setup(CpuVariant::Mc68020, 0x2700, words);
        cpu.step(&mut bus).unwrap();
        assert_eq!(bus.read_u32(0x1FFC).unwrap(), 0x2000);
        assert_eq!(cpu.registers().a[7], 0x1FEC);
    }
}

#[test]
fn only_the_68000_reads_what_it_overwrites() {
    struct Reads(FlatBus, u32);
    impl Bus for Reads {
        fn read_u8(&mut self, a: u32) -> Result<u8, BusError> {
            self.1 += u32::from(a == 0x3000);
            self.0.read_u8(a)
        }
        fn read_u16(&mut self, a: u32) -> Result<u16, BusError> {
            self.1 += u32::from(a == 0x3000);
            self.0.read_u16(a)
        }
        fn read_u32(&mut self, a: u32) -> Result<u32, BusError> {
            self.0.read_u32(a)
        }
        fn write_u8(&mut self, a: u32, v: u8) -> Result<(), BusError> {
            self.0.write_u8(a, v)
        }
        fn write_u16(&mut self, a: u32, v: u16) -> Result<(), BusError> {
            self.0.write_u16(a, v)
        }
        fn write_u32(&mut self, a: u32, v: u32) -> Result<(), BusError> {
            self.0.write_u32(a, v)
        }
    }
    for variant in ALL {
        // CLR.B, CLR.W, CLR.L, ST and MOVE SR to (A0).
        for opcode in [0x4210, 0x4250, 0x4290, 0x50D0, 0x40D0] {
            let (mut cpu, bus) = setup(variant, 0x2700, &[opcode]);
            let mut bus = Reads(bus, 0);
            cpu.registers_mut().a[0] = 0x3000;
            cpu.step(&mut bus).unwrap();
            let expected = u32::from(variant == CpuVariant::Mc68000);
            assert_eq!(bus.1, expected, "{opcode:04X} {variant:?}");
        }
    }
}

/// RAM that says no access fails, so that a 68020 keeps no registers to go back to.
struct Sound(FlatBus);

impl Bus for Sound {
    fn read_u8(&mut self, a: u32) -> Result<u8, BusError> {
        self.0.read_u8(a)
    }
    fn read_u16(&mut self, a: u32) -> Result<u16, BusError> {
        self.0.read_u16(a)
    }
    fn read_u32(&mut self, a: u32) -> Result<u32, BusError> {
        self.0.read_u32(a)
    }
    fn write_u8(&mut self, a: u32, v: u8) -> Result<(), BusError> {
        self.0.write_u8(a, v)
    }
    fn write_u16(&mut self, a: u32, v: u16) -> Result<(), BusError> {
        self.0.write_u16(a, v)
    }
    fn write_u32(&mut self, a: u32, v: u32) -> Result<(), BusError> {
        self.0.write_u32(a, v)
    }
    fn can_fail(&self) -> bool {
        false
    }
}

#[test]
fn every_opcode_runs_the_same_on_the_68020_of_fixed_type() {
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let mut random = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 16) as u32
    };
    let mut memory = FlatBus::new();
    for address in (0..0x1_0000).step_by(4) {
        memory.write_u32(address, random()).unwrap();
    }
    let mut odd_targets = 0;
    for opcode in 0..=0xFFFFu16 {
        let mut registers = Registers::new();
        for register in registers.d.iter_mut().chain(&mut registers.a) {
            *register = random();
        }
        registers.pc = 0x100;
        let sr = [0x2700, 0x3000, 0x0000, 0xA015][random() as usize & 3];
        registers.sr = StatusRegister::from_bits(sr | random() as u16 & 0x1F);
        memory.write_u16(0x100, opcode).unwrap();
        for extension in 1..6 {
            memory
                .write_u16(0x100 + extension * 2, random() as u16)
                .unwrap();
        }

        let mut checked = Cpu::new(CpuConfig {
            variant: CpuVariant::Mc68020,
            fpu: FpuVariant::Mc68881,
            prefetch_model: PrefetchModel::Fast,
        });
        let mut fixed = Cpu::fast_68020(FpuVariant::Mc68881);
        *checked.registers_mut() = registers;
        *fixed.registers_mut() = registers;
        let mut checked_bus = memory.clone();
        let mut fixed_bus = Sound(memory.clone());
        let mut checked_exception = None;
        let mut fixed_exception = None;
        let checked_step = checked.step_with(&mut checked_bus, |_, _, exception| {
            checked_exception = Some(exception);
            false
        });
        let fixed_step = fixed.step_fetched(&mut fixed_bus, opcode, |_, _, exception| {
            fixed_exception = Some(exception);
            false
        });
        let place = |step: StepInfo| (step.pc_before, step.pc_after);
        assert_eq!(fixed_exception, checked_exception, "{opcode:04X}");
        assert_eq!(fixed_step.map(place), checked_step.map(place));
        assert_eq!(fixed.registers(), checked.registers(), "{opcode:04X}");
        assert!(fixed_bus.0 == checked_bus, "{opcode:04X}: memory");
        odd_targets += u32::from(fixed_exception == Some(Exception::AddressError));
    }
    assert!(odd_targets > 1000, "{odd_targets}");
}

/// What a 68000 address error leaves of each kind of access. The stacked PCs
/// are those of the microcode, as the second corpus has them, but for `DBcc`
/// and an indexed `MOVEM`, where a real 68000 was recorded.
#[test]
fn a_68000_address_error_frame() {
    const READ: u16 = 0x10;
    const DATA: u16 = 5;
    const PROGRAM: u16 = 6;
    for (words, address, access, pc, a0) in [
        (&[0x3010u16][..], 0x3001, READ | DATA, 0x102, 0x3001), // MOVE.W (A0),D0
        (&[0x3018], 0x3001, READ | DATA, 0x102, 0x3001),        // MOVE.W (A0)+,D0
        (&[0x2018], 0x3001, READ | DATA, 0x102, 0x3001),        // MOVE.L (A0)+,D0
        (&[0x3020], 0x2FFF, READ | DATA, 0x104, 0x2FFF),        // MOVE.W -(A0),D0
        (&[0x2020], 0x2FFD, READ | DATA, 0x102, 0x2FFD),        // MOVE.L -(A0),D0
        (&[0x3028, 0x10], 0x3011, READ | DATA, 0x102, 0x3001),  // MOVE.W 16(A0),D0
        (&[0x303A, 0x11], 0x113, READ | PROGRAM, 0x102, 0x3001), // MOVE.W 17(PC),D0
        (&[0x3080], 0x3001, DATA, 0x104, 0x3001),               // MOVE.W D0,(A0)
        (&[0x4C90, 1], 0x3001, READ | DATA, 0x106, 0x3001),     // MOVEM.W (A0),D0
        (&[0x4CB0, 1, 0x1000], 0x3001, READ | DATA, 0x104, 0x3001), // MOVEM.W 0(A0,D1),D0
        (&[0x4ED0], 0x3001, READ | PROGRAM, 0x102, 0x3001),     // JMP (A0)
        (&[0x51C8, 0x11], 0x113, READ | PROGRAM, 0x102, 0x3001), // DBRA D0
    ] {
        let (mut cpu, mut bus) = setup(CpuVariant::Mc68000, 0x2700, words);
        cpu.registers_mut().a[0] = 0x3001;
        cpu.registers_mut().d[0] = 5;
        cpu.step(&mut bus).unwrap();
        let name = format!("{:04X}", words[0]);
        assert_eq!(cpu.registers().pc, handler(3), "{name}");
        assert_eq!(cpu.registers().a[0], a0, "{name}");
        assert_eq!(cpu.registers().d[0], 5, "{name}");
        let sp = cpu.registers().a[7];
        assert_eq!(sp, 0x2000 - 14, "{name}");
        assert_eq!(bus.read_u16(sp).unwrap() & 0x1F, access, "{name}");
        assert_eq!(bus.read_u32(sp + 2).unwrap(), address, "{name}");
        assert_eq!(bus.read_u16(sp + 6).unwrap(), words[0], "{name}");
        assert_eq!(bus.read_u32(sp + 10).unwrap(), pc, "{name}");
    }
}

#[test]
fn an_odd_vector_is_an_address_error_of_its_own() {
    // The I/N bit tells a group 1 exception, here an illegal instruction, from
    // a group 2 one (MC68000UM, section 6.3.9.1).
    for (opcode, vector, not_instruction) in [(0x4AFCu16, 4, 8), (0x4E40, 32, 0)] {
        let (mut cpu, mut bus) = setup(CpuVariant::Mc68000, 0x2700, &[opcode]);
        bus.write_u32(vector * 4, 0x5001).unwrap();
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().pc, handler(3));
        let sp = cpu.registers().a[7];
        assert_eq!(sp, 0x2000 - 6 - 14);
        assert_eq!(bus.read_u16(sp).unwrap() & 0x1F, 0x16 | not_instruction);
        assert_eq!(bus.read_u32(sp + 2).unwrap(), 0x5001);
        assert_eq!(bus.read_u32(sp + 10).unwrap(), vector * 4);
    }
}

#[test]
fn an_odd_address_error_vector_halts() {
    for variant in ALL {
        let (mut cpu, mut bus) = setup(variant, 0x2700, &[0x4AFC]);
        bus.write_u32(3 * 4, 0x5001).unwrap();
        bus.write_u32(4 * 4, 0x5001).unwrap();
        assert!(cpu.step(&mut bus).is_err(), "{variant:?}");
        assert!(cpu.is_halted(), "{variant:?}");
    }
}

/// The 68000's exception times, from table 8-14 of the MC68000UM.
#[test]
fn exception_times_on_the_68000() {
    for (words, clocks) in [
        (&[0x4AFCu16][..], 34), // illegal instruction
        (&[0x4E40], 34),        // TRAP #0
        (&[0x4E76], 34),        // TRAPV
        (&[0x80C1], 38),        // DIVU D1,D0
        (&[0x4180], 40),        // CHK D0,D0, below zero
    ] {
        for prefetch_model in [PrefetchModel::Fast, PrefetchModel::Exact] {
            let (cpu, mut bus) = setup(CpuVariant::Mc68000, 0x2702, words);
            let config = CpuConfig {
                variant: CpuVariant::Mc68000,
                fpu: FpuVariant::None,
                prefetch_model,
            };
            let registers = *cpu.registers();
            let mut cpu = Cpu::new(config);
            *cpu.registers_mut() = registers;
            cpu.registers_mut().a[0] = 0x3001;
            cpu.registers_mut().d[0] = 0xFFFF;
            cpu.set_prefetch(words[0], 0);
            let cycles = cpu.step(&mut bus).unwrap().cycles;
            assert_eq!(cycles, clocks, "{:04X} {prefetch_model:?}", words[0]);
        }
    }
}

#[test]
fn flags_of_a_chk_that_does_not_trap() {
    // The manual leaves them undefined; N, Z, V and C come from the microcode.
    for (value, sr) in [(0u32, 0x2704), (5, 0x2700)] {
        let (mut cpu, mut bus) = setup(CpuVariant::Mc68000, 0x270F, &[0x4181]); // CHK D1,D0
        cpu.registers_mut().d[0] = value;
        cpu.registers_mut().d[1] = 9;
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().sr.bits(), sr, "{value}");
    }
}

#[test]
fn flags_of_a_quotient_that_does_not_fit() {
    for opcode in [0x80C1u16, 0x81C1] {
        let (mut cpu, mut bus) = setup(CpuVariant::Mc68000, 0x2705, &[opcode]);
        cpu.registers_mut().d[0] = 0x0100_0000;
        cpu.registers_mut().d[1] = 1;
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().sr.bits(), 0x270A, "{opcode:04X}");
        assert_eq!(cpu.registers().d[0], 0x0100_0000);
    }
}
