//! The 68040's FPU against M68040UM section 9, and the 68LC040 against its
//! appendix A.

extern crate std;
use std::vec::Vec;

use super::*;
use crate::cpu::{CpuConfig, CpuVariant, PrefetchModel};
use crate::test_support::FlatBus;

const CODE: u32 = 0x400;
const STACK: u32 = 0x8000;
const OPERAND: u32 = 0x2000;

const FNOP: [u16; 2] = [0xF280, 0x0000];

const fn handler(vector: u8) -> u32 {
    0x5000 + vector as u32 * 0x10
}

struct Machine {
    cpu: Cpu,
    bus: FlatBus,
}

/// A 68040 about to run `words`, with `A0` at the longs of `operand` and an
/// `FSAVE -(A7)` at every handler.
fn machine(words: &[u16], operand: &[u32]) -> Machine {
    let mut bus = FlatBus::new();
    for vector in 0..64 {
        bus.write_u32(u32::from(vector) * 4, handler(vector))
            .unwrap();
        bus.write_u16(handler(vector), 0xF327).unwrap();
    }
    for (word, at) in words.iter().zip((CODE..).step_by(2)) {
        bus.write_u16(at, *word).unwrap();
    }
    for (long, at) in operand.iter().zip((OPERAND..).step_by(4)) {
        bus.write_u32(at, *long).unwrap();
    }
    let mut cpu = Cpu::new(CpuConfig {
        variant: CpuVariant::Mc68040,
        fpu: FpuVariant::Mc68040,
        prefetch_model: PrefetchModel::Fast,
    });
    let registers = cpu.registers_mut();
    registers.pc = CODE;
    registers.a[7] = STACK;
    registers.a[0] = OPERAND;
    Machine { cpu, bus }
}

impl Machine {
    /// Run one instruction, and return the vector it took if any.
    fn step(&mut self) -> Option<u8> {
        self.cpu.step(&mut self.bus).unwrap();
        (0..64).find(|&vector| self.cpu.registers().pc == handler(vector))
    }

    fn long(&mut self, address: u32) -> u32 {
        self.bus.read_u32(address).unwrap()
    }

    /// The exception frame: its PC, its format word and the longs after that.
    fn exception(&mut self, longs: u32) -> (u32, u16, Vec<u32>) {
        let sp = self.cpu.registers().a[7];
        assert_eq!(sp, STACK - 8 - 4 * longs);
        let rest = (0..longs).map(|n| self.long(sp + 8 + 4 * n)).collect();
        (self.long(sp + 2), self.bus.peek_u16(sp + 6), rest)
    }

    /// Run the handler's `FSAVE`, and return the frame. An unimplemented
    /// instruction's is put where it is in a BUSY one.
    fn saved(&mut self) -> Saved {
        self.cpu.step(&mut self.bus).unwrap();
        let sp = self.cpu.registers().a[7];
        let format = self.long(sp);
        let size = format >> 16 & 0xFF;
        let mut words = [0; 25];
        for n in 1..=size / 4 {
            words[(n + 24 - size / 4) as usize] = self.long(sp + 4 * n);
        }
        Saved { format, words }
    }
}

struct Saved {
    format: u32,
    words: [u32; 25],
}

impl Saved {
    fn at(&self, offset: usize) -> u32 {
        self.words[offset / 4]
    }

    fn value(&self, offset: usize) -> [u32; 3] {
        [0, 4, 8].map(|more| self.at(offset + more))
    }
}

/// `2^exponent`
fn power(exponent: i32) -> Extended80 {
    Extended80::from_parts(false, (16383 + exponent) as u16, 1 << 63)
}

const ONE: [u32; 3] = [0x3FFF_0000, 0x8000_0000, 0];
const QUIET_NAN: Extended80 = Extended80 {
    sign: false,
    exponent: 0x7FFF,
    mantissa: u64::MAX,
};
const SIGNALING_NAN: Extended80 = Extended80 {
    sign: false,
    exponent: 0x7FFF,
    mantissa: 0x8000_0000_0000_0001,
};

