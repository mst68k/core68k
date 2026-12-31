//! Translation on the 68030 and the 68040, against the examples and tables of
//! MC68030UM section 9 and M68040UM section 3.

extern crate std;
use std::vec::Vec;

use super::*;
use crate::cpu::{Cpu, CpuConfig, CpuVariant, FpuVariant, PrefetchModel};
use crate::test_support::FlatBus;

const USER: FunctionCode = FunctionCode::USER_DATA;
const SUPERVISOR: FunctionCode = FunctionCode::SUPERVISOR_DATA;

/// Memory of 64 KB over and over, with the addresses that were asked of it.
/// Nothing answers at `$FExxxxxx`.
struct Physical {
    memory: FlatBus,
    reads: Vec<u32>,
    writes: Vec<u32>,
}

impl Physical {
    fn new() -> Self {
        Self {
            memory: FlatBus::new(),
            reads: Vec::new(),
            writes: Vec::new(),
        }
    }

    fn with(longs: &[(u32, u32)]) -> Self {
        let mut bus = Self::new();
        for &(address, value) in longs {
            bus.memory.write_u32(address, value).unwrap();
        }
        bus
    }

    fn long(&mut self, address: u32) -> u32 {
        self.memory.read_u32(address).unwrap()
    }

    fn clear(&mut self) {
        self.reads.clear();
        self.writes.clear();
    }

    fn check(address: u32) -> Result<u32, BusError> {
        if address >> 24 == 0xFE {
            Err(BusError::bus(address))
        } else {
            Ok(address)
        }
    }
}

impl Bus for Physical {
    fn read_u8(&mut self, address: u32) -> Result<u8, BusError> {
        self.reads.push(address);
        self.memory.read_u8(Self::check(address)?)
    }
    fn read_u16(&mut self, address: u32) -> Result<u16, BusError> {
        self.reads.push(address);
        self.memory.read_u16(Self::check(address)?)
    }
    fn read_u32(&mut self, address: u32) -> Result<u32, BusError> {
        self.reads.push(address);
        self.memory.read_u32(Self::check(address)?)
    }
    fn write_u8(&mut self, address: u32, value: u8) -> Result<(), BusError> {
        self.writes.push(address);
        self.memory.write_u8(Self::check(address)?, value)
    }
    fn write_u16(&mut self, address: u32, value: u16) -> Result<(), BusError> {
        self.writes.push(address);
        self.memory.write_u16(Self::check(address)?, value)
    }
    fn write_u32(&mut self, address: u32, value: u32) -> Result<(), BusError> {
        self.writes.push(address);
        self.memory.write_u32(Self::check(address)?, value)
    }
}

fn paged<'a>(mmu: &'a mut Mmu, bus: &'a mut Physical, kind: Kind) -> Paged<'a, Physical> {
    Paged {
        mmu,
        bus,
        kind,
        locked: false,
    }
}

const fn target(address: u32, fc: FunctionCode, write: bool) -> Target {
    Target {
        address,
        fc: fc.0,
        write,
    }
}

// ---- The 68040 ----

/// The tables of M68040UM figure 3-13, with the root table at $1000.
const FIGURE_3_13: [(u32, u32); 3] = [
    (0x10EC, 0x0000_1802),
    (0x1854, 0x0000_3002),
    (0x3004, 0x1234_4001),
];
/// Logical $76543210 there: frame $12344000 and offset $1210.
const PHYSICAL: u32 = 0x1234_5210;

fn mmu_040(tc: u32) -> Mmu {
    let mut mmu = Mmu::new();
    mmu.registers.tc = tc;
    mmu.registers.supervisor_root = 0x1000;
    mmu.registers.user_root = 0x1000;
    mmu
}

const PAGES_OF_8K: u32 = ENABLE_040 | LARGE_PAGES;

#[test]
fn the_68040s_example_of_a_search() {
    let mut mmu = mmu_040(PAGES_OF_8K);
    let mut bus = Physical::with(&FIGURE_3_13);
    let mut paged = paged(&mut mmu, &mut bus, Kind::Mc68040);
    paged
        .read(0x7654_3210, AccessSize::Long, SUPERVISOR)
        .unwrap();
    assert_eq!(bus.reads, [0x10EC, 0x1854, 0x3004, PHYSICAL]);
    // All three are marked as used now, and the page is not as modified.
    let marked = [0x10EC, 0x1854, 0x3004].map(|at| bus.long(at));
    assert_eq!(marked, [0x180A, 0x300A, 0x1234_4009]);
}

