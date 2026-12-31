//! The system instructions of the 68030 and the 68040, against M68000PRM
//! section 6, MC68030UM section 9 and M68040UM sections 3 and 8.

use super::*;
use crate::cpu::sr::StatusRegister;
use crate::cpu::{CpuConfig, CpuVariant, FpuVariant, PrefetchModel};
use crate::test_support::FlatBus;

const CODE: u32 = 0x400;
const STACK: u32 = 0x8000;

const fn handler(vector: u32) -> u32 {
    0x5000 + vector * 0x10
}

fn machine(variant: CpuVariant, sr: u16, words: &[u16]) -> (Cpu, FlatBus) {
    let mut bus = FlatBus::new();
    for vector in 0..64 {
        bus.write_u32(vector * 4, handler(vector)).unwrap();
    }
    for (word, at) in words.iter().zip((CODE..).step_by(2)) {
        bus.write_u16(at, *word).unwrap();
    }
    let mut cpu = Cpu::new(CpuConfig {
        variant,
        fpu: FpuVariant::None,
        prefetch_model: PrefetchModel::Fast,
    });
    let registers = cpu.registers_mut();
    registers.set_sr(StatusRegister::from_bits(sr));
    registers.pc = CODE;
    registers.isp = STACK;
    registers.a[7] = STACK;
    registers.a[0] = 0x2000;
    (cpu, bus)
}

/// Run one instruction and return the vector it took, if any.
fn vector_taken(variant: CpuVariant, sr: u16, words: &[u16]) -> Option<u32> {
    let (mut cpu, mut bus) = machine(variant, sr, words);
    cpu.step(&mut bus).unwrap();
    (0..64).find(|&vector| cpu.registers().pc == handler(vector))
}

use CpuVariant::{Mc68030, Mc68040};

#[test]
fn pmove_reaches_every_register_of_the_mmu() {
    // PMOVE (A0),reg and PMOVE reg,(8,A0)
    for (load, value, kept) in [
        (0x0800, [0xFFFF_FFFF, 0], [0xFFFF_8777, 0]),
        (0x0C00, [0x1234_8107, 0], [0x1234_8107, 0]),
        (0x4000, [0x7FFF_FFFF, 0], [0x03FF_FFFF, 0]),
        (0x4000, [0x80A0_CA00, 0], [0x80A0_CA00, 0]),
        (0x4800, [0xFFFF_FFFF; 2], [0xFFFF_0003, 0xFFFF_FFFF]),
        (0x4C00, [0x7FFF_0002, 0x1000], [0x7FFF_0002, 0x1000]),
        (0x6000, [0xFFFF_0000, 0], [0xEE47_0000, 0]),
    ] {
        let words = [0xF010, load, 0xF028, load | 0x0200, 8];
        let (mut cpu, mut bus) = machine(Mc68030, 0x2700, &words);
        bus.write_u32(0x2000, value[0]).unwrap();
        bus.write_u32(0x2004, value[1]).unwrap();
        cpu.step(&mut bus).unwrap();
        // Only low memory is wanted now.
        if load == 0x4000 {
            let tc = cpu.mmu().tc;
            assert_eq!(tc, kept[0]);
            continue;
        }
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().pc, CODE + 10);
        let stored = [0x2008, 0x200C].map(|at| bus.read_u32(at).unwrap());
        assert_eq!(stored, kept, "{load:04X}");
    }
}

#[test]
fn pmove_refuses_a_configuration_that_cannot_work() {
    // TC that does not add up to 32, and a root pointer with DT 0
    for (load, value) in [(0x4000, 0x80A0_CB00u32), (0x4C00, 0x7FFF_0000)] {
        let (mut cpu, mut bus) = machine(Mc68030, 0x2700, &[0xF010, load]);
        bus.write_u32(0x2000, value).unwrap();
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().pc, handler(56));
        // The register is loaded, but translation stays off.
        assert_eq!(cpu.mmu().tc & ENABLE_030, 0);
        if load == 0x4000 {
            assert_eq!(cpu.mmu().tc, value & !ENABLE_030);
        }
        let sp = STACK - 12;
        assert_eq!(cpu.registers().a[7], sp);
        assert_eq!(bus.read_u32(sp + 2).unwrap(), CODE + 4);
        assert_eq!(bus.peek_u16(sp + 6), 0x20E0);
        assert_eq!(bus.read_u32(sp + 8).unwrap(), CODE);
    }
}