#[test]
fn an_unimplemented_instruction_hands_over_its_operand() {
    // FSIN.X (A0)+,FP1
    let mut machine = machine(&[0xF218, 0x488E], &ONE);
    assert_eq!(machine.step(), Some(11));
    // The operand has been read, and the PC is of the next one.
    let frame = machine.exception(1);
    assert_eq!(frame, (CODE + 4, 0x202C, [OPERAND].to_vec()));
    assert_eq!(machine.cpu.registers().a[0], OPERAND + 12);
    assert_eq!(machine.cpu.fpu().fpiar, CODE);
    let saved = machine.saved();
    assert_eq!(saved.format, 0x4130_0000);
    assert_eq!(saved.at(field::COMMAND), 0x488E_0000);
    assert_eq!(saved.value(field::SOURCE), ONE);
    assert_eq!(saved.at(field::SOURCE_TAG), 0);
    assert_eq!(saved.at(field::FLAGS), 0);
    // That was all of it.
    machine.cpu.registers_mut().pc = handler(0);
    assert_eq!(machine.saved().format, 0x4100_0000);

    // Nor is there anything left once another instruction has run.
    let mut machine = super::tests::machine(&[0xF218, 0x488E], &ONE);
    assert_eq!(machine.step(), Some(11));
    for (word, at) in FNOP.iter().zip([0, 2]) {
        machine.bus.write_u16(handler(11) + at, *word).unwrap();
    }
    machine.bus.write_u16(handler(11) + 4, 0xF327).unwrap();
    machine.step();
    assert_eq!(machine.saved().format, 0x4100_0000);
}

#[test]
fn the_command_words_of_the_frame() {
    // M68040UM figure 9-11 and its note on FSQRT, whose code inside is $05
    for (command, inside, result) in [
        (0x00A2, 0x00A2, 0x0092), // FADD
        (0x00E7, 0x00E7, 0x00F3), // FDMUL
        (0x0084, 0x0085, 0x00A1), // FSQRT
    ] {
        let mut frame = StateFrame::new(command, 0, Operand::Number(Extended80::ZERO), None);
        assert_eq!(*frame.word(field::COMMAND) >> 16, inside);
        assert_eq!(result_command(inside as u16), result, "{command:04X}");
    }
}

#[test]
fn what_the_68040_does_not_implement() {
    // M68040UM table 9-10, as operations from FP0 to FP0
    let left_out = [
        0x01, 0x02, 0x03, 0x06, 0x08, 0x09, 0x0A, 0x0C, 0x0D, 0x0E, 0x0F, 0x10, 0x11, 0x12, 0x14,
        0x15, 0x16, 0x19, 0x1C, 0x1D, 0x1E, 0x1F, 0x21, 0x25, 0x26, 0x30, 0x31, 0x32, 0x33, 0x34,
        0x35, 0x36, 0x37,
    ];
    let implemented = [
        0x00, 0x04, 0x18, 0x1A, 0x20, 0x22, 0x23, 0x24, 0x27, 0x28, 0x38, 0x3A,
    ];
    for command in 0..0x40 {
        let mut machine = machine(&[0xF200, command], &[]);
        machine.cpu.fpu_mut().fp[0] = power(0);
        let vector = machine.step();
        if implemented.contains(&command) {
            assert_eq!(vector, None, "{command:02X}");
        } else {
            assert_eq!(vector, Some(11), "{command:02X}");
            let format = if left_out.contains(&command) {
                0x202C
            } else {
                0x002C
            };
            let sp = machine.cpu.registers().a[7];
            assert_eq!(machine.bus.peek_u16(sp + 6), format, "{command:02X}");
        }
    }
    // Nor are there constants: FMOVECR #0,FP1
    let mut machine = machine(&[0xF200, 0x5C80], &[]);
    assert_eq!(machine.step(), Some(11));
    assert_eq!(machine.exception(1), (CODE + 4, 0x202C, [0].to_vec()));
}