#[test]
fn the_68040_has_an_index_of_six_bits_for_pages_of_4_kb() {
    let mut mmu = mmu_040(ENABLE_040);
    // Address bits 17 to 12 of $76543210 are 3.
    let mut bus = Physical::with(&[(0x10EC, 0x1802), (0x1854, 0x3002), (0x300C, 0x1234_5001)]);
    let mut paged = paged(&mut mmu, &mut bus, Kind::Mc68040);
    paged
        .read(0x7654_3210, AccessSize::Byte, SUPERVISOR)
        .unwrap();
    assert_eq!(bus.reads.last(), Some(&0x1234_5210));
}

#[test]
fn the_68040_follows_one_indirect_descriptor() {
    // M68040UM figure 3-14
    let mut tables = FIGURE_3_13;
    tables[2].1 = 0x8000_0012;
    let mut bus = Physical::with(&tables);
    bus.memory.write_u32(0x10, 0x1234_4001).unwrap();
    let mut mmu = mmu_040(PAGES_OF_8K);
    let search = paged(&mut mmu, &mut bus, Kind::Mc68040).search(
        target(0x7654_3210, SUPERVISOR, true),
        true,
        9,
    );
    assert_eq!(search.frame, Some(0x1234_4000));
    assert_eq!(bus.reads, [0x10EC, 0x1854, 0x3004, 0x8000_0010]);
    // The page's own descriptor has the history.
    assert_eq!(bus.long(0x10), 0x1234_4019);
    assert_eq!(bus.long(0x3004), 0x8000_0012);

    bus.memory.write_u32(0x10, 0x8000_0022).unwrap();
    let search = paged(&mut mmu, &mut bus, Kind::Mc68040).search(
        target(0x7654_3210, SUPERVISOR, true),
        true,
        9,
    );
    assert_eq!(search.frame, None);
}

/// Whether the 68040 lets an access through, with `bits` added to each of the
/// descriptors of figure 3-13, and what those are after it.
fn allowed_040(bits: [u32; 3], fc: FunctionCode, write: bool) -> (bool, [u32; 3]) {
    let mut tables = FIGURE_3_13;
    for (entry, bits) in tables.iter_mut().zip(bits) {
        entry.1 |= bits;
    }
    let mut bus = Physical::with(&tables);
    let mut mmu = mmu_040(PAGES_OF_8K);
    let translated = paged(&mut mmu, &mut bus, Kind::Mc68040).translate(0x7654_3210, fc, write);
    assert_eq!(mmu.failure.translation, translated.is_err());
    let after = tables.map(|(at, _)| bus.long(at) & 0xFF);
    (translated.is_ok(), after)
}

#[test]
fn the_68040s_protection_and_history() {
    // Each level can protect from writes (M68040UM 3.2.4.4).
    for level in 0..3 {
        let mut bits = [0; 3];
        bits[level] = WRITE_PROTECTED;
        let (ok, after) = allowed_040(bits, SUPERVISOR, true);
        assert!(!ok);
        assert_eq!(after[2] & MODIFIED, 0);
        assert!(allowed_040(bits, SUPERVISOR, false).0);
    }
    let (ok, after) = allowed_040([0; 3], SUPERVISOR, true);
    assert!(ok);
    assert_eq!(after, [0x0A, 0x0A, 0x19]);
    let supervisor_only = [0, 0, SUPERVISOR_040];
    assert!(!allowed_040(supervisor_only, USER, false).0);
    assert!(!allowed_040(supervisor_only, USER, true).0);
    assert!(allowed_040(supervisor_only, SUPERVISOR, true).0);
}

#[test]
fn a_68040_table_descriptor_that_is_not_resident() {
    for level in 0..3 {
        let mut tables = FIGURE_3_13;
        tables[level].1 &= !3;
        let mut bus = Physical::with(&tables);
        let mut mmu = mmu_040(PAGES_OF_8K);
        let mut paged = paged(&mut mmu, &mut bus, Kind::Mc68040);
        assert!(paged.translate(0x7654_3210, SUPERVISOR, false).is_err());
        assert_eq!(bus.reads.len(), level + 1);
        // The ATC remembers that there is nothing.
        let mut paged = super::tests::paged(&mut mmu, &mut bus, Kind::Mc68040);
        assert!(paged.translate(0x7654_3210, SUPERVISOR, false).is_err());
        assert_eq!(bus.reads.len(), level + 1);
    }
}

