//! Core CPU tests, moved out of `mod.rs`.

use super::*;
use crate::test_support::FlatBus;

fn cpu_at(pc: u32, sp: u32) -> Cpu {
    let mut cpu = Cpu::new(CpuConfig::default());
    cpu.registers_mut().pc = pc;
    cpu.registers_mut().a[7] = sp;
    cpu
}

fn cpu_68020_at(pc: u32, sp: u32) -> Cpu {
    let mut cpu = Cpu::new(CpuConfig {
        variant: CpuVariant::Mc68020,
        fpu: FpuVariant::None,
        prefetch_model: PrefetchModel::Fast,
    });
    cpu.registers_mut().pc = pc;
    cpu.registers_mut().a[7] = sp;
    cpu
}

/// SplitMix64, the same shape the conformance harness uses.
struct StreamRandom(u64);
impl StreamRandom {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

/// One safe instruction (no branches, no traps): register forms over
/// `D0..D7`, and memory forms against scratch at `$3000`/`$3800` via
/// `A0`/`A1` (post-increment), `(d16,An)`, `(d8,An,A2.L)` with `A2 = 16`
/// held constant, and absolute `$3400`. Returns its words (opcode plus
/// any extension words), so `steps` counts instructions, not words.
fn stream_opcode(random: &mut StreamRandom) -> ([u16; 3], usize) {
    let d = (random.next() & 7) as u16;
    let e = (random.next() & 7) as u16;
    let n = (random.next() & 7) as u16;
    let a = (random.next() & 1) as u16; // A0 or A1
    let disp = (random.next() & 0x3C) as u16; // 0..60, long-aligned
    match random.next() % 16 {
        0 => ([0x7000 | d << 9 | (random.next() & 0xFF) as u16, 0, 0], 1), // MOVEQ
        1 => ([0x5000 | n << 9 | 0x40 | d, 0, 0], 1),                      // ADDQ.W
        2 => ([0x5100 | n << 9 | 0x40 | d, 0, 0], 1),                      // SUBQ.W
        3 => ([0x2000 | e << 9 | d, 0, 0], 1),                             // MOVE.L Ds,Dd
        4 => ([0xD080 | e << 9 | d, 0, 0], 1),                             // ADD.L Ds,Dd
        5 => ([0x9080 | e << 9 | d, 0, 0], 1),                             // SUB.L Ds,Dd
        6 => ([0x4440 | d, 0, 0], 1),                                      // NEG.W
        7 => ([0x4640 | d, 0, 0], 1),                                      // NOT.W
        8 => ([0x4840 | d, 0, 0], 1),                                      // SWAP
        9 => ([0x48C0 | d, 0, 0], 1),                                      // EXT.L
        10 => ([0x2000 | a << 9 | 0xC0 | d, 0, 0], 1),                     // MOVE.L Dn,(An)+
        11 => ([0x2000 | d << 9 | 0x18 | a, 0, 0], 1),                     // MOVE.L (An)+,Dn
        12 => ([0x2000 | a << 9 | 0x140 | d, disp, 0], 2),                 // MOVE.L Dn,(d16,An)
        13 => ([0x2000 | d << 9 | 0x30 | a, 0xA800 | disp, 0], 2),         // MOVE.L (d8,An,A2.L),Dn
        14 => ([0x2000 | 0x1C0 | d, 0x3400, 0], 2),                        // MOVE.L Dn,($3400).W
        _ => ([0x2000 | d << 9 | 0x39, 0, 0x3400], 3),                     // MOVE.L ($3400).L,Dn
    }
}

/// Words of one generated program of `steps` instructions, in order.
fn stream_program(seed: u64, steps: usize) -> std::vec::Vec<u16> {
    let mut random = StreamRandom(seed);
    let mut program = std::vec::Vec::new();
    for _ in 0..steps {
        let (words, length) = stream_opcode(&mut random);
        program.extend_from_slice(&words[..length]);
    }
    program
}

/// Run a generated program straight-line and return registers plus a
/// memory hash, for comparison between models and variants.
fn run_stream(config: CpuConfig, seed: u64, steps: usize) -> ([u32; 8], [u32; 8], u32, u16, u64) {
    let mut bus = FlatBus::new();
    let program = stream_program(seed, steps);
    for (i, word) in program.iter().enumerate() {
        bus.write_u16(0x1000 + 2 * i as u32, *word).unwrap();
    }
    let mut cpu = Cpu::new(config);
    cpu.registers_mut().pc = 0x1000;
    cpu.registers_mut().a[7] = 0x8000;
    cpu.registers_mut().a[0] = 0x3000;
    cpu.registers_mut().a[1] = 0x3800;
    cpu.registers_mut().a[2] = 16; // indexed base offset, never written
    let mut init = StreamRandom(seed ^ 0xA5A5);
    for reg in cpu.registers_mut().d.iter_mut() {
        *reg = init.next() as u32;
    }
    for _ in 0..steps {
        cpu.step(&mut bus).unwrap();
    }
    let registers = cpu.registers();
    let mut hash = 0xcbf29ce484222325u64;
    for address in (0..0x4000u32).step_by(2) {
        hash = (hash ^ u64::from(bus.peek_u16(address))).wrapping_mul(0x100000001b3);
    }
    (
        registers.d,
        registers.a,
        registers.pc,
        registers.sr.bits(),
        hash,
    )
}

#[test]
fn random_streams_agree_across_models_and_variants() {
    let fast_020 = CpuConfig {
        variant: CpuVariant::Mc68020,
        fpu: FpuVariant::None,
        prefetch_model: PrefetchModel::Fast,
    };
    for seed in 0..40u64 {
        let expected = run_stream(fast_020, seed, 48);
        for config in [
            CpuConfig {
                variant: CpuVariant::Mc68EC020,
                ..fast_020
            },
            CpuConfig {
                variant: CpuVariant::Mc68030,
                ..fast_020
            },
            CpuConfig {
                variant: CpuVariant::Mc68020,
                fpu: FpuVariant::None,
                prefetch_model: PrefetchModel::Exact,
            },
        ] {
            assert_eq!(
                run_stream(config, seed, 48),
                expected,
                "seed {seed} {config:?}"
            );
        }
        // The fixed-type Fast68020 must match its Configured twin exactly.
        let mut bus = FlatBus::new();
        let program = stream_program(seed, 48);
        for (i, word) in program.iter().enumerate() {
            bus.write_u16(0x1000 + 2 * i as u32, *word).unwrap();
        }
        let mut cpu = Cpu::<Fast68020>::fast_68020(FpuVariant::None);
        cpu.registers_mut().pc = 0x1000;
        cpu.registers_mut().a[7] = 0x8000;
        cpu.registers_mut().a[0] = 0x3000;
        cpu.registers_mut().a[1] = 0x3800;
        cpu.registers_mut().a[2] = 16;
        let mut init = StreamRandom(seed ^ 0xA5A5);
        for reg in cpu.registers_mut().d.iter_mut() {
            *reg = init.next() as u32;
        }
        for _ in 0..48 {
            cpu.step(&mut bus).unwrap();
        }
        let registers = cpu.registers();
        assert_eq!(registers.d, expected.0, "Fast68020 seed {seed}");
        assert_eq!(registers.pc, expected.2, "Fast68020 seed {seed}");
    }
}

#[cfg(feature = "trace")]
#[test]
fn trace_line_names_the_last_instruction() {
    let mut bus = FlatBus::new();
    bus.write_u16(0x100, 0x4E71).unwrap();
    let mut cpu = cpu_at(0x100, 0x800);
    let info = cpu.step(&mut bus).unwrap();
    let line = cpu.trace_line(info);
    assert_eq!(line.pc, 0x100);
    assert_eq!(line.opcode, 0x4E71);
    assert_eq!(line.cycles, 4);
}

#[test]
fn run_instructions_budget_stop_at_and_snapshot() {
    let mut bus = FlatBus::new();
    for i in 0..4u32 {
        bus.write_u16(0x100 + i * 2, 0x4E71).unwrap(); // NOP
    }
    let mut cpu = cpu_at(0x100, 0x800);
    let info = cpu.run_instructions(&mut bus, 10, Some(0x104));
    assert_eq!(info.instructions, 2);
    assert_eq!(info.stop, RunStop::AtAddress);
    assert_eq!(info.pc, 0x104);
    assert_eq!(cpu.registers().pc, 0x104);
    let snap = cpu.snapshot();
    cpu.run_instructions(&mut bus, 2, None);
    assert_eq!(cpu.registers().pc, 0x108);
    cpu.restore(&snap);
    assert_eq!(cpu.registers().pc, 0x104);
    cpu.invalidate_prefetch();
    let info = cpu.run_instructions(&mut bus, 1, None);
    assert_eq!(info.instructions, 1);
    assert_eq!(info.stop, RunStop::Budget);
    assert_eq!(cpu.registers().pc, 0x106);
}

fn cpu_variant_at(variant: CpuVariant, pc: u32, sp: u32) -> Cpu {
    let mut cpu = Cpu::new(CpuConfig {
        variant,
        fpu: FpuVariant::None,
        prefetch_model: PrefetchModel::Fast,
    });
    cpu.registers_mut().pc = pc;
    cpu.registers_mut().a[7] = sp;
    cpu
}

#[test]
fn ec020_wraps_like_a_68000_but_runs_32_bit_code() {
    let mut bus = FlatBus::new();
    // MOVE.L #$12345678,D0 (a 32-bit-only form on a 24-bit bus)
    bus.write_u16(0x100, 0x203C).unwrap();
    bus.write_u32(0x102, 0x1234_5678).unwrap();
    bus.write_u32(0x200, 0xAABB_CCDD).unwrap();
    let mut cpu = cpu_variant_at(CpuVariant::Mc68EC020, 0x100, 0x800);
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().d[0], 0x1234_5678);
    // An access above 16 MB wraps: MOVE.L ($01000200).L,D1 reads $200.
    bus.write_u16(0x106, 0x2239).unwrap();
    bus.write_u32(0x108, 0x0100_0200).unwrap();
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().d[1], 0xAABB_CCDD);
}