#[test]
fn an_unsupported_operand_waits_for_the_next_instruction() {
    // The format, its operand, and STAG with ETEMP in the frame
    for (format, operand, tag, source) in [
        (1, &[0x8000_0001][..], 5, [0x8000_0000, 0x0000_0100, 0]),
        (5, &[0, 1], 5, [0, 0, 0x0000_0800]),
        (2, &[0, 0x4000_0000, 0], 4, [0, 0x4000_0000, 0]),
        (
            2,
            &[0x3FFF_0000, 0x4000_0000, 0],
            4,
            [0x3FFF_0000, 0x4000_0000, 0],
        ),
        (
            3,
            &[0x4123_0005, 0x1234_5678, 0x9ABC_DEF0],
            0,
            [0, 0x1234_5678, 0x9ABC_DEF0],
        ),
    ] {
        // FADD (A0),FP1; FNOP
        let command = 0x40A2 | format << 10;
        let mut machine = machine(&[0xF210, command, FNOP[0], FNOP[1]], operand);
        machine.cpu.fpu_mut().fp[1] = power(0);
        assert_eq!(machine.step(), None);
        assert_eq!(machine.cpu.fpu().fp[1], power(0));
        assert_eq!(machine.step(), Some(55));
        assert_eq!(machine.exception(0), (CODE + 4, 55 * 4, Vec::new()));
        let saved = machine.saved();
        assert_eq!(saved.format, 0x4160_0000);
        assert_eq!(saved.at(field::COMMAND), u32::from(command) << 16);
        assert_eq!(saved.at(field::INSTRUCTION), CODE);
        assert_eq!(saved.at(field::SOURCE_TAG), tag << 29, "{format}");
        assert_eq!(saved.value(field::SOURCE), source, "{format}");
        assert_eq!(saved.at(field::FLAGS), E1);
        if format == 3 {
            assert_eq!(saved.at(field::DESTINATION + 8), 0x4123_0005);
        } else {
            assert_eq!(saved.value(field::DESTINATION), ONE);
        }
    }
    // A zero with an exponent is a zero, and a destination counts too.
    let mut plain = machine(&[0xF210, 0x48A2, FNOP[0], FNOP[1]], &[0x1234_0000, 0, 0]);
    plain.cpu.fpu_mut().fp[1] = power(0);
    assert_eq!((plain.step(), plain.step()), (None, None));
    assert_eq!(plain.cpu.fpu().fp[1], power(0));
    let mut tiny = machine(&[0xF210, 0x48A2, FNOP[0], FNOP[1]], &ONE);
    tiny.cpu.fpu_mut().fp[1] = Extended80::from_parts(false, 0, 1);
    assert_eq!((tiny.step(), tiny.step()), (None, Some(55)));
    assert_eq!(tiny.saved().at(field::DESTINATION_TAG), 4 << 29);
}

#[test]
fn an_overflow_and_an_underflow_always_trap() {
    // FMUL FP0,FP1; FNOP
    let run = |exponent, vector| {
        let mut machine = machine(&[0xF200, 0x00A3, FNOP[0], FNOP[1]], &[]);
        machine.cpu.fpu_mut().fp[0] = power(exponent);
        machine.cpu.fpu_mut().fp[1] = power(exponent);
        assert_eq!(machine.step(), None);
        // The register keeps what it had.
        assert_eq!(machine.cpu.fpu().fp[1], power(exponent));
        assert_eq!(machine.step(), Some(vector));
        // It is for the handler to save the state, or to have this again.
        machine.cpu.registers_mut().pc = CODE + 4;
        assert_eq!(machine.step(), Some(vector));
        let saved = machine.saved();
        assert_eq!(saved.at(field::FLAGS), E3);
        assert_eq!(saved.at(field::COMMAND), 0x00A3_0000);
        // 0 01 0100 011: bits 5 to 3 one lower, bit 2 above them
        assert_eq!(saved.at(field::RESULT_COMMAND), 0x0093_0000);
        machine.cpu.registers_mut().pc = CODE + 4;
        assert_eq!(machine.step(), None);
        saved
    };
    let over = run(10000, 53);
    let exponent = 16383 + 20000;
    assert_eq!(
        over.value(field::RESULT),
        [(exponent & 0x7FFF) << 16, 1 << 31, 0]
    );
    assert_eq!(over.at(field::DESTINATION_TAG), 0);
    let under = run(-10000, 51);
    let exponent = (16383 - 20000i32) as u32 & 0x7FFF;
    assert_eq!(under.value(field::RESULT), [exponent << 16, 1 << 31, 0]);
    assert_eq!(under.at(field::DESTINATION_TAG), EXPONENT_15);
}

#[test]
fn an_inexact_result_has_its_lost_bits_in_the_frame() {
    // FDIV FP0,FP1 of 1 by 3 with INEX2 enabled; FNOP
    let mut machine = machine(&[0xF200, 0x00A0, FNOP[0], FNOP[1]], &[]);
    machine.cpu.fpu_mut().fpcr = 0x0200;
    machine.cpu.fpu_mut().fp[0] = Extended80::from_i32(3);
    machine.cpu.fpu_mut().fp[1] = power(0);
    assert_eq!(machine.step(), None);
    // The result is there all the same.
    assert_eq!(machine.cpu.fpu().fp[1].mantissa, 0xAAAA_AAAA_AAAA_AAAB);
    assert_eq!(machine.step(), Some(49));
    let saved = machine.saved();
    assert_eq!(
        saved.value(field::RESULT),
        [0x3FFD_0000, 0xAAAA_AAAA, 0xAAAA_AAAA]
    );
    assert_eq!(saved.at(field::SOURCE_TAG), GUARD | STICKY);
}