#[test]
fn the_atc_saves_the_search_until_a_first_write() {
    for (kind, mut mmu, mut bus) in [
        (
            Kind::Mc68040,
            mmu_040(PAGES_OF_8K),
            Physical::with(&FIGURE_3_13),
        ),
        (Kind::Mc68030, mmu_030(), Physical::with(&TWO_LEVELS)),
    ] {
        let mut access = |write| {
            bus.clear();
            let address = if kind == Kind::Mc68040 {
                0x7654_3210
            } else {
                0x00A0_1A00
            };
            paged(&mut mmu, &mut bus, kind)
                .translate(address, SUPERVISOR, write)
                .unwrap();
            (bus.reads.len(), bus.writes.len())
        };
        assert!(access(false).0 > 0);
        assert_eq!(access(false), (0, 0));
        // The page is not marked as modified yet: one more search, one write.
        let (reads, writes) = access(true);
        assert!(reads > 0);
        assert_eq!(writes, 1);
        assert_eq!(access(true), (0, 0));
        assert_eq!(access(false), (0, 0));
    }
}

#[test]
fn the_68040_flushes_one_page_or_all_but_the_global_ones() {
    let mut tables = FIGURE_3_13;
    tables[2].1 |= GLOBAL;
    let mut bus = Physical::with(&tables);
    let mut mmu = mmu_040(PAGES_OF_8K);
    let target = target(0x7654_3210, SUPERVISOR, false);
    let mut held = |fc, address, keep_global| {
        paged(&mut mmu, &mut bus, Kind::Mc68040).preload(target);
        mmu.flush_040(fc, address, keep_global);
        mmu.find(Kind::Mc68040, target).is_some()
    };
    assert!(held(5, None, true));
    assert!(!held(5, None, false));
    assert!(held(5, Some(0x7654_3210), true));
    assert!(!held(5, Some(0x7654_3FFF), false));
    assert!(held(5, Some(0x7654_4000), false));
    assert!(held(1, Some(0x7654_3210), false)); // a user's page
}

#[test]
fn the_68040s_atcs_replace_one_of_four() {
    let mut mmu = mmu_040(PAGES_OF_8K);
    let search = Search {
        frame: Some(0),
        ..Search::default()
    };
    // Five pages of one set, with all four ways full.
    let page = |n: u32| target(n << 17, SUPERVISOR, false);
    for n in 0..5 {
        mmu.load(Kind::Mc68040, page(n), &search);
    }
    let held = (0..5).filter(|&n| mmu.find(Kind::Mc68040, page(n)).is_some());
    assert_eq!(held.count(), 4);
    assert!(mmu.find(Kind::Mc68040, page(4)).is_some());
    // A use of any entry moves on to the next way.
    let slots = [5, 6].map(|n| {
        let slot = mmu.load(Kind::Mc68040, page(n), &search);
        mmu.touch(Kind::Mc68040, slot);
        slot
    });
    assert_ne!(slots[0], slots[1]);
    mmu.load(Kind::Mc68040, page(4), &search);
    // Instructions have an ATC of their own.
    let code = target(0, FunctionCode::SUPERVISOR_PROGRAM, false);
    assert!(mmu.find(Kind::Mc68040, code).is_none());
}

#[test]
fn the_68040s_transparent_registers() {
    let mut mmu = mmu_040(PAGES_OF_8K);
    // $40 to $43, for the supervisor, protected.
    mmu.registers.data_transparent[1] = 0x4003_A004;
    let mut bus = Physical::new();
    let mut translate = |address, fc, write| {
        mmu.failure = Failure::NONE;
        let result = paged(&mut mmu, &mut bus, Kind::Mc68040).translate(address, fc, write);
        (result.ok(), mmu.failure.translation)
    };
    assert_eq!(
        translate(0x4312_3456, SUPERVISOR, false).0,
        Some(0x4312_3456)
    );
    // A refusal here is not the ATC's.
    assert_eq!(translate(0x4312_3456, SUPERVISOR, true), (None, false));
    assert_eq!(translate(0x4412_3456, SUPERVISOR, false), (None, true));
    assert_eq!(translate(0x4312_3456, USER, false), (None, true));
    let code = FunctionCode::SUPERVISOR_PROGRAM;
    assert_eq!(translate(0x4312_3456, code, false), (None, true));
    // Alternate spaces are not translated at all (M68040UM 3.2.5).
    assert_eq!(
        translate(0x4412_3456, FunctionCode(3), true).0,
        Some(0x4412_3456)
    );
}

// ---- The 68030 ----