#[test]
fn ec030_has_no_mmu_instructions() {
    // PFLUSHA on a full 68030 runs; on an EC030 it takes Line-F.
    let mut bus = FlatBus::new();
    bus.write_u16(0x100, 0xF000).unwrap();
    bus.write_u16(0x102, 0x2400).unwrap();
    bus.write_u32(0x2C, 0x0000_2000).unwrap(); // vector 11
    let mut full = cpu_variant_at(CpuVariant::Mc68030, 0x100, 0x800);
    assert_eq!(full.step(&mut bus).unwrap().pc_after, 0x104);
    let mut ec = cpu_variant_at(CpuVariant::Mc68EC030, 0x100, 0x800);
    assert_eq!(ec.step(&mut bus).unwrap().pc_after, 0x2000);
    assert_eq!(ec.mmu_kind(), None);
}

#[test]
fn ec040_has_no_mmu_but_keeps_cache_forms() {
    let mut bus = FlatBus::new();
    bus.write_u32(0x10, 0x0000_2000).unwrap(); // vector 4 (illegal)
    bus.write_u16(0x100, 0xF518).unwrap(); // PFLUSHA: absent on EC040
    let mut cpu = cpu_variant_at(CpuVariant::Mc68EC040, 0x100, 0x800);
    assert_eq!(cpu.step(&mut bus).unwrap().pc_after, 0x2000);
    assert_eq!(cpu.mmu_kind(), None);
    // CINVA (68040 cache instruction) still executes in supervisor mode.
    let mut bus = FlatBus::new();
    bus.write_u16(0x100, 0xF498).unwrap();
    let mut cpu = cpu_variant_at(CpuVariant::Mc68EC040, 0x100, 0x800);
    cpu.registers_mut().sr = StatusRegister::from_bits(0x2000);
    assert_eq!(cpu.step(&mut bus).unwrap().pc_after, 0x102);
}

#[test]
fn ec040_without_fpu_takes_the_lc040_frame() {
    // FMOVE (F-line, no FPU) on EC040 goes through the 68040 no-FPU path:
    // vector 11 to the handler, as on a 68LC040.
    let mut bus = FlatBus::new();
    bus.write_u16(0x100, 0xF200).unwrap();
    bus.write_u16(0x102, 0x0000).unwrap();
    bus.write_u32(0x2C, 0x0000_2000).unwrap(); // vector 11
    let mut cpu = cpu_variant_at(CpuVariant::Mc68EC040, 0x100, 0x800);
    assert_eq!(cpu.step(&mut bus).unwrap().pc_after, 0x2000);
}

#[test]
fn nop_advances_pc() {
    let mut bus = FlatBus::new();
    bus.write_u16(0x100, 0x4E71).unwrap();
    let mut cpu = cpu_at(0x100, 0x800);
    let info = cpu.step(&mut bus).unwrap();
    assert_eq!(
        info,
        StepInfo {
            cycles: 4,
            pc_before: 0x100,
            pc_after: 0x102
        }
    );
}

#[test]
fn move_long_immediate_to_d0() {
    let mut bus = FlatBus::new();
    // MOVE.L #$12345678,D0
    bus.write_u16(0x100, 0x203C).unwrap();
    bus.write_u32(0x102, 0x1234_5678).unwrap();
    let mut cpu = cpu_at(0x100, 0x800);
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().d[0], 0x1234_5678);
    assert_eq!(cpu.registers().pc, 0x106);
}

#[test]
fn move_word_to_postincrement() {
    let mut bus = FlatBus::new();
    // MOVE.W D0,(A0)+
    bus.write_u16(0x100, 0x30C0).unwrap();
    let mut cpu = cpu_at(0x100, 0x800);
    cpu.registers_mut().d[0] = 0xABCD;
    cpu.registers_mut().a[0] = 0x200;
    cpu.step(&mut bus).unwrap();
    assert_eq!(bus.read_u16(0x200).unwrap(), 0xABCD);
    assert_eq!(cpu.registers().a[0], 0x202);
}

#[test]
fn move_word_to_predecrement() {
    let mut bus = FlatBus::new();
    // MOVE.W D0,-(A1)
    bus.write_u16(0x100, 0x3300).unwrap();
    let mut cpu = cpu_at(0x100, 0x800);
    cpu.registers_mut().d[0] = 0x1234;
    cpu.registers_mut().a[1] = 0x202;
    cpu.step(&mut bus).unwrap();
    assert_eq!(bus.read_u16(0x200).unwrap(), 0x1234);
    assert_eq!(cpu.registers().a[1], 0x200);
}

#[test]
fn byte_push_to_a7_moves_by_two() {
    let mut bus = FlatBus::new();
    // MOVE.B D0,-(A7)
    bus.write_u16(0x100, 0x1F00).unwrap();
    let mut cpu = cpu_at(0x100, 0x800);
    cpu.registers_mut().d[0] = 0x42;
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().a[7], 0x7FE);
    assert_eq!(bus.read_u8(0x7FE).unwrap(), 0x42);
}

#[test]
fn move_word_pc_relative() {
    let mut bus = FlatBus::new();
    // MOVE.W (d16,PC),D1 ; extension word at $102, displacement $10
    bus.write_u16(0x100, 0x323A).unwrap();
    bus.write_u16(0x102, 0x0010).unwrap();
    bus.write_u16(0x112, 0xCAFE).unwrap();
    let mut cpu = cpu_at(0x100, 0x800);
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().d[1], 0xCAFE);
    assert_eq!(cpu.registers().pc, 0x104);
}

#[test]
fn move_word_indexed() {
    let mut bus = FlatBus::new();
    // MOVE.W (d8,A0,D2.W),D3
    bus.write_u16(0x100, 0x3630).unwrap();
    bus.write_u16(0x102, 0x2004).unwrap(); // D2.W, displacement 4
    bus.write_u16(0x214, 0xBEEF).unwrap();
    let mut cpu = cpu_at(0x100, 0x800);
    cpu.registers_mut().a[0] = 0x200;
    cpu.registers_mut().d[2] = 0x10;
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().d[3], 0xBEEF);
}

#[test]
fn illegal_instruction_enters_handler() {
    let mut bus = FlatBus::new();
    bus.write_u16(0x100, 0x4AFC).unwrap();
    bus.write_u32(0x10, 0x0000_2000).unwrap(); // vector 4
    let mut cpu = cpu_at(0x100, 0x800);

    let info = cpu.step(&mut bus).unwrap();
    assert_eq!(info.pc_after, 0x2000);
    assert_eq!(cpu.registers().a[7], 0x7FA);
    assert_eq!(bus.read_u16(0x7FA).unwrap(), 0x2700);
    assert_eq!(bus.read_u16(0x7FC).unwrap(), 0x0000);
    assert_eq!(bus.read_u16(0x7FE).unwrap(), 0x0100);
    assert_eq!(cpu.registers().sr.bits(), 0x2700);
}

#[test]
fn a_host_can_take_an_exception_before_any_frame_is_built() {
    // An A-line word, ILLEGAL and DIVU.W #0,D0, each 4 bytes apart.
    let program = [0xA9F4u16, 0x4E71, 0x4AFC, 0x4E71, 0x80FC, 0x0000];
    let mut bus = FlatBus::new();
    for (index, &word) in program.iter().enumerate() {
        bus.write_u16(0x1000 + 2 * index as u32, word).unwrap();
    }
    bus.write_u32(5 * 4, 0x3000).unwrap();
    let mut cpu = Cpu::new(CpuConfig::default());
    cpu.registers_mut().a[7] = 0x2000;
    for (pc, expected) in [
        (0x1000, Exception::LineA),
        (0x1004, Exception::IllegalInstruction),
        (0x1008, Exception::ZeroDivide),
    ] {
        cpu.registers_mut().pc = pc;
        let mut seen = None;
        cpu.step_with(&mut bus, |cpu, _, exception| {
            seen = Some((exception, cpu.instruction_pc()));
            cpu.registers_mut().pc = 0x1234;
            true
        })
        .unwrap();
        assert_eq!(seen, Some((expected, pc)));
        assert_eq!(cpu.registers().pc, 0x1234);
        assert_eq!(cpu.registers().a[7], 0x2000, "no frame");
    }
    // Declined, it is taken as `step` takes it.
    cpu.registers_mut().pc = 0x1008;
    cpu.step_with(&mut bus, |_, _, _| false).unwrap();
    assert_eq!(cpu.registers().pc, 0x3000);
    assert_eq!(cpu.registers().a[7], 0x2000 - 6);
}