#[test]
fn the_fields_of_tc_add_up() {
    for (tc, expected) in [
        (0x80A0_CA00, true),
        (0x80C0_A550, true),
        (0x80C8_7500, true),
        (0x80C8_7050, false), // nothing after an empty field counts
        (0x80C8_7505, true),
        (0x8070_CD00, false), // pages of 128 bytes
        (0x80F0_F200, true),
        (0x80F0_F300, false),
    ] {
        assert_eq!(is_consistent(tc), expected, "{tc:08X}");
    }
}

#[test]
fn the_mmu_instructions_are_the_supervisors() {
    for (variant, words) in [
        (Mc68030, &[0xF010, 0x4200][..]), // PMOVE TC,(A0)
        (Mc68030, &[0xF000, 0x2400]),     // PFLUSHA
        (Mc68040, &[0xF518]),             // PFLUSHA
        (Mc68040, &[0xF568]),             // PTESTR (A0)
        (Mc68040, &[0xF498]),             // CINVA IC
        (Mc68040, &[0xF478]),             // CPUSHA DC
    ] {
        assert_eq!(vector_taken(variant, 0, words), Some(8), "{words:04X?}");
        assert_eq!(vector_taken(variant, 0x2700, words), None, "{words:04X?}");
        let other = if variant == Mc68030 { Mc68040 } else { Mc68030 };
        assert_eq!(vector_taken(other, 0x2700, words), Some(11), "{words:04X?}");
        let older = CpuVariant::Mc68020;
        assert_eq!(vector_taken(older, 0x2700, words), Some(11), "{words:04X?}");
    }
    for (variant, words, vector) in [
        (Mc68030, &[0xF000, 0x4000][..], 11),    // PMOVE D0,TC
        (Mc68030, &[0xF018, 0x4000], 11),        // PMOVE (A0)+,TC
        (Mc68030, &[0xF010, 0x7000], 11),        // the 68851's BAD0
        (Mc68030, &[0xF048, 0, 0], 11),          // PDBcc
        (Mc68030, &[0xF010, 0x8215 | 0x20], 11), // PTEST, level 0 and a result
        (Mc68040, &[0xF400], 4),                 // CINV with no scope
        (Mc68040, &[0xF620, 0x1000], 11),        // MOVE16 without its bit 15
    ] {
        assert_eq!(
            vector_taken(variant, 0x2700, words),
            Some(vector),
            "{words:04X?}"
        );
    }
}

#[test]
fn move16_moves_a_line() {
    let run = |words: &[u16], a0, a1| {
        // Anybody can.
        let (mut cpu, mut bus) = machine(Mc68040, 0, words);
        for at in 0..16 {
            bus.write_u8(0x2000 + at, at as u8 + 1).unwrap();
        }
        cpu.registers_mut().a[0] = a0;
        cpu.registers_mut().a[1] = a1;
        cpu.step(&mut bus).unwrap();
        let moved = (0..16).all(|at| bus.read_u8(0x3000 + at).unwrap() == at as u8 + 1);
        (moved, cpu.registers().a[0], cpu.registers().a[1])
    };
    // The low four bits do not count, and stay.
    let both = run(&[0xF620, 0x9000], 0x2005, 0x300F); // (A0)+,(A1)+
    assert_eq!(both, (true, 0x2015, 0x301F));
    assert_eq!(run(&[0xF600, 0, 0x3007], 0x2001, 0), (true, 0x2011, 0)); // (A0)+,xxx.L
    assert_eq!(run(&[0xF608, 0, 0x2007], 0x3001, 0), (true, 0x3011, 0)); // xxx.L,(A0)+
    assert_eq!(run(&[0xF610, 0, 0x3007], 0x2001, 0), (true, 0x2001, 0)); // (A0),xxx.L
    assert_eq!(run(&[0xF618, 0, 0x2007], 0x3001, 0), (true, 0x3001, 0)); // xxx.L,(A0)
                                                                         // One register for both is stepped once.
    assert_eq!(run(&[0xF620, 0x8000], 0x2000, 0), (false, 0x2010, 0));
}