/// Pages of 1 KB, twelve bits for table A and ten for table B, as in figures
/// 9-21 and 9-22 of the MC68030UM.
const TC_OF_FIGURES: u32 = ENABLE_030 | 0x00A0_CA00;
/// Entry $00A of a table A at $1000, and entry $006 of its table B at $2000.
const TWO_LEVELS: [(u32, u32); 2] = [(0x1028, 0x0000_2002), (0x2018, 0x1234_5401)];
const EXAMPLE: u32 = 0x00A0_1A00;

fn mmu_030() -> Mmu {
    let mut mmu = Mmu::new();
    mmu.registers.tc = TC_OF_FIGURES;
    mmu.registers.user_root = 0x7FFF_0002_0000_1000;
    mmu
}

fn search_030(mmu: &mut Mmu, longs: &[(u32, u32)], target: Target) -> (Search, Physical) {
    let mut bus = Physical::with(longs);
    let search = paged(mmu, &mut bus, Kind::Mc68030).search(target, true, 7);
    (search, bus)
}

fn find_030(mmu: &mut Mmu, longs: &[(u32, u32)]) -> Search {
    search_030(mmu, longs, target(EXAMPLE, USER, false)).0
}

#[test]
fn the_68030s_example_of_a_contiguous_region() {
    // Figure 9-21: a page descriptor in table A moves $00A00000 to $80000000.
    let mut mmu = mmu_030();
    let mut bus = Physical::with(&[(0x1028, 0x8000_0001)]);
    let mut paged = paged(&mut mmu, &mut bus, Kind::Mc68030);
    assert_eq!(paged.translate(EXAMPLE, USER, false).unwrap(), 0x8000_1A00);
    // The next page of it has an ATC entry of its own.
    assert_eq!(
        paged.translate(0x00A0_1C00, USER, false).unwrap(),
        0x8000_1C00
    );
    assert_eq!(bus.reads, [0x1028, 0x1028]);
}

#[test]
fn the_68030_searches_two_levels_and_an_indirect_one() {
    let mut mmu = mmu_030();
    let (search, mut bus) = search_030(&mut mmu, &TWO_LEVELS, target(EXAMPLE, USER, true));
    assert_eq!(search.frame, Some(0x1234_5400));
    assert_eq!((search.levels, search.descriptor), (2, 0x2018));
    assert_eq!(bus.reads, [0x1028, 0x2018]);
    assert_eq!([bus.long(0x1028), bus.long(0x2018)], [0x200A, 0x1234_5419]);

    // Figure 9-22: in place of the page descriptor is its address.
    let indirect = [TWO_LEVELS[0], (0x2018, 0x3002), (0x3000, 0x1234_5401)];
    let (search, mut bus) = search_030(&mut mmu, &indirect, target(EXAMPLE, USER, true));
    assert_eq!(search.frame, Some(0x1234_5400));
    assert_eq!(search.levels, 3);
    assert_eq!([bus.long(0x2018), bus.long(0x3000)], [0x3002, 0x1234_5419]);
    let twice = [TWO_LEVELS[0], (0x2018, 0x3002), (0x3000, 0x3002)];
    let search = find_030(&mut mmu, &twice);
    assert!(search.frame.is_none() && search.invalid);
}

#[test]
fn the_68030s_long_descriptors_have_limits_and_protection() {
    // A long descriptor in table A, for a table B of short ones.
    let long = |status: u32| [(0x1050, status | 2), (0x1054, 0x2000), TWO_LEVELS[1]];
    let mut mmu = mmu_030();
    mmu.registers.user_root = 0x7FFF_0003_0000_1000;
    assert_eq!(
        find_030(&mut mmu, &long(0x7FFF_0000)).frame,
        Some(0x1234_5400)
    );
    // The index in table B is 6.
    assert!(!find_030(&mut mmu, &long(0x0006_0000)).limit);
    assert!(find_030(&mut mmu, &long(0x0005_0000)).limit);
    assert!(!find_030(&mut mmu, &long(0x8006_0000)).limit);
    assert!(find_030(&mut mmu, &long(0x8007_0000)).limit);
    // S, and WP from any level
    let data = long(0x7FFF_0000 | SUPERVISOR_030);
    assert!(find_030(&mut mmu, &data).supervisor_violation);
    let (search, _) = search_030(&mut mmu, &data, target(EXAMPLE, SUPERVISOR, false));
    assert!(!search.supervisor_violation);
    let data = long(0x7FFF_0000 | WRITE_PROTECTED);
    let (search, mut bus) = search_030(&mut mmu, &data, target(EXAMPLE, USER, true));
    assert!(search.write_protected && !search.modified);
    assert_eq!(bus.long(0x2018) & 0xFF, 0x09);
}