#[test]
fn every_a_line_word_vectors_through_10_with_its_own_address() {
    for opcode in 0xA000..=0xAFFF {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, opcode).unwrap();
        bus.write_u32(0x10, 0x0000_2000).unwrap(); // vector 4
        bus.write_u32(0x28, 0x0000_3000).unwrap(); // vector 10
        let mut cpu = cpu_at(0x100, 0x800);

        let info = cpu.step(&mut bus).unwrap();
        assert_eq!(info.pc_after, 0x3000, "{opcode:04X}");
        assert_eq!(cpu.registers().a[7], 0x7FA);
        assert_eq!(bus.read_u16(0x7FA).unwrap(), 0x2700);
        // The stacked PC is the A-line word, not the word after it.
        assert_eq!(bus.read_u32(0x7FC).unwrap(), 0x100, "{opcode:04X}");
    }
}

#[test]
fn a_line_from_user_mode_uses_the_supervisor_stack() {
    let mut bus = FlatBus::new();
    bus.write_u16(0x100, 0xA9FF).unwrap();
    bus.write_u32(0x28, 0x0000_3000).unwrap();
    let mut cpu = cpu_at(0x100, 0x800);
    cpu.registers_mut().leave_supervisor();
    cpu.registers_mut().a[7] = 0x600;
    let user_sr = cpu.registers().sr.bits();

    cpu.step(&mut bus).unwrap();
    assert!(cpu.registers().sr.supervisor());
    assert_eq!(cpu.registers().usp, 0x600);
    assert_eq!(cpu.registers().a[7], 0x7FA);
    assert_eq!(bus.read_u16(0x7FA).unwrap(), user_sr);
    assert_eq!(bus.read_u32(0x7FC).unwrap(), 0x100);
}

#[test]
fn a_line_stacks_its_own_address_with_exact_prefetch() {
    let mut bus = FlatBus::new();
    bus.write_u16(0x100, 0xA9FF).unwrap();
    bus.write_u16(0x102, 0x4E71).unwrap();
    bus.write_u32(0x28, 0x0000_3000).unwrap();
    let mut cpu = Cpu::new(CpuConfig {
        variant: CpuVariant::Mc68000,
        fpu: FpuVariant::None,
        prefetch_model: PrefetchModel::Exact,
    });
    cpu.registers_mut().pc = 0x100;
    cpu.registers_mut().a[7] = 0x800;
    cpu.set_prefetch(0xA9FF, 0x4E71);

    let info = cpu.step(&mut bus).unwrap();
    assert_eq!(info.pc_after, 0x3000);
    assert_eq!(bus.read_u32(0x7FC).unwrap(), 0x100);
}

#[test]
fn a_line_on_the_68020_uses_vbr_and_a_format0_frame() {
    let mut bus = FlatBus::new();
    bus.write_u16(0x100, 0xA9FF).unwrap();
    bus.write_u32(0x1028, 0x0000_3000).unwrap(); // VBR + vector 10
    let mut cpu = cpu_68020_at(0x100, 0x800);
    cpu.control.vbr = 0x1000;

    let info = cpu.step(&mut bus).unwrap();
    assert_eq!(info.pc_after, 0x3000);
    assert_eq!(cpu.registers().a[7], 0x7F8);
    assert_eq!(bus.read_u32(0x7FA).unwrap(), 0x100);
    assert_eq!(bus.read_u16(0x7FE).unwrap(), 0x0028); // format 0, vector 10
}

#[test]
fn odd_pc_raises_group0_address_error() {
    let mut bus = FlatBus::new();
    bus.write_u32(0x0C, 0x0000_3000).unwrap(); // vector 3
    let mut cpu = cpu_at(0x101, 0x800);

    let info = cpu.step(&mut bus).unwrap();
    assert_eq!(info.pc_after, 0x3000);
    assert_eq!(cpu.registers().a[7], 0x800 - 14);
    let sp = cpu.registers().a[7];
    assert_eq!(bus.read_u16(sp).unwrap(), 0x0016); // read, FC 6
    assert_eq!(bus.read_u32(sp + 2).unwrap(), 0x0000_0101);
    assert_eq!(bus.read_u16(sp + 6).unwrap(), 0x0000); // no opcode fetched
    assert_eq!(bus.read_u16(sp + 8).unwrap(), 0x2700);
    assert_eq!(bus.read_u32(sp + 10).unwrap(), 0x0000_0101);
}

#[test]
fn user_mode_exception_uses_supervisor_stack() {
    let mut bus = FlatBus::new();
    bus.write_u16(0x100, 0x4AFC).unwrap();
    bus.write_u32(0x10, 0x0000_2000).unwrap();
    let mut cpu = cpu_at(0x100, 0x0400); // A7 = USP in user mode
    cpu.registers_mut().isp = 0x0800;
    cpu.registers_mut().sr = StatusRegister::from_bits(0);
    cpu.registers_mut().usp = 0x0400;
    cpu.registers_mut().a[7] = 0x0400;

    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().a[7], 0x7FA); // SSP used for the frame
    assert_eq!(cpu.registers().usp, 0x0400);
    assert!(cpu.registers().sr.supervisor());
}

#[test]
fn moveq_swap_ext_and_neg() {
    let mut bus = FlatBus::new();
    let mut cpu = cpu_at(0x100, 0x800);

    // MOVEQ #$80,D0: sign-extended, negative.
    bus.write_u16(0x100, 0x7080).unwrap();
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().d[0], 0xFFFF_FF80);
    assert!(cpu.registers().sr.ccr().n());

    // EXT.W D0: $FF80 stays $FF80.
    bus.write_u16(0x102, 0x4880).unwrap();
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().d[0], 0xFFFF_FF80);

    // EXT.L D0 from word $FF80 -> $FFFF_FF80.
    bus.write_u16(0x104, 0x48C0).unwrap();
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().d[0], 0xFFFF_FF80);

    // SWAP D0.
    bus.write_u16(0x106, 0x4840).unwrap();
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().d[0], 0xFF80_FFFF);

    // NEG.B D0: low byte $FF -> $01, C and X set.
    bus.write_u16(0x108, 0x4400).unwrap();
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().d[0], 0xFF80_FF01);
    assert!(cpu.registers().sr.ccr().c());
    assert!(cpu.registers().sr.ccr().x());
}

#[test]
fn clr_and_tst_preserve_extend() {
    let mut bus = FlatBus::new();
    let mut cpu = cpu_at(0x100, 0x800);
    cpu.registers_mut().d[0] = 0x1234_5678;
    cpu.registers_mut().sr = StatusRegister::from_bits(0x2710); // X set

    // CLR.B D0.
    bus.write_u16(0x100, 0x4200).unwrap();
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().d[0], 0x1234_5600);
    assert!(cpu.registers().sr.ccr().z());
    assert!(cpu.registers().sr.ccr().x(), "CLR leaves X alone");

    // TST.B D0 (zero): Z set, X still set.
    bus.write_u16(0x102, 0x4A00).unwrap();
    cpu.step(&mut bus).unwrap();
    assert!(cpu.registers().sr.ccr().z());
    assert!(cpu.registers().sr.ccr().x());
}

#[test]
fn move_to_sr_and_move_usp() {
    let mut bus = FlatBus::new();
    let mut cpu = cpu_at(0x100, 0x800);
    cpu.registers_mut().a[0] = 0x1234_5678;
    cpu.registers_mut().usp = 0x0000_4000;

    // MOVE.W #$2000,SR.
    bus.write_u16(0x100, 0x46FC).unwrap();
    bus.write_u16(0x102, 0x2000).unwrap();
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().sr.bits(), 0x2000);

    // MOVE A0,USP.
    bus.write_u16(0x104, 0x4E60).unwrap();
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().usp, 0x1234_5678);

    // MOVE USP,A1.
    bus.write_u16(0x106, 0x4E69).unwrap();
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().a[1], 0x1234_5678);
}

#[test]
fn interrupt_is_taken_only_above_mask() {
    let mut bus = FlatBus::new();
    bus.write_u32(0x64, 0x0000_4000).unwrap(); // vector 25: autovector level 1
    let mut cpu = cpu_at(0x100, 0x800);
    cpu.registers_mut().sr = StatusRegister::from_bits(0x2000); // S, mask 0

    cpu.request_interrupt(1);
    let info = cpu.step(&mut bus).unwrap();
    assert_eq!(info.pc_after, 0x4000);
    assert_eq!(cpu.registers().sr.interrupt_mask(), 1);

    // Now masked: nothing pending and no handler installed at 0.
    let mut cpu = cpu_at(0x100, 0x800);
    cpu.registers_mut().sr = StatusRegister::from_bits(0x2100); // mask 1
    cpu.request_interrupt(1);
    bus.write_u16(0x100, 0x4E71).unwrap();
    let info = cpu.step(&mut bus).unwrap();
    assert_eq!(info.pc_after, 0x102);
}