#[test]
fn movec_reaches_the_68040s_registers() {
    for (control, kept) in [
        (0x002, 0x8000_8000u32), // CACR
        (0x003, 0x0000_C000),    // TC
        (0x004, 0xFFFF_E364),    // ITT0
        (0x005, 0xFFFF_E364),
        (0x006, 0xFFFF_E364), // DTT0
        (0x007, 0xFFFF_E364),
        (0x805, 0xFFFF_FFFF), // MMUSR
        (0x806, 0xFFFF_FE00), // URP
        (0x807, 0xFFFF_FE00), // SRP
    ] {
        let words = [0x4E7B, control, 0x4E7A, 0x1000 | control];
        let (mut cpu, mut bus) = machine(Mc68040, 0x2700, &words);
        cpu.registers_mut().d[0] = u32::MAX;
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().pc, CODE + 4, "{control:03X}");
        if control == 0x003 {
            // Translation is on now, and there are no tables.
            assert_eq!(cpu.mmu().tc, kept);
        } else {
            cpu.step(&mut bus).unwrap();
            assert_eq!(cpu.registers().d[1], kept, "{control:03X}");
        }
        if control != 0x002 {
            assert_eq!(vector_taken(Mc68030, 0x2700, &[0x4E7A, control]), Some(4));
        }
    }
    // CAAR went with the 68030.
    assert_eq!(vector_taken(Mc68040, 0x2700, &[0x4E7A, 0x802]), Some(4));
    assert_eq!(vector_taken(Mc68030, 0x2700, &[0x4E7A, 0x802]), None);
}

#[test]
fn the_68040_traces_what_empties_its_pipe() {
    // T0 and S, with NOP and MOVEC VBR,D0, and with MOVEQ
    for (words, traced) in [
        (&[0x4E71][..], true),
        (&[0x4E7A, 0x0801], true),
        (&[0x7000], false),
    ] {
        for (variant, traced) in [(Mc68040, traced), (Mc68030, false)] {
            let (mut cpu, mut bus) = machine(variant, 0x6700, words);
            cpu.step(&mut bus).unwrap();
            if cpu.registers().pc != handler(9) {
                cpu.step(&mut bus).unwrap();
            }
            let taken = cpu.registers().pc == handler(9);
            assert_eq!(taken, traced, "{words:04X?} {variant:?}");
        }
    }
}

#[test]
fn rte_knows_the_frames_of_its_own_processor() {
    for (format, size, on_030, on_040) in [
        (0u16, 8u32, true, true),
        (2, 12, true, true),
        (3, 12, false, true),
        (4, 16, false, true),
        (7, 60, false, true),
        (9, 20, true, false),
        (0xA, 32, true, false),
        (0xB, 92, true, false),
        (8, 58, false, false),
    ] {
        for (variant, known) in [(Mc68030, on_030), (Mc68040, on_040)] {
            let (mut cpu, mut bus) = machine(variant, 0x2700, &[0x4E73]);
            let sp = STACK - size;
            cpu.registers_mut().a[7] = sp;
            bus.write_u16(sp, 0x2000).unwrap();
            bus.write_u32(sp + 2, 0x3000).unwrap();
            bus.write_u16(sp + 6, format << 12).unwrap();
            cpu.step(&mut bus).unwrap();
            let registers = cpu.registers();
            if known {
                assert_eq!(
                    (registers.pc, registers.a[7]),
                    (0x3000, STACK),
                    "{format:X}"
                );
            } else {
                assert_eq!(registers.pc, handler(14), "{format:X} {variant:?}");
            }
        }
    }
}

#[test]
fn pmovefd_leaves_the_atc_alone() {
    // PLOADR #5,(A1); PMOVE or PMOVEFD (A0),TT1; PTESTR #5,(A1),#0
    for (load, status) in [(0x0C00, 0x0400), (0x0D00, 0)] {
        let words = [0xF011, 0x2215, 0xF010, load, 0xF011, 0x8215];
        let (mut cpu, mut bus) = machine(Mc68030, 0x2700, &words);
        cpu.mmu_mut().user_root = 0x7FFF_0001_0000_0000;
        cpu.mmu_mut().tc = 0x80A0_CA00;
        cpu.registers_mut().a[1] = 0x3000;
        for _ in 0..3 {
            cpu.step(&mut bus).unwrap();
        }
        assert_eq!(cpu.registers().pc, CODE + 12);
        assert_eq!(cpu.mmu().status, status, "{load:04X}");
    }
}