#[test]
fn a_move_reports_its_result_as_an_operand() {
    // FSMOVE FP0,FP1 of 2^200; FNOP
    let mut machine = machine(&[0xF200, 0x00C0, FNOP[0], FNOP[1]], &[]);
    machine.cpu.fpu_mut().fp[0] = power(200);
    assert_eq!((machine.step(), machine.step()), (None, Some(53)));
    let saved = machine.saved();
    assert_eq!(saved.at(field::FLAGS), E1);
    assert_eq!(
        saved.value(field::DESTINATION),
        [(16383 + 200) << 16, 1 << 31, 0]
    );
}

#[test]
fn a_store_traps_at_once() {
    // FMOVE.S FP0,(A0)+ of 2^200
    let mut single = machine(&[0xF218, 0x6400], &[]);
    single.cpu.fpu_mut().fp[0] = power(200);
    assert_eq!(single.step(), Some(53));
    assert_eq!(single.exception(1), (CODE + 4, 0x30D4, [OPERAND].to_vec()));
    assert_eq!(single.cpu.registers().a[0], OPERAND + 4);
    assert_eq!(single.saved().at(field::FLAGS), E1 | T);
    // FMOVE.P FP0,(A0)+{#0}, and a denormalized number: nothing is stored.
    for (command, bytes, value) in [
        (0x6C00, 12, power(0)),
        (0x7400, 8, Extended80::from_parts(false, 0, 1)),
    ] {
        let mut machine = machine(&[0xF218, command], &[0x1234_5678]);
        machine.cpu.fpu_mut().fp[0] = value;
        assert_eq!(machine.step(), Some(55));
        assert_eq!(machine.exception(1), (CODE + 4, 0x30DC, [OPERAND].to_vec()));
        assert_eq!(machine.cpu.registers().a[0], OPERAND + bytes);
        assert_eq!(machine.long(OPERAND), 0x1234_5678);
    }
}

#[test]
fn a_store_of_an_integer_that_does_not_fit_always_traps() {
    // FMOVE.L FP0,D1
    let run = |value| {
        let mut machine = machine(&[0xF201, 0x6000], &[]);
        machine.cpu.fpu_mut().fp[0] = value;
        (machine.step(), machine.cpu.registers().d[1], machine)
    };
    let (vector, stored, _) = run(Extended80::from_i32(i32::MAX));
    assert_eq!((vector, stored), (None, 0x7FFF_FFFF));
    let (vector, stored, mut machine) = run(power(31));
    assert_eq!((vector, stored), (Some(52), 0x7FFF_FFFF));
    let saved = machine.saved();
    let integer = [0x4000_0000, 0, 0x8000_0000];
    assert_eq!(saved.value(field::RESULT), integer);
    assert_eq!(saved.value(field::DESTINATION), integer);
    // The lowest integer does fit, and traps too (M68040UM 9.7.3.2).
    let (vector, stored, mut machine) = run(Extended80::from_i32(i32::MIN));
    assert_eq!((vector, stored), (Some(52), 0x8000_0000));
    let integer = [0xC000_0000, 0xFFFF_FFFF, 0x8000_0000];
    assert_eq!(machine.saved().value(field::RESULT), integer);
    assert_eq!(run(QUIET_NAN).0, Some(52));
    let (vector, _, mut machine) = run(SIGNALING_NAN);
    assert_eq!(vector, Some(54));
    assert_eq!(
        machine.saved().value(field::SOURCE),
        [0x7FFF_0000, 0xC000_0000, 1]
    );
}

#[test]
fn an_unordered_branch_traps_before_itself() {
    // FBGT with BSUN enabled
    let mut machine = machine(&[0xF292, 0x0010], &[]);
    machine.cpu.fpu_mut().fpcr = 0x8000;
    machine.cpu.fpu_mut().fpsr = u32::from(condition::NAN) << 24;
    machine.cpu.fpu_mut().fpiar = 0x1234;
    assert_eq!(machine.step(), Some(48));
    assert_eq!(machine.exception(0), (CODE, 48 * 4, Vec::new()));
    assert_eq!(machine.cpu.fpu().fpiar, 0x1234);
}