#[test]
fn stop_trace_is_judged_when_the_instruction_begins() {
    // PRM STOP: "A trace exception occurs if instruction tracing is
    // enabled ... when the STOP instruction begins execution."
    // Trace only in the immediate: the new SR has it, but it still stops.
    let mut bus = FlatBus::new();
    bus.write_u16(0x100, 0x4E72).unwrap();
    bus.write_u16(0x102, 0xA000).unwrap(); // STOP #$A000 (T + S)
    let mut cpu = cpu_at(0x100, 0x800);
    cpu.step(&mut bus).unwrap();
    assert!(cpu.is_stopped());
    assert_eq!(cpu.registers().sr.bits(), 0xA000);
    assert!(matches!(cpu.step(&mut bus), Err(CpuHalt::Stopped)));

    // Trace only in the old SR: no stop; a trace exception follows.
    let mut bus = FlatBus::new();
    bus.write_u16(0x100, 0x4E72).unwrap();
    bus.write_u16(0x102, 0x2000).unwrap(); // STOP #$2000 (S, no trace)
    bus.write_u32(0x24, 0x0000_4000).unwrap(); // vector 9, trace
    let mut cpu = cpu_at(0x100, 0x800);
    cpu.registers_mut().sr = StatusRegister::from_bits(0xA000);
    cpu.step(&mut bus).unwrap();
    assert!(!cpu.is_stopped());
    assert_eq!(cpu.step(&mut bus).unwrap().pc_after, 0x4000);
}

#[test]
fn stop_waits_for_interrupt() {
    let mut bus = FlatBus::new();
    bus.write_u16(0x100, 0x4E72).unwrap();
    bus.write_u16(0x102, 0x2000).unwrap();
    bus.write_u32(0x64, 0x0000_4000).unwrap(); // autovector level 1
    let mut cpu = cpu_at(0x100, 0x800);
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().pc, 0x104);
    assert!(matches!(cpu.step(&mut bus), Err(CpuHalt::Stopped)));
    cpu.request_interrupt(1);
    let info = cpu.step(&mut bus).unwrap();
    assert_eq!(info.pc_after, 0x4000);
    assert_eq!(cpu.registers().sr.interrupt_mask(), 1);
}

#[test]
fn interrupt_ack_vector_overrides_autovector() {
    let mut bus = FlatBus::new();
    bus.interrupt_vector = Some(0x40);
    bus.write_u32(0x100, 0x0000_5000).unwrap(); // vector $40
    let mut cpu = cpu_at(0x200, 0x800);
    cpu.registers_mut().sr = StatusRegister::from_bits(0x2000);
    cpu.request_interrupt(3);
    let info = cpu.step(&mut bus).unwrap();
    assert_eq!(info.pc_after, 0x5000);
    assert_eq!(cpu.registers().sr.interrupt_mask(), 3);
}

#[test]
fn trace_exception_follows_the_traced_instruction() {
    let mut bus = FlatBus::new();
    bus.write_u32(0x24, 0x0000_3000).unwrap(); // vector 9
    bus.write_u16(0x100, 0x4E71).unwrap(); // NOP
    let mut cpu = cpu_at(0x100, 0x800);
    cpu.registers_mut().sr = StatusRegister::from_bits(0xA700); // T set

    assert_eq!(cpu.step(&mut bus).unwrap().pc_after, 0x102);
    let info = cpu.step(&mut bus).unwrap();
    assert_eq!(info.pc_after, 0x3000);
    assert_eq!(cpu.registers().a[7], 0x7FA);
    assert_eq!(bus.read_u16(0x7FA).unwrap(), 0xA700); // pushed SR keeps T
    assert_eq!(bus.read_u32(0x7FC).unwrap(), 0x102);
    assert_eq!(cpu.registers().sr.bits(), 0x2700); // T cleared in the new SR
}

#[test]
fn double_bus_fault_halts() {
    struct NoBus;
    impl crate::bus::Bus for NoBus {
        fn read_u8(&mut self, a: u32) -> Result<u8, crate::bus::BusError> {
            Err(crate::bus::BusError::bus(a))
        }
        fn read_u16(&mut self, a: u32) -> Result<u16, crate::bus::BusError> {
            Err(crate::bus::BusError::bus(a))
        }
        fn read_u32(&mut self, a: u32) -> Result<u32, crate::bus::BusError> {
            Err(crate::bus::BusError::bus(a))
        }
        fn write_u8(&mut self, a: u32, _: u8) -> Result<(), crate::bus::BusError> {
            Err(crate::bus::BusError::bus(a))
        }
        fn write_u16(&mut self, a: u32, _: u16) -> Result<(), crate::bus::BusError> {
            Err(crate::bus::BusError::bus(a))
        }
        fn write_u32(&mut self, a: u32, _: u32) -> Result<(), crate::bus::BusError> {
            Err(crate::bus::BusError::bus(a))
        }
    }
    let mut bus = NoBus;
    let mut cpu = cpu_at(0x100, 0x800);
    assert_eq!(cpu.step(&mut bus).unwrap_err(), CpuHalt::DoubleFault);
    // The CPU stays halted without touching the bus again.
    assert_eq!(cpu.step(&mut bus).unwrap_err(), CpuHalt::DoubleFault);
}

#[test]
fn level_seven_wakes_stopped_cpu() {
    let mut bus = FlatBus::new();
    bus.write_u16(0x100, 0x4E72).unwrap();
    bus.write_u16(0x102, 0x2700).unwrap(); // mask 7
    bus.write_u32(31 * 4, 0x0000_6000).unwrap(); // autovector level 7
    let mut cpu = cpu_at(0x100, 0x800);
    cpu.step(&mut bus).unwrap();
    assert!(matches!(cpu.step(&mut bus), Err(CpuHalt::Stopped)));
    cpu.request_interrupt(7);
    let info = cpu.step(&mut bus).unwrap();
    assert_eq!(info.pc_after, 0x6000);
}

#[test]
fn lower_interrupt_stays_latched() {
    let mut bus = FlatBus::new();
    bus.write_u32(25 * 4, 0x0000_4000).unwrap(); // autovector level 1
    bus.write_u32(27 * 4, 0x0000_5000).unwrap(); // autovector level 3
    let mut cpu = cpu_at(0x200, 0x800);
    cpu.registers_mut().sr = StatusRegister::from_bits(0x2000);
    cpu.request_interrupt(1);
    cpu.request_interrupt(3);
    let info = cpu.step(&mut bus).unwrap();
    assert_eq!(info.pc_after, 0x5000);
    assert_eq!(cpu.registers().sr.interrupt_mask(), 3);
    // Drop the mask as an RTE would: level 1 is still pending.
    cpu.registers_mut().sr.set_interrupt_mask(0);
    let info = cpu.step(&mut bus).unwrap();
    assert_eq!(info.pc_after, 0x4000);
}

#[test]
fn reset_clears_stopped_state() {
    let mut bus = FlatBus::new();
    bus.write_u16(0x100, 0x4E72).unwrap();
    bus.write_u16(0x102, 0x2700).unwrap();
    let mut cpu = cpu_at(0x100, 0x800);
    cpu.step(&mut bus).unwrap();
    assert!(matches!(cpu.step(&mut bus), Err(CpuHalt::Stopped)));

    bus.write_u32(0, 0x0000_0800).unwrap();
    bus.write_u32(4, 0x0000_0200).unwrap();
    bus.write_u16(0x200, 0x4E71).unwrap();
    cpu.reset(&mut bus).unwrap();
    let info = cpu.step(&mut bus).unwrap();
    assert_eq!(info.pc_after, 0x202);
}

#[test]
fn movec_round_trips_vbr() {
    let mut bus = FlatBus::new();
    let mut cpu = cpu_68020_at(0x100, 0x800);
    cpu.registers_mut().a[0] = 0x1234_0000;
    bus.write_u16(0x100, 0x4E7B).unwrap(); // MOVEC A0,VBR
    bus.write_u16(0x102, 0x8801).unwrap();
    cpu.step(&mut bus).unwrap();
    bus.write_u16(0x104, 0x4E7A).unwrap(); // MOVEC VBR,D1
    bus.write_u16(0x106, 0x1801).unwrap();
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().d[1], 0x1234_0000);
}

#[test]
fn vbr_redirects_exception_vector() {
    let mut bus = FlatBus::new();
    bus.write_u16(0x100, 0x4E7B).unwrap(); // MOVEC A0,VBR
    bus.write_u16(0x102, 0x8801).unwrap();
    bus.write_u16(0x104, 0x4AFC).unwrap(); // illegal instruction
    bus.write_u32(0x2000 + 4 * 4, 0x0000_7000).unwrap();
    let mut cpu = cpu_68020_at(0x100, 0x800);
    cpu.registers_mut().a[0] = 0x2000;
    cpu.step(&mut bus).unwrap();
    let info = cpu.step(&mut bus).unwrap();
    assert_eq!(info.pc_after, 0x7000);
}