#[test]
fn the_68030s_root_pointers() {
    // The index in table A is $00A.
    let mut mmu = mmu_030();
    for (limit, outside) in [
        (0x000A, false),
        (0x0009, true),
        (0x800A, false),
        (0x800B, true),
    ] {
        mmu.registers.user_root = limit << 48 | 0x2_0000_1000;
        assert_eq!(find_030(&mut mmu, &TWO_LEVELS).limit, outside, "{limit:X}");
    }
    // A page descriptor there adds a constant to every address.
    mmu.registers.user_root = 0x7FFF_0001_4000_0000;
    let (search, bus) = search_030(&mut mmu, &[], target(EXAMPLE, USER, false));
    assert_eq!(search.frame, Some(0x40A0_1800));
    assert!(bus.reads.is_empty());
    // The supervisor has its own if SRE is set.
    mmu.registers.supervisor_root = 0x7FFF_0001_5000_0000;
    let supervisor = target(EXAMPLE, SUPERVISOR, false);
    assert_eq!(
        search_030(&mut mmu, &[], supervisor).0.frame,
        Some(0x40A0_1800)
    );
    mmu.registers.tc |= SUPERVISOR_ROOT;
    assert_eq!(
        search_030(&mut mmu, &[], supervisor).0.frame,
        Some(0x50A0_1800)
    );
}

#[test]
fn the_68030_looks_up_the_function_code_and_skips_the_initial_shift() {
    let mut mmu = mmu_030();
    // IS of 8, FCL, and 4 bits for table A.
    mmu.registers.tc = ENABLE_030 | FUNCTION_LOOKUP | 0x00A8_4A00;
    let tables = [(0x1004, 0x3002), (0x3028, 0x2002), TWO_LEVELS[1]];
    let address = 0xFFA0_1A00;
    let (search, bus) = search_030(&mut mmu, &tables, target(address, USER, false));
    assert_eq!(search.frame, Some(0x1234_5400));
    assert_eq!(bus.reads, [0x1004, 0x3028, 0x2018]);
}

#[test]
fn the_68030_has_one_atc_of_22_entries() {
    let mut mmu = mmu_030();
    let search = Search {
        frame: Some(0),
        ..Search::default()
    };
    let page = |n: u32| target(n << 10, USER, false);
    for n in 0..23 {
        let slot = mmu.load(Kind::Mc68030, page(n), &search);
        mmu.touch(Kind::Mc68030, slot);
    }
    let held: Vec<u32> = (0..23)
        .filter(|&n| mmu.find(Kind::Mc68030, page(n)).is_some())
        .collect();
    assert_eq!(held.len(), 22);
    // The last two loaded are the most recent.
    assert!(held.ends_with(&[21, 22]));

    // When the last of them is used, only that one keeps its history.
    let mut mmu = mmu_030();
    for n in 0..22 {
        mmu.load(Kind::Mc68030, page(n), &search);
    }
    for slot in (0..22).rev() {
        mmu.touch(Kind::Mc68030, slot);
    }
    assert_eq!(mmu.load(Kind::Mc68030, page(22), &search), 1);
}

#[test]
fn the_68030_flushes_by_function_code_and_page() {
    let mut mmu = mmu_030();
    let search = Search::default();
    let mut left = |fc, mask, address| {
        mmu.flush_030(0, 0, None);
        for fc in [1, 2, 5, 6] {
            mmu.load(
                Kind::Mc68030,
                target(EXAMPLE, FunctionCode(fc), false),
                &search,
            );
        }
        mmu.flush_030(fc, mask, address);
        [1, 2, 5, 6].map(|fc| {
            let target = target(EXAMPLE, FunctionCode(fc), false);
            mmu.find(Kind::Mc68030, target).is_some()
        })
    };
    assert_eq!(left(5, 7, None), [true, true, false, true]);
    assert_eq!(left(4, 4, None), [true, true, false, false]);
    assert_eq!(left(4, 4, Some(EXAMPLE + 0x400)), [true; 4]);
    assert_eq!(
        left(4, 4, Some(EXAMPLE + 0x1FF)),
        [true, true, false, false]
    );
    assert_eq!(left(0, 0, None), [false; 4]);
}