#[test]
fn frestore_puts_an_exception_back() {
    // FMUL FP0,FP1; FNOP, and in the handler FSAVE -(A7), FRESTORE (A7)+, FNOP
    let mut machine = machine(&[0xF200, 0x00A3, FNOP[0], FNOP[1]], &[]);
    for (word, at) in [0xF35F, FNOP[0], FNOP[1]].iter().zip([2, 4, 6]) {
        machine.bus.write_u16(handler(53) + at, *word).unwrap();
    }
    machine.cpu.fpu_mut().fp[0] = power(10000);
    machine.cpu.fpu_mut().fp[1] = power(10000);
    assert_eq!((machine.step(), machine.step()), (None, Some(53)));
    let sp = machine.cpu.registers().a[7];
    let first = machine.saved();
    machine.step();
    assert_eq!(machine.cpu.registers().a[7], sp);
    assert_eq!(machine.step(), Some(53));
    let again = machine.saved();
    assert_eq!((first.format, first.words), (again.format, again.words));
}

#[test]
fn null_and_idle_frames() {
    // FNOP; FSAVE (A0): a conditional instruction leaves the FPU as it was.
    let words = [
        FNOP[0], FNOP[1], 0xF310, 0xF200, 0x0000, 0xF310, 0xF350, 0xF310,
    ];
    let mut machine = machine(&words, &[u32::MAX]);
    machine.step();
    machine.step();
    assert_eq!(machine.long(OPERAND), 0);
    machine.cpu.fpu_mut().fp[0] = power(0);
    machine.step(); // FMOVE FP0,FP0
    machine.step();
    assert_eq!(machine.long(OPERAND), 0x4100_0000);
    // FRESTORE of a NULL frame resets it.
    machine.bus.write_u32(OPERAND, 0).unwrap();
    machine.step();
    assert_eq!(machine.cpu.fpu().fp[0], QUIET_NAN);
    machine.step();
    assert_eq!(machine.long(OPERAND), 0);
    // No other version or size will do.
    for format in [0x4038_0000, 0x4118_0000, 0x1F38_0000] {
        let mut machine = super::tests::machine(&[0xF350], &[format]);
        assert_eq!(machine.step(), Some(14), "{format:08X}");
    }
}

#[test]
fn the_68lc040_says_where_the_operand_is() {
    let run = |words: &[u16]| {
        let mut machine = machine(words, &[]);
        machine.cpu.config.fpu = FpuVariant::None;
        machine.cpu.registers_mut().d[1] = 0xF0;
        assert_eq!(machine.step(), Some(11), "{words:04X?}");
        let a0 = machine.cpu.registers().a[0];
        assert_eq!(a0, OPERAND);
        let (next, format, rest) = machine.exception(2);
        assert_eq!(format, 0x402C);
        assert_eq!(rest[1], CODE);
        (next - CODE, rest[0])
    };
    assert_eq!(run(&[0xF200, 0x00A2]), (4, 0)); // FADD FP0,FP1
    assert_eq!(run(&[0xF218, 0x48A2]), (4, OPERAND)); // FADD.X (A0)+,FP1
    assert_eq!(run(&[0xF220, 0x54A2]), (4, OPERAND - 8)); // FADD.D -(A0),FP1
    assert_eq!(run(&[0xF228, 0x48A2, 0x0010]), (6, OPERAND + 16));
    assert_eq!(run(&[0xF23C, 0x54A2, 0, 0, 0, 0]), (12, 0)); // FADD.D #,FP1
    assert_eq!(run(&[0xF200, 0x5C80]), (4, 0)); // FMOVECR
    assert_eq!(run(&[0xF220, 0xE0F0]), (4, OPERAND - 48)); // FMOVEM.X 4 of them,-(A0)
    assert_eq!(run(&[0xF220, 0xE810]), (4, OPERAND - 48)); // FMOVEM.X D1,-(A0)
    assert_eq!(run(&[0xF220, 0xBC00]), (4, OPERAND - 12)); // FMOVEM.L all three,-(A0)
    assert_eq!(run(&[0xF281, 0x0010]), (4, 0)); // FBcc.W
    assert_eq!(run(&[0xF2C1, 0, 0x0010]), (6, 0)); // FBcc.L
    assert_eq!(run(&[0xF248, 0x0001, 0x0010]), (6, 0)); // FDBcc
    assert_eq!(run(&[0xF250, 0x0001]), (4, OPERAND)); // FScc (A0)
    assert_eq!(run(&[0xF27B, 0x0001, 0, 0]), (8, 0)); // FTRAPcc.L
    assert_eq!(run(&[0xF310]), (2, OPERAND)); // FSAVE (A0)
                                              // Another coprocessor's is not one.
    let mut machine = machine(&[0xF400 | 0x0800, 0], &[]);
    machine.cpu.config.fpu = FpuVariant::None;
    assert_eq!(machine.step(), Some(11));
    assert_eq!(machine.exception(0), (CODE, 0x002C, Vec::new()));
}