#[test]
fn addresses_wrap_to_24_bits_on_68000() {
    struct ProbeBus {
        address: u32,
    }
    impl crate::bus::Bus for ProbeBus {
        fn read_u8(&mut self, a: u32) -> Result<u8, crate::bus::BusError> {
            self.address = a;
            Ok(0)
        }
        fn read_u16(&mut self, a: u32) -> Result<u16, crate::bus::BusError> {
            self.address = a;
            Ok(0)
        }
        fn read_u32(&mut self, a: u32) -> Result<u32, crate::bus::BusError> {
            self.address = a;
            Ok(0)
        }
        fn write_u8(&mut self, _: u32, _: u8) -> Result<(), crate::bus::BusError> {
            Ok(())
        }
        fn write_u16(&mut self, _: u32, _: u16) -> Result<(), crate::bus::BusError> {
            Ok(())
        }
        fn write_u32(&mut self, _: u32, _: u32) -> Result<(), crate::bus::BusError> {
            Ok(())
        }
        fn read_u16_fc(
            &mut self,
            a: u32,
            _: crate::bus::FunctionCode,
        ) -> Result<u16, crate::bus::BusError> {
            self.address = a;
            Ok(0)
        }
    }
    let mut bus = ProbeBus { address: 0 };
    let mut cpu = cpu_at(0x100, 0x800);
    cpu.read_sized(&mut bus, 0x0100_1234, Size::Word).unwrap();
    assert_eq!(bus.address, 0x0000_1234);
}

#[test]
fn bus_error_takes_vector_two() {
    struct FaultyBus {
        memory: FlatBus,
    }
    impl crate::bus::Bus for FaultyBus {
        fn read_u8(&mut self, a: u32) -> Result<u8, crate::bus::BusError> {
            self.memory.read_u8(a)
        }
        fn read_u16(&mut self, a: u32) -> Result<u16, crate::bus::BusError> {
            if (0x4000..0x4002).contains(&a) {
                Err(crate::bus::BusError::bus(a))
            } else {
                self.memory.read_u16(a)
            }
        }
        fn read_u32(&mut self, a: u32) -> Result<u32, crate::bus::BusError> {
            self.memory.read_u32(a)
        }
        fn write_u8(&mut self, a: u32, v: u8) -> Result<(), crate::bus::BusError> {
            self.memory.write_u8(a, v)
        }
        fn write_u16(&mut self, a: u32, v: u16) -> Result<(), crate::bus::BusError> {
            self.memory.write_u16(a, v)
        }
        fn write_u32(&mut self, a: u32, v: u32) -> Result<(), crate::bus::BusError> {
            self.memory.write_u32(a, v)
        }
        fn read_u16_fc(
            &mut self,
            a: u32,
            _: crate::bus::FunctionCode,
        ) -> Result<u16, crate::bus::BusError> {
            self.read_u16(a)
        }
    }

    let mut bus = FaultyBus {
        memory: FlatBus::new(),
    };
    bus.memory.write_u16(0x100, 0x3010).unwrap(); // MOVE.W (A0),D0
    bus.memory.write_u32(0x08, 0x0000_3000).unwrap(); // bus error vector
    let mut cpu = cpu_at(0x100, 0x800);
    cpu.registers_mut().a[0] = 0x4000;
    let info = cpu.step(&mut bus).unwrap();
    assert_eq!(info.pc_after, 0x3000);
    assert_eq!(cpu.registers().a[7], 0x7F2);
    assert_eq!(bus.memory.read_u16(0x7F2).unwrap(), 0x3015); // status word
    assert_eq!(bus.memory.read_u16(0x7F6).unwrap(), 0x4000); // access address low
}

#[test]
fn rtd_returns_and_deallocates() {
    let mut bus = FlatBus::new();
    bus.write_u16(0x100, 0x4E74).unwrap(); // RTD #$10
    bus.write_u16(0x102, 0x0010).unwrap();
    bus.write_u32(0x800, 0x0000_2000).unwrap();
    let mut cpu = cpu_68020_at(0x100, 0x800);
    let info = cpu.step(&mut bus).unwrap();
    assert_eq!(info.pc_after, 0x2000);
    assert_eq!(cpu.registers().a[7], 0x814);
}

#[test]
fn trapcc_forms() {
    let mut bus = FlatBus::new();
    bus.write_u32(0x1C, 0x0000_4000).unwrap(); // vector 7
    bus.write_u16(0x100, 0x50FC).unwrap(); // TRAPcc, condition T
    let mut cpu = cpu_68020_at(0x100, 0x800);
    let info = cpu.step(&mut bus).unwrap();
    assert_eq!(info.pc_after, 0x4000);

    bus.write_u16(0x200, 0x51FA).unwrap(); // TRAPcc.W, condition F
    bus.write_u16(0x202, 0x1234).unwrap();
    cpu.registers_mut().pc = 0x200;
    let info = cpu.step(&mut bus).unwrap();
    assert_eq!(info.pc_after, 0x204);
}

#[test]
fn exact_andi_to_ccr_timing() {
    let mut bus = FlatBus::new();
    bus.write_u16(0x100, 0x023C).unwrap();
    bus.write_u16(0x102, 0x0001).unwrap();
    let mut cpu = Cpu::new(CpuConfig {
        variant: CpuVariant::Mc68000,
        fpu: FpuVariant::None,
        prefetch_model: PrefetchModel::Exact,
    });
    cpu.registers_mut().pc = 0x100;
    cpu.registers_mut().a[7] = 0x800;
    cpu.set_prefetch(0x023C, 0x0001);
    let info = cpu.step(&mut bus).unwrap();
    assert_eq!(info.cycles, 20);
}

#[test]
fn cmp2_sets_bounds_flags() {
    let mut bus = FlatBus::new();
    bus.write_u16(0x100, 0x02D0).unwrap(); // CMP2.W (A0),D0
    bus.write_u16(0x102, 0x0000).unwrap(); // D0, no check
    bus.write_u16(0x200, 0x0010).unwrap(); // lower bound
    bus.write_u16(0x202, 0x0020).unwrap(); // upper bound
    let mut cpu = cpu_68020_at(0x100, 0x800);
    cpu.registers_mut().a[0] = 0x200;

    cpu.registers_mut().d[0] = 0x0018;
    cpu.step(&mut bus).unwrap();
    assert!(!cpu.registers().sr.ccr().z());
    assert!(!cpu.registers().sr.ccr().c());

    cpu.registers_mut().pc = 0x100;
    cpu.registers_mut().d[0] = 0x0020;
    cpu.step(&mut bus).unwrap();
    assert!(cpu.registers().sr.ccr().z());
    assert!(!cpu.registers().sr.ccr().c());

    cpu.registers_mut().pc = 0x100;
    cpu.registers_mut().d[0] = 0x0030;
    cpu.step(&mut bus).unwrap();
    assert!(cpu.registers().sr.ccr().c());
}

#[test]
fn cmp2_address_register_is_sign_extended() {
    let mut bus = FlatBus::new();
    bus.write_u16(0x100, 0x02D0).unwrap(); // CMP2.W (A0),A1
    bus.write_u16(0x102, 0x9000).unwrap(); // A1, no check
    bus.write_u16(0x200, 0xFFF0).unwrap();
    bus.write_u16(0x202, 0xFFF8).unwrap();
    let mut cpu = cpu_68020_at(0x100, 0x800);
    cpu.registers_mut().a[0] = 0x200;
    cpu.registers_mut().a[1] = 0xFFFF_FFF8;
    cpu.step(&mut bus).unwrap();
    assert!(cpu.registers().sr.ccr().z());
}

#[test]
fn chk2_traps_out_of_bounds() {
    let mut bus = FlatBus::new();
    bus.write_u16(0x100, 0x02D0).unwrap(); // CHK2.W (A0),D0
    bus.write_u16(0x102, 0x0800).unwrap(); // D0, check
    bus.write_u16(0x200, 0x0010).unwrap();
    bus.write_u16(0x202, 0x0020).unwrap();
    bus.write_u32(0x18, 0x0000_3000).unwrap(); // CHK vector
    let mut cpu = cpu_68020_at(0x100, 0x800);
    cpu.registers_mut().a[0] = 0x200;
    cpu.registers_mut().d[0] = 0x0030;
    let info = cpu.step(&mut bus).unwrap();
    assert_eq!(info.pc_after, 0x3000);
}

#[test]
fn pack_and_unpk_registers() {
    let mut bus = FlatBus::new();
    bus.write_u16(0x100, 0x8141).unwrap(); // PACK D1,D0,#0
    bus.write_u16(0x102, 0x0000).unwrap();
    let mut cpu = cpu_68020_at(0x100, 0x800);
    cpu.registers_mut().d[1] = 0x3132;
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().d[0] & 0xFF, 0x12);

    bus.write_u16(0x104, 0x8181).unwrap(); // UNPK D1,D0,#0
    bus.write_u16(0x106, 0x0000).unwrap();
    cpu.registers_mut().pc = 0x104;
    cpu.registers_mut().d[1] = 0x12;
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().d[0] & 0xFFFF, 0x0102);
}