#[test]
fn the_68030s_transparent_registers() {
    let mut mmu = mmu_030();
    let mut matches = |register, address, fc: u8, write, locked| {
        mmu.registers.data_transparent = [0, register];
        mmu.transparent_030(target(address, FunctionCode(fc), write), locked)
    };
    // $40 to $43, reads, FC 5 only
    let reads = 0x4003_8250;
    assert!(matches(reads, 0x4300_0000, 5, false, false));
    assert!(!matches(reads, 0x4400_0000, 5, false, false));
    assert!(!matches(reads, 0x4300_0000, 1, false, false));
    assert!(!matches(reads, 0x4300_0000, 5, true, false));
    // A read-modify-write access needs RWM (MC68030UM 9.3).
    assert!(!matches(reads, 0x4300_0000, 5, false, true));
    assert!(matches(0x4003_8150, 0x4300_0000, 5, false, true));
    assert!(matches(0x4003_8050, 0x4300_0000, 5, true, false));
    assert!(matches(0x4003_8157, 0x4300_0000, 2, true, false));
    assert!(!matches(0x4003_0157, 0x4300_0000, 2, true, false));
}

// ---- Both, through the processor ----

const CODE: u32 = 0x400;
const STACK: u32 = 0x8000;

const fn handler(vector: u32) -> u32 {
    0x5000 + vector * 0x10
}

/// A processor about to run `words` with addresses below $01000000 left alone
/// and the rest translated: one page at $01000000, with no page after it.
fn machine(variant: CpuVariant, words: &[u16]) -> (Cpu, Physical) {
    let mut bus = Physical::new();
    for vector in 0..64 {
        bus.memory.write_u32(vector * 4, handler(vector)).unwrap();
    }
    for (word, at) in words.iter().zip((CODE..).step_by(2)) {
        bus.memory.write_u16(at, *word).unwrap();
    }
    let mut cpu = Cpu::new(CpuConfig {
        variant,
        fpu: FpuVariant::None,
        prefetch_model: PrefetchModel::Fast,
    });
    let registers = cpu.registers_mut();
    registers.pc = CODE;
    registers.a[7] = STACK;
    registers.a[0] = 0x0100_0010;
    let mmu = cpu.mmu_mut();
    if variant == CpuVariant::Mc68030 {
        mmu.data_transparent[0] = 0x0000_8107;
        mmu.tc = TC_OF_FIGURES;
        mmu.user_root = 0x7FFF_0002_0000_1000;
        bus.memory.write_u32(0x1040, 0x2002).unwrap();
        bus.memory.write_u32(0x2000, 0x0000_9001).unwrap();
    } else {
        mmu.data_transparent[0] = 0x0000_C000;
        mmu.instruction_transparent[0] = 0x0000_C000;
        mmu.tc = ENABLE_040;
        mmu.supervisor_root = 0x1000;
        mmu.user_root = 0x1000;
        // The first entry of the root table is for 32 MB.
        bus.memory.write_u32(0x1000, 0x1802).unwrap();
        bus.memory.write_u32(0x1900, 0x2002).unwrap();
        bus.memory.write_u32(0x2000, 0x0000_9001).unwrap();
    }
    (cpu, bus)
}

const BOTH: [CpuVariant; 2] = [CpuVariant::Mc68030, CpuVariant::Mc68040];

fn page_size(variant: CpuVariant) -> u32 {
    if variant == CpuVariant::Mc68030 {
        0x400
    } else {
        0x1000
    }
}

#[test]
fn an_instruction_starts_again_once_its_page_is_there() {
    for variant in BOTH {
        // MOVE.L D0,-(A0) to a page that is not there
        let (mut cpu, mut bus) = machine(variant, &[0x2100]);
        let page = 0x0100_0000 + page_size(variant);
        cpu.registers_mut().a[0] = page + 8;
        cpu.registers_mut().d[0] = 0x1234_5678;
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().pc, handler(2), "{variant:?}");
        assert_eq!(cpu.registers().a[0], page + 8);
        let sp = cpu.registers().a[7];
        assert_eq!(bus.long(sp + 2), CODE);
        let (address, frame) = if variant == CpuVariant::Mc68030 {
            (0x10, 92)
        } else {
            (0x14, 60)
        };
        assert_eq!(bus.long(sp + address), page + 4);
        assert_eq!(sp, STACK - frame);

        // The handler: map it, flush the ATC and return.
        bus.memory.write_u32(0x2004, 0x0000_A001).unwrap();
        let flush: &[u16] = if variant == CpuVariant::Mc68030 {
            &[0xF000, 0x2400, 0x4E73]
        } else {
            &[0xF518, 0x4E73]
        };
        for (word, at) in flush.iter().zip((handler(2)..).step_by(2)) {
            bus.memory.write_u16(at, *word).unwrap();
        }
        for _ in 0..3 {
            cpu.step(&mut bus).unwrap();
        }
        assert_eq!(cpu.registers().pc, CODE + 2);
        assert_eq!(cpu.registers().a[0], page + 4);
        assert_eq!(cpu.registers().a[7], STACK);
        assert_eq!(bus.long(0xA004), 0x1234_5678);
    }
}