#[test]
fn trace_has_priority_over_interrupt() {
    let mut bus = FlatBus::new();
    bus.write_u32(0x24, 0x0000_3000).unwrap(); // trace vector
    bus.write_u32(0x64, 0x0000_4000).unwrap(); // autovector level 1
    bus.write_u16(0x100, 0x4E71).unwrap(); // NOP
    let mut cpu = cpu_at(0x100, 0x800);
    cpu.registers_mut().sr = StatusRegister::from_bits(0xA000); // trace set
    cpu.step(&mut bus).unwrap();
    cpu.request_interrupt(1);
    assert_eq!(cpu.step(&mut bus).unwrap().pc_after, 0x3000);
    // The interrupt comes before the trace handler's first instruction.
    assert_eq!(cpu.step(&mut bus).unwrap().pc_after, 0x4000);
}

#[test]
fn masked_interrupt_does_not_wake_stop() {
    let mut bus = FlatBus::new();
    bus.write_u16(0x100, 0x4E72).unwrap();
    bus.write_u16(0x102, 0x2700).unwrap(); // mask 7
    let mut cpu = cpu_at(0x100, 0x800);
    cpu.step(&mut bus).unwrap();
    cpu.request_interrupt(1);
    assert_eq!(cpu.step(&mut bus).unwrap_err(), CpuHalt::Stopped);
}

#[test]
fn link_long_builds_frame() {
    let mut bus = FlatBus::new();
    bus.write_u16(0x100, 0x4808).unwrap(); // LINK.L A0
    bus.write_u32(0x102, 0xFFFF_FFF0).unwrap(); // -16
    let mut cpu = cpu_68020_at(0x100, 0x800);
    cpu.registers_mut().a[0] = 0x1234;
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().a[0], 0x7FC);
    assert_eq!(cpu.registers().a[7], 0x7EC);
    assert_eq!(bus.read_u32(0x7FC).unwrap(), 0x1234);
}

#[test]
fn reset_initializes_fpu_nan_state() {
    let mut bus = FlatBus::new();
    bus.write_u32(0, 0x800).unwrap();
    bus.write_u32(4, 0x200).unwrap();
    let mut cpu = cpu_at(0, 0);
    cpu.reset(&mut bus).unwrap();
    assert!(cpu.fpu().fp.iter().all(|register| register.is_nan()));
    assert_eq!(cpu.fpu().fpcr, 0);
}

#[test]
fn fsave_after_reset_is_null() {
    let mut bus = FlatBus::new();
    bus.write_u32(0, 0x800).unwrap();
    bus.write_u32(4, 0x200).unwrap();
    let mut cpu = Cpu::new(CpuConfig {
        variant: CpuVariant::Mc68000,
        fpu: FpuVariant::Mc68881,
        prefetch_model: PrefetchModel::Fast,
    });
    cpu.reset(&mut bus).unwrap();
    cpu.registers_mut().pc = 0x400;
    cpu.registers_mut().a[7] = 0x800;
    cpu.registers_mut().a[0] = 0x300;
    bus.write_u16(0x400, 0xF310).unwrap(); // FSAVE (A0)
    cpu.step(&mut bus).unwrap();
    assert_eq!(bus.read_u32(0x300).unwrap(), 0); // NULL frame
}

#[test]
fn rte_pops_format_zero_frame_on_68020() {
    let mut bus = FlatBus::new();
    bus.write_u16(0x100, 0x4E73).unwrap(); // RTE
    bus.write_u16(0x800, 0x2000).unwrap(); // SR
    bus.write_u16(0x802, 0x0000).unwrap(); // PC high
    bus.write_u16(0x804, 0x4000).unwrap(); // PC low
    bus.write_u16(0x806, 0x0000).unwrap(); // format $0
    let mut cpu = cpu_68020_at(0x100, 0x800);
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().pc, 0x4000);
    assert_eq!(cpu.registers().a[7], 0x808);
}

#[test]
fn rte_rejects_unknown_format() {
    let mut bus = FlatBus::new();
    bus.write_u16(0x100, 0x4E73).unwrap();
    bus.write_u16(0x800, 0x2000).unwrap();
    bus.write_u16(0x802, 0x0000).unwrap();
    bus.write_u16(0x804, 0x4000).unwrap();
    bus.write_u16(0x806, 0x7000).unwrap(); // unknown format
    bus.write_u32(0x38, 0x0000_3000).unwrap(); // format-error vector
    let mut cpu = cpu_68020_at(0x100, 0x800);
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().pc, 0x3000);
    assert_eq!(bus.read_u32(0x7FA).unwrap(), 0x100);
}

#[test]
fn exact_cycle_calibration() {
    // Known lengths from the SingleStepTests corpus: NOP = 4 cycles,
    // MOVE.W D0,(A0) = 8.
    let mut bus = FlatBus::new();
    bus.write_u16(0x100, 0x4E71).unwrap();
    bus.write_u16(0x102, 0x3080).unwrap();
    let mut cpu = Cpu::new(CpuConfig {
        variant: CpuVariant::Mc68000,
        fpu: FpuVariant::None,
        prefetch_model: PrefetchModel::Exact,
    });
    cpu.registers_mut().pc = 0x100;
    cpu.registers_mut().a[7] = 0x800;
    cpu.registers_mut().a[0] = 0x400;
    cpu.set_prefetch(0x4E71, 0x3080);
    let info = cpu.step(&mut bus).unwrap();
    assert_eq!(info.cycles, 4);
    let info = cpu.step(&mut bus).unwrap();
    assert_eq!(info.cycles, 8);
}

#[test]
fn callm_and_rtm_round_trip() {
    let mut bus = FlatBus::new();
    bus.write_u16(0x100, 0x06F9).unwrap(); // CALLM #0,(xxx).L
    bus.write_u32(0x102, 0x0000_0300).unwrap(); // module descriptor
    bus.write_u16(0x106, 0x0000).unwrap(); // argument count
    bus.write_u16(0x300, 0x0000).unwrap(); // opt 0, type 0, access 0
    bus.write_u32(0x304, 0x0000_0400).unwrap(); // module entry word pointer
    bus.write_u32(0x308, 0x0000_1234).unwrap(); // module data area pointer
    bus.write_u16(0x400, 0x0000).unwrap(); // entry word: save/load D0
    bus.write_u16(0x402, 0x2200).unwrap(); // MOVE.L D0,D1
    bus.write_u16(0x404, 0x06C0).unwrap(); // RTM D0

    let mut cpu = cpu_68020_at(0x100, 0x800);
    cpu.registers_mut().d[0] = 0xAAAA;
    cpu.step(&mut bus).unwrap(); // CALLM
    cpu.step(&mut bus).unwrap(); // MOVE.L D0,D1
    cpu.step(&mut bus).unwrap(); // RTM
    assert_eq!(cpu.registers().d[1], 0x1234);
    assert_eq!(cpu.registers().d[0], 0xAAAA);
    assert_eq!(cpu.registers().a[7], 0x800);
    assert_eq!(cpu.registers().pc, 0x108);
}

#[test]
fn move_from_ccr() {
    let mut bus = FlatBus::new();
    bus.write_u16(0x100, 0x42C0).unwrap(); // MOVE CCR,D0
    let mut cpu = cpu_68020_at(0x100, 0x800);
    cpu.registers_mut().sr = StatusRegister::from_bits(0x2715);
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().d[0] & 0xFFFF, 0x15);
}

#[test]
fn moves_uses_sfc_and_dfc() {
    let mut bus = FlatBus::new();
    bus.write_u16(0x100, 0x0E50).unwrap(); // MOVES.W D1,(A0)
    bus.write_u16(0x102, 0x1800).unwrap(); // to memory, D1
    bus.write_u16(0x104, 0x0E50).unwrap(); // MOVES.W (A0),D2
    bus.write_u16(0x106, 0x2000).unwrap(); // from memory, D2
    let mut cpu = cpu_68020_at(0x100, 0x800);
    cpu.registers_mut().a[0] = 0x200;
    cpu.registers_mut().d[1] = 0x1234_5678;
    cpu.registers_mut().d[2] = 0xAAAA_0000;
    cpu.control.sfc = 5;
    cpu.control.dfc = 5;
    cpu.step(&mut bus).unwrap();
    assert_eq!(bus.read_u16(0x200).unwrap(), 0x5678);
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().d[2], 0xAAAA_5678);
}