#[test]
fn an_access_to_two_pages_needs_both() {
    for variant in BOTH {
        let size = page_size(variant);
        let (mut cpu, mut bus) = machine(variant, &[0x2080, 0x2210]); // MOVE.L D0,(A0); (A0),D1
        cpu.registers_mut().a[0] = 0x0100_0000 + size - 1;
        cpu.registers_mut().d[0] = 0x1234_5678;
        bus.clear();
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().pc, handler(2));
        assert!(!bus.writes.contains(&(0x9000 + size - 1)));
        if variant == CpuVariant::Mc68040 {
            // MA, ATC, a write of a long to supervisor data
            let sp = cpu.registers().a[7];
            assert_eq!(bus.memory.peek_u16(sp + 6), 0x7008);
            assert_eq!(bus.memory.peek_u16(sp + 12), 0x0C05);
        }

        // Handler maps the second page, flushes guest-side and RTEs back
        // to the straddling instruction (no host flush, no manual PC).
        bus.memory.write_u32(0x2004, 0x0000_B001).unwrap();
        let flush: &[u16] = if variant == CpuVariant::Mc68030 {
            &[0xF000, 0x2400, 0x4E73]
        } else {
            &[0xF518, 0x4E73]
        };
        for (word, at) in flush.iter().zip((handler(2)..).step_by(2)) {
            bus.memory.write_u16(at, *word).unwrap();
        }
        for _ in 0..4 {
            cpu.step(&mut bus).unwrap();
        }
        assert_eq!(cpu.registers().d[1], 0x1234_5678);
        assert_eq!(bus.memory.peek_u16(0x9000 + size - 2), 0x0012);
        assert_eq!(bus.long(0xB000), 0x3456_7800);
    }
}

#[test]
fn a_changed_page_stays_until_the_guest_flushes() {
    for variant in BOTH {
        // MOVE.L (A0),D1; MOVE.L (A0),D2; PFLUSHA; MOVE.L (A0),D3
        let flush_words: &[u16] = if variant == CpuVariant::Mc68030 {
            &[0xF000, 0x2400]
        } else {
            &[0xF518]
        };
        let mut buf = [0x2210, 0x2410, 0, 0, 0x2610];
        buf[2..2 + flush_words.len()].copy_from_slice(flush_words);
        let count = 2 + flush_words.len();
        buf[count] = 0x2610;
        let (mut cpu, mut bus) = machine(variant, &buf[..count + 1]);
        bus.memory.write_u32(0x9010, 0x1111_1111).unwrap();
        bus.memory.write_u32(0xA010, 0x2222_2222).unwrap();
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().d[1], 0x1111_1111, "{variant:?}");
        // Rewrite the page descriptor host-side: ATC must keep the old one.
        bus.memory.write_u32(0x2000, 0x0000_A001).unwrap();
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().d[2], 0x1111_1111, "{variant:?} stale ATC");
        // PFLUSHA (one instruction on both) then MOVE.L (A0),D3.
        for _ in 0..2 {
            cpu.step(&mut bus).unwrap();
        }
        assert_eq!(
            cpu.registers().d[3],
            0x2222_2222,
            "{variant:?} after guest flush"
        );
    }
}

#[test]
fn the_68040s_special_status_word() {
    // M68040UM figure 8-9: the size, the direction, the space and the cause.
    let status = |words: &[u16], address| {
        let (mut cpu, mut bus) = machine(CpuVariant::Mc68040, words);
        cpu.registers_mut().a[0] = address;
        cpu.control.sfc = 3;
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().pc, handler(2));
        bus.memory.peek_u16(cpu.registers().a[7] + 12)
    };
    let absent = 0x0100_1000;
    assert_eq!(status(&[0x1010], absent), 0x0525); // MOVE.B (A0),D0
    assert_eq!(status(&[0x3080], absent), 0x0445); // MOVE.W D0,(A0)
    assert_eq!(status(&[0x4AD0], absent) & 0x0625, 0x0625); // TAS (A0)
    assert_eq!(status(&[0xF620, 0x9000], absent), 0x056D); // MOVE16 (A0)+,(A1)+
                                                           // MOVES in a space that is not translated, and where nothing is
    assert_eq!(status(&[0x0E90, 0x0000], 0xFE00_0000), 0x0113);
}