#[test]
fn callm_type_one_switches_stack() {
    let mut bus = FlatBus::new();
    bus.write_u16(0x100, 0x06F9).unwrap(); // CALLM #0,(xxx).L
    bus.write_u32(0x102, 0x0000_0300).unwrap();
    bus.write_u16(0x106, 0x0000).unwrap();
    bus.write_u16(0x300, 0x0800).unwrap(); // type 1 descriptor
    bus.write_u32(0x304, 0x0000_0400).unwrap();
    bus.write_u32(0x308, 0x0000_1234).unwrap();
    bus.write_u32(0x30C, 0x0000_0600).unwrap(); // new stack
    bus.write_u16(0x400, 0x0000).unwrap(); // entry word: D0
    bus.write_u16(0x402, 0x2200).unwrap(); // MOVE.L D0,D1
    bus.write_u16(0x404, 0x06C0).unwrap(); // RTM D0

    let mut cpu = cpu_68020_at(0x100, 0x800);
    cpu.registers_mut().d[0] = 0xAAAA;
    cpu.step(&mut bus).unwrap(); // CALLM
    assert_eq!(cpu.registers().a[7], 0x600 - 0x18);
    cpu.step(&mut bus).unwrap(); // MOVE.L
    cpu.step(&mut bus).unwrap(); // RTM
    assert_eq!(cpu.registers().d[1], 0x1234);
    assert_eq!(cpu.registers().d[0], 0xAAAA);
    assert_eq!(cpu.registers().a[7], 0x800);
    assert_eq!(cpu.registers().pc, 0x108);
}

/// Step `words` at $100 on a 68020 whose vector `n` points at $4000 + 16n.
fn step_68020(words: &[u16], setup: impl Fn(&mut Registers, &mut FlatBus)) -> (Cpu, FlatBus) {
    let mut bus = FlatBus::new();
    for vector in 0..64 {
        bus.write_u32(vector * 4, 0x4000 + vector * 16).unwrap();
    }
    for (word, address) in words.iter().zip((0x100u32..).step_by(2)) {
        bus.write_u16(address, *word).unwrap();
    }
    let mut cpu = cpu_68020_at(0x100, 0x800);
    setup(cpu.registers_mut(), &mut bus);
    cpu.step(&mut bus).unwrap();
    (cpu, bus)
}

#[test]
fn an_ff_displacement_byte_selects_the_long_branch_on_the_68020() {
    let target = |words: &[u16]| step_68020(words, |_, _| {}).0.registers().pc;
    assert_eq!(target(&[0x60FF, 0x0001, 0x0010]), 0x0001_0112); // BRA.L
    assert_eq!(target(&[0x60FF, 0xFFFF, 0xFFF0]), 0xF2);
    assert_eq!(target(&[0x66FF, 0x0000, 0x0010]), 0x112); // BNE.L, taken
    assert_eq!(target(&[0x67FF, 0x0000, 0x0010]), 0x106); // BEQ.L, not taken
                                                          // A zero word displacement is a word displacement.
    assert_eq!(target(&[0x6000, 0x0000, 0x0010]), 0x102);
    assert_eq!(target(&[0x6000, 0xFFF0]), 0xF2);

    let (cpu, mut bus) = step_68020(&[0x61FF, 0x0000, 0x0020], |_, _| {}); // BSR.L
    assert_eq!(cpu.registers().pc, 0x122);
    assert_eq!(bus.read_u32(0x7FC).unwrap(), 0x106);
}

#[test]
fn an_ff_displacement_byte_is_minus_one_on_the_68000() {
    let mut bus = FlatBus::new();
    bus.write_u32(0x0C, 0x3000).unwrap(); // address error
    bus.write_u16(0x100, 0x60FF).unwrap();
    bus.write_u16(0x102, 0x0000).unwrap();
    let mut cpu = cpu_at(0x100, 0x800);
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().pc, 0x3000); // the target, $101, is odd
}

#[test]
fn scc_absolute_is_not_trapcc() {
    // SEQ ($1000).W and SEQ ($1000).L, with Z set then clear.
    for (z, stored) in [(true, 0xFF), (false, 0x00)] {
        for words in [&[0x57F8u16, 0x1000][..], &[0x57F9, 0x0000, 0x1000]] {
            let (cpu, mut bus) = step_68020(words, |registers, bus| {
                bus.write_u8(0x1000, 0x55).unwrap();
                let mut ccr = registers.sr.ccr();
                ccr.set_z(z);
                registers.sr.set_ccr(ccr);
            });
            assert_eq!(bus.read_u8(0x1000).unwrap(), stored);
            assert_eq!(cpu.registers().pc, 0x100 + 2 * words.len() as u32);
        }
    }
}

#[test]
fn chk_size_comes_from_bits_8_and_7() {
    const TRAPPED: u32 = 0x4060; // vector 6
    for register in 0..8u16 {
        // The bound is 5 as a word and $10005 as a long; Dn is $20.
        let (source, address) = (0x10, 0x1000);
        let pc = |opcode: u16| {
            let words = [opcode | register << 9 | source, 0x4E71];
            let (cpu, _) = step_68020(&words, |registers, bus| {
                registers.a[0] = address;
                registers.d[register as usize] = 0x20;
                bus.write_u16(address, 0x0005).unwrap();
                bus.write_u16(address + 2, 0x0005).unwrap();
            });
            cpu.registers().pc
        };
        assert_eq!(pc(0x4180), TRAPPED, "CHK.W (A0),D{register}");
        assert_eq!(pc(0x4100), 0x102, "CHK.L (A0),D{register}");
    }
    // CHK.L D1,D0 compares all 32 bits; the low words alone are in range.
    let (cpu, _) = step_68020(&[0x4101], |registers, _| {
        registers.d[0] = 0x0002_0001;
        registers.d[1] = 0x0001_0005;
    });
    assert_eq!(cpu.registers().pc, TRAPPED);
}

#[test]
fn chk_long_is_illegal_before_the_68020() {
    let mut bus = FlatBus::new();
    bus.write_u32(0x10, 0x3000).unwrap();
    bus.write_u16(0x100, 0x4101).unwrap();
    let mut cpu = cpu_at(0x100, 0x800);
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().pc, 0x3000);
}

#[test]
fn rtr_pops_three_words_on_the_68020() {
    let (cpu, _) = step_68020(&[0x4E77], |registers, bus| {
        registers.a[7] = 0x700;
        bus.write_u16(0x700, 0x0015).unwrap();
        bus.write_u32(0x702, 0x2000).unwrap();
        bus.write_u16(0x706, 0xF000).unwrap(); // not part of any frame
    });
    assert_eq!(cpu.registers().pc, 0x2000);
    assert_eq!(cpu.registers().a[7], 0x706);
    assert_eq!(cpu.registers().sr.bits() & 0x1F, 0x15);
}

#[test]
fn pack_and_unpk_reach_every_destination_register() {
    for register in 0..8u16 {
        let destination = register as usize;
        let source = u16::from(register == 0); // D1 for D0, else D0
                                               // PACK Dx,Dy,#$3030: $0705 + $3030 = $3735, packed to $75.
        let words = [0x8140 | register << 9 | source, 0x3030];
        let (cpu, _) = step_68020(&words, |registers, _| {
            registers.d[destination] = 0xABCD_EF99;
            registers.d[source as usize] = 0x0705;
        });
        assert_eq!(cpu.registers().d[destination], 0xABCD_EF75);
        assert_eq!(cpu.registers().pc, 0x104);
        // UNPK Dx,Dy,#$3030: $75 unpacked to $0705, plus $3030.
        let words = [0x8180 | register << 9 | source, 0x3030];
        let (cpu, _) = step_68020(&words, |registers, _| {
            registers.d[destination] = 0xABCD_EF99;
            registers.d[source as usize] = 0x75;
        });
        assert_eq!(cpu.registers().d[destination], 0xABCD_3735);
    }
}

#[test]
fn pack_from_memory_adds_the_adjustment_to_the_word_as_stored() {
    // PACK -(A0),-(A1),#$0102: $0304 + $0102 = $0406, packed to $46.
    let (cpu, mut bus) = step_68020(&[0x8348, 0x0102], |registers, bus| {
        registers.a[0] = 0x1002;
        registers.a[1] = 0x2001;
        bus.write_u16(0x1000, 0x0304).unwrap();
    });
    assert_eq!(bus.read_u8(0x2000).unwrap(), 0x46);
    assert_eq!(cpu.registers().a[0], 0x1000);
    assert_eq!(cpu.registers().a[1], 0x2000);
    // UNPK -(A0),-(A1),#$0102: $46 unpacked to $0406, plus $0102.
    let (cpu, mut bus) = step_68020(&[0x8388, 0x0102], |registers, bus| {
        registers.a[0] = 0x1001;
        registers.a[1] = 0x2002;
        bus.write_u8(0x1000, 0x46).unwrap();
    });
    assert_eq!(bus.read_u16(0x2000).unwrap(), 0x0508);
    assert_eq!(cpu.registers().a[1], 0x2000);
}