#[test]
fn the_68040s_ptest_describes_the_page() {
    // PTESTR (A0), PTESTW (A0), PTESTR (A1)
    let (mut cpu, mut bus) = machine(CpuVariant::Mc68040, &[0xF568, 0xF548, 0xF569, 0xF56A]);
    cpu.control.dfc = 5;
    cpu.registers_mut().a[1] = 0x0100_1000;
    cpu.registers_mut().a[2] = 0x0000_1234;
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.mmu().status, 0x9001);
    assert_eq!(bus.long(0x2000), 0x9009);
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.mmu().status, 0x9011);
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.mmu().status, 0);
    // T and R for an address that is transparent
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.mmu().status, 3);

    // With pages of 8 KB, bit 12 is the logical address's.
    let (mut cpu, mut bus) = machine(CpuVariant::Mc68040, &[0xF568]);
    cpu.control.dfc = 5;
    cpu.mmu_mut().tc = PAGES_OF_8K;
    cpu.registers_mut().a[0] = 0x0100_1010;
    bus.memory.write_u32(0x2000, 0xA001).unwrap();
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.mmu().status, 0xB001);

    // A table that nothing answers for
    let (mut cpu, mut bus) = machine(CpuVariant::Mc68040, &[0xF568]);
    cpu.control.dfc = 5;
    cpu.mmu_mut().supervisor_root = 0xFE00_0000;
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.mmu().status, 1 << 11);
}

#[test]
fn the_68030s_ptest_stops_at_a_level() {
    // PTESTR #5,(A0),#level,A1
    let run = |level: u16, setup: fn(&mut Cpu, &mut Physical)| {
        let command = 0x8335 | level << 10;
        let (mut cpu, mut bus) = machine(CpuVariant::Mc68030, &[0xF010, command]);
        setup(&mut cpu, &mut bus);
        let before = [bus.long(0x1040), bus.long(0x2000)];
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().pc, CODE + 4);
        // It leaves no history.
        assert_eq!([bus.long(0x1040), bus.long(0x2000)], before);
        (cpu.mmu().status, cpu.registers().a[1])
    };
    assert_eq!(run(7, |_, _| {}), (2, 0x2000));
    assert_eq!(run(1, |_, _| {}), (1, 0x1040));
    let absent: fn(&mut Cpu, &mut Physical) = |cpu, _| cpu.registers_mut().a[0] += 0x400;
    assert_eq!(run(7, absent), (0x0402, 0x2004));
    let protected: fn(&mut Cpu, &mut Physical) =
        |_, bus| bus.memory.write_u32(0x2000, 0x9015).unwrap();
    assert_eq!(run(7, protected), (0x0A02, 0x2000));
    let no_table: fn(&mut Cpu, &mut Physical) =
        |_, bus| bus.memory.write_u32(0x1040, 0xFE00_0002).unwrap();
    assert_eq!(run(7, no_table).0, 0x8401);
    let limited: fn(&mut Cpu, &mut Physical) =
        |cpu, _| cpu.mmu_mut().user_root = 0x000F_0002_0000_1000;
    assert_eq!(run(7, limited).0, 0x4400);
}

#[test]
fn the_68030s_ptest_of_the_atc_and_pload() {
    // PTESTR #5,(A0),#0; PLOADW #5,(A0); PTESTR again; PFLUSH #5,#7,(A0); again
    let test = 0x8215;
    let words = [
        0xF010, test, 0xF010, 0x2015, 0xF010, test, 0xF010, 0x38F5, 0xF010, test,
    ];
    let (mut cpu, mut bus) = machine(CpuVariant::Mc68030, &words);
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.mmu().status, 0x0400);
    cpu.step(&mut bus).unwrap();
    assert_eq!(bus.long(0x2000), 0x9019);
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.mmu().status, 0x0200);
    cpu.step(&mut bus).unwrap();
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.mmu().status, 0x0400);
    cpu.registers_mut().a[0] = 0x4000;
    cpu.registers_mut().pc = CODE;
    cpu.step(&mut bus).unwrap();
    assert_eq!(cpu.mmu().status, 0x0040);
}