#[test]
fn cmp2_bounds_may_be_signed_or_unsigned() {
    // CMP2 (A0),Rn: opcode, extension, bounds, Rn, then Z and C.
    for (opcode, extension, lower, upper, value, z, c) in [
        // $10..$F0 as bytes is only a range if it is unsigned.
        (
            0x00D0u16,
            0x0000u16,
            0x10u32,
            0xF0u32,
            0xFFFF_FF80u32,
            false,
            false,
        ),
        (0x00D0, 0x0000, 0x10, 0xF0, 0x05, false, true),
        (0x00D0, 0x0000, 0x10, 0xF0, 0xF1, false, true),
        (0x00D0, 0x0000, 0x10, 0xF0, 0xF0, true, false),
        // $FB..$05, -5 to 5, only if it is signed.
        (0x00D0, 0x0000, 0xFB, 0x05, 0x00, false, false),
        (0x00D0, 0x0000, 0xFB, 0x05, 0xFB, true, false),
        (0x00D0, 0x0000, 0xFB, 0x05, 0x80, false, true),
        (0x02D0, 0x0000, 0x1000, 0xF000, 0x8000, false, false),
        (0x04D0, 0x0000, 0x10, 0xF000_0000, 0x8000_0000, false, false),
        // Against A1 the bounds $FFF0..$0010 are -16 to 16 in 32 bits.
        (0x02D0, 0x9000, 0xFFF0, 0x0010, 0xFFFF_FFF8, false, false),
        (0x02D0, 0x9000, 0xFFF0, 0x0010, 0x0000_FFF8, false, true),
    ] {
        let (cpu, _) = step_68020(&[opcode, extension], |registers, bus| {
            registers.a[0] = 0x1000;
            registers.a[1] = value;
            registers.d[0] = value;
            match opcode {
                0x00D0 => {
                    bus.write_u8(0x1000, lower as u8).unwrap();
                    bus.write_u8(0x1001, upper as u8).unwrap();
                }
                0x02D0 => {
                    bus.write_u16(0x1000, lower as u16).unwrap();
                    bus.write_u16(0x1002, upper as u16).unwrap();
                }
                _ => {
                    bus.write_u32(0x1000, lower).unwrap();
                    bus.write_u32(0x1004, upper).unwrap();
                }
            }
        });
        let ccr = cpu.registers().sr.ccr();
        assert_eq!(
            (ccr.z(), ccr.c()),
            (z, c),
            "{lower:X}..{upper:X}, {value:X}"
        );
    }
}

#[test]
fn the_68020_tests_and_compares_in_more_addressing_modes() {
    // The instruction, its length, and whether the 68020 accepts it. The
    // 68000 accepts none of them.
    for (words, legal) in [
        (&[0x4A48u16][..], true),           // TST.W A0
        (&[0x4A88], true),                  // TST.L A0
        (&[0x4A08], false),                 // TST.B A0
        (&[0x4A7C, 0x8000], true),          // TST.W #$8000
        (&[0x4A7A, 0x0010], true),          // TST.W ($10,PC)
        (&[0x4A7B, 0x0010], true),          // TST.W ($10,PC,D0.W)
        (&[0x0C7A, 0x0001, 0x0010], true),  // CMPI.W #1,($10,PC)
        (&[0x0C7B, 0x0001, 0x0010], true),  // CMPI.W #1,($10,PC,D0.W)
        (&[0x0C48, 0x0001], false),         // CMPI.W #1,A0
        (&[0x0C7C, 0x0001, 0x0001], false), // CMPI.W #1,#1
    ] {
        let (cpu, mut bus) = step_68020(words, |_, _| {});
        let after = 0x100 + 2 * words.len() as u32;
        let expected = if legal { after } else { 0x4040 };
        assert_eq!(cpu.registers().pc, expected, "{words:04X?}");
        let mut cpu = cpu_at(0x100, 0x800);
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().pc, 0x4040, "{words:04X?} on the 68000");
    }
    // They read the operand: TST.L A0, then CMPI.W against ($10,PC).
    let (cpu, _) = step_68020(&[0x4A88], |registers, _| registers.a[0] = 0x8000_0000);
    assert!(cpu.registers().sr.ccr().n());
    let (cpu, _) = step_68020(&[0x0C7A, 0x1234, 0x0010], |_, bus| {
        bus.write_u16(0x114, 0x1234).unwrap();
    });
    assert!(cpu.registers().sr.ccr().z());
}

#[test]
fn movem_stores_a_predecremented_base_register_per_variant() {
    // MOVEM.L A0-A1,-(A0) and MOVEM.W A0-A1,-(A0)
    for (opcode, size) in [(0x48E0, 4), (0x48A0, 2)] {
        for (mut cpu, stored) in [
            (cpu_at(0x100, 0x800), 0x1000),
            (cpu_68020_at(0x100, 0x800), 0x1000 - size),
        ] {
            let mut bus = FlatBus::new();
            bus.write_u16(0x100, opcode).unwrap();
            bus.write_u16(0x102, 0x00C0).unwrap();
            cpu.registers_mut().a[0] = 0x1000;
            cpu.step(&mut bus).unwrap();
            let address = 0x1000 - 2 * size;
            let value = match size {
                4 => bus.read_u32(address).unwrap(),
                _ => u32::from(bus.read_u16(address).unwrap()),
            };
            assert_eq!(value, stored, "{opcode:04X}");
            assert_eq!(cpu.registers().a[0], address);
        }
    }
}

/// Every opcode outside the A and F lines, run in supervisor mode with
/// zero extension words: how many are illegal, and that the addressing
/// modes M68000PRM leaves out of each instruction are among them.
#[test]
fn illegal_opcodes() {
    let illegal = |variant, opcode: u16| {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, opcode).unwrap();
        bus.write_u16(0x10, 0).unwrap();
        bus.write_u16(0x12, 0x4000).unwrap(); // illegal instruction vector
        let mut cpu: Cpu = Cpu::new(CpuConfig {
            variant,
            fpu: FpuVariant::None,
            prefetch_model: PrefetchModel::Fast,
        });
        cpu.registers_mut().pc = 0x100;
        cpu.registers_mut().a = [0x800; 8];
        let _ = cpu.step(&mut bus);
        cpu.registers().pc == 0x4000
    };
    // m68k-rs 0.19.0, written separately, has the same three sets.
    for (variant, count) in [
        (CpuVariant::Mc68000, 11529),
        (CpuVariant::Mc68010, 11350),
        (CpuVariant::Mc68020, 9933),
    ] {
        let found = (0..=0xFFFF)
            .filter(|opcode| !matches!(opcode >> 12, 0xA | 0xF) && illegal(variant, *opcode))
            .count();
        assert_eq!(found, count, "{variant:?}");
    }
    for opcode in [
        0x7100,          // MOVEQ with bit 8 set
        0x13C1 | 0x0400, // MOVE.B D1,(d16,PC)
        0x063A,
        0x0A3B, // ADDI and EORI to a PC-relative operand
        0x083C, // BTST #n,#data
        0x403A,
        0x443B,
        0x463A,
        0x483A, // NEGX, NEG, NOT, NBCD
        0x4188,
        0x4108,
        0x4C08,
        0x4C48, // CHK, MULU.L and DIVU.L of An
        0x5008,
        0x5108,
        0x503A, // ADDQ.B, SUBQ.B to An; ADDQ to the PC
        0x8008,
        0x80C8,
        0xC048,
        0xC1C8, // OR, DIVU, AND and MULS of An
        0xC180, // AND.L D0,D0 the wrong way round
        0x813A,
        0x913A,
        0xB13A,
        0xC13A,
        0xD13B, // Dn to a PC-relative operand
        0xEAFA,
        0xEFFB, // BFCHG and BFINS to a PC-relative operand
    ] {
        assert!(illegal(CpuVariant::Mc68020, opcode), "{opcode:04X}");
    }
}

#[test]
fn an_illegal_opcode_is_not_a_privilege_violation() {
    // MOVES.B D0 and MOVE #n,SR with register field 6 are no instruction.
    for opcode in [0x0E00u16, 0x46FE] {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, opcode).unwrap();
        bus.write_u16(0x12, 0x4000).unwrap();
        bus.write_u16(0x22, 0x5000).unwrap();
        let mut cpu: Cpu = Cpu::new(CpuConfig {
            variant: CpuVariant::Mc68020,
            fpu: FpuVariant::None,
            prefetch_model: PrefetchModel::Fast,
        });
        cpu.registers_mut().pc = 0x100;
        cpu.registers_mut().isp = 0x900;
        cpu.registers_mut().sr = StatusRegister::from_bits(0);
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().pc, 0x4000, "{opcode:04X}");
    }
}

#[test]
fn moves_increments_before_the_transfer() {
    let mut bus = FlatBus::new();
    bus.write_u16(0x100, 0x0E98).unwrap(); // MOVES.L A0,(A0)+
    bus.write_u16(0x102, 0x8800).unwrap();
    bus.write_u16(0x104, 0x0E99).unwrap(); // MOVES.L (A1)+,A1
    bus.write_u16(0x106, 0x9000).unwrap();
    let mut cpu: Cpu = Cpu::new(CpuConfig {
        variant: CpuVariant::Mc68020,
        fpu: FpuVariant::None,
        prefetch_model: PrefetchModel::Fast,
    });
    cpu.registers_mut().pc = 0x100;
    cpu.registers_mut().a[0] = 0x200;
    cpu.registers_mut().a[1] = 0x200;
    cpu.step(&mut bus).unwrap();
    assert_eq!(bus.read_u32(0x200).unwrap(), 0x204);
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.registers().a[1], 0x204);
}
