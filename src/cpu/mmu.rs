//! The memory management units of the 68030 and the 68040: their registers,
//! the caches of translations (ATCs) and the searches of the tables.
//!
//! [`Paged`] is a bus as a program sees it, with logical addresses. Written from
//! section 9 of the MC68030 User's Manual (MC68030UM) and section 3 of the
//! M68040 User's Manual (M68040UM).

use crate::bus::{AccessSize, Bus, BusError, FunctionCode};

/// The registers that control the translation of addresses.
///
/// `PMOVE` reaches them on the 68030, and `MOVEC` on the 68040.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct MmuRegisters {
    /// Translation control: `TC`.
    pub tc: u32,
    /// `TT0` and `TT1` of the 68030, `DTT0` and `DTT1` of the 68040.
    pub data_transparent: [u32; 2],
    /// `ITT0` and `ITT1` (68040).
    pub instruction_transparent: [u32; 2],
    /// The tables of user accesses: `CRP`, or the 32 bits of the 68040's `URP`.
    pub user_root: u64,
    /// The tables of supervisor accesses: `SRP`, 32 bits on the 68040.
    pub supervisor_root: u64,
    /// What the last `PTEST` found: `MMUSR`.
    pub status: u32,
}

impl MmuRegisters {
    const NONE: Self = Self {
        tc: 0,
        data_transparent: [0; 2],
        instruction_transparent: [0; 2],
        user_root: 0,
        supervisor_root: 0,
        status: 0,
    };
}

/// `E` of the 68030's `TC`.
pub(super) const ENABLE_030: u32 = 1 << 31;
/// `SRE`: supervisor accesses have tables of their own.
const SUPERVISOR_ROOT: u32 = 1 << 25;
/// `FCL`: the function code is the first index.
const FUNCTION_LOOKUP: u32 = 1 << 24;
/// `E` of the 68040's `TC`.
const ENABLE_040: u32 = 1 << 15;
/// `P` of the 68040's `TC`: pages of 8 KB rather than 4.
const LARGE_PAGES: u32 = 1 << 14;
/// `E` of a transparent translation register.
const ENABLE_BLOCK: u32 = 1 << 15;
/// `W` of the 68040's: the block is write-protected.
const PROTECT_BLOCK: u32 = 1 << 2;

/// Bits of a descriptor in either processor's tables.
const WRITE_PROTECTED: u32 = 1 << 2;
const USED: u32 = 1 << 3;
const MODIFIED: u32 = 1 << 4;
/// `S` of a long descriptor of the 68030, in its first long word.
const SUPERVISOR_030: u32 = 1 << 8;
/// `S` of a page descriptor of the 68040.
const SUPERVISOR_040: u32 = 1 << 7;
/// `G`, also of the 68040.
const GLOBAL: u32 = 1 << 10;
/// What `MMUSR` takes from a page descriptor: `G`, `U1`, `U0`, `S`, `CM`, `M`.
const PAGE_ATTRIBUTES: u32 = 0x07F0;

/// One cached translation.
#[derive(Clone, Copy, Debug)]
struct Entry {
    /// The logical page.
    page: u32,
    /// Where it is.
    frame: u32,
    /// The function code it is for. The 68040 compares only `FC2`.
    fc: u8,
    valid: bool,
    /// The 68030's history bit.
    recent: bool,
    /// There is no page: an access has a bus error.
    fault: bool,
    write_protected: bool,
    modified: bool,
    global: bool,
}

impl Entry {
    const NONE: Self = Self {
        page: 0,
        frame: 0,
        fc: 0,
        valid: false,
        recent: false,
        fault: false,
        write_protected: false,
        modified: false,
        global: false,
    };
}

/// Entries of the 68030's ATC.
const ENTRIES_030: usize = 22;
/// Entries in each of the 68040's ATCs, sixteen sets of four.
const ENTRIES_040: usize = 64;
const WAYS: usize = 4;

/// Which MMU, as they have little in common.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kind {
    Mc68030,
    Mc68040,
}

/// Why the last access that failed did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Failure {
    /// The MMU refused it, and nothing on the bus.
    pub translation: bool,
    /// It did so for the second of two pages.
    pub second_page: bool,
}

impl Failure {
    pub(super) const NONE: Self = Self {
        translation: false,
        second_page: false,
    };
}

/// What a search of the tables came to.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Search {
    /// Where the page is, if there is one.
    pub frame: Option<u32>,
    /// The address of the last descriptor that was read.
    pub descriptor: u32,
    /// How many descriptors were read.
    pub levels: u8,
    /// An access to the tables had a bus error.
    pub bus_error: bool,
    /// A descriptor says that there is nothing further.
    pub invalid: bool,
    /// An index was outside the limits of its table.
    pub limit: bool,
    /// Only the supervisor has access, and this was a user's.
    pub supervisor_violation: bool,
    pub write_protected: bool,
    pub modified: bool,
    /// The attributes in the 68040's page descriptor.
    pub attributes: u32,
}

/// What to search the tables for.
#[derive(Clone, Copy, Debug)]
pub(super) struct Target {
    pub address: u32,
    pub fc: u8,
    /// For a write, or the read of a read-modify-write access.
    pub write: bool,
}

#[derive(Clone, Debug)]
pub(super) struct Mmu {
    pub registers: MmuRegisters,
    /// The 68030 uses the first 22. The 68040's data ATC is the first half, and
    /// its instruction ATC the second.
    entries: [Entry; 2 * ENTRIES_040],
    /// Which way each of the 68040's ATCs replaces next.
    counters: [u8; 2],
    pub failure: Failure,
}

impl Mmu {
    pub(super) const fn new() -> Self {
        Self {
            registers: MmuRegisters::NONE,
            entries: [Entry::NONE; 2 * ENTRIES_040],
            counters: [0; 2],
            failure: Failure::NONE,
        }
    }

    /// Turn translation off, as a reset does. It leaves the rest, and the ATCs,
    /// for software to clear (MC68030UM 9.7.5, M68040UM 3.6).
    pub(super) fn reset(&mut self) {
        self.registers.tc &= !(ENABLE_030 | ENABLE_040);
        let data = self.registers.data_transparent.iter_mut();
        for register in data.chain(&mut self.registers.instruction_transparent) {
            *register &= !ENABLE_BLOCK;
        }
        self.failure = Failure::NONE;
    }

    /// Whether any address is translated, or any access refused.
    #[inline]
    pub(super) const fn active(&self, kind: Kind) -> bool {
        const PROTECT: u32 = ENABLE_BLOCK | PROTECT_BLOCK;
        let MmuRegisters {
            tc,
            data_transparent: [data0, data1],
            instruction_transparent: [instruction0, instruction1],
            ..
        } = self.registers;
        match kind {
            Kind::Mc68030 => tc & ENABLE_030 != 0,
            Kind::Mc68040 => {
                tc & ENABLE_040 != 0
                    || data0 & PROTECT == PROTECT
                    || data1 & PROTECT == PROTECT
                    || instruction0 & PROTECT == PROTECT
                    || instruction1 & PROTECT == PROTECT
            }
        }
    }

    /// Bits of an address below the page number.
    const fn page_shift(&self, kind: Kind) -> u32 {
        match kind {
            Kind::Mc68030 => {
                let shift = (self.registers.tc >> 20) & 15;
                // The sizes below 256 bytes are reserved.
                if shift < 8 {
                    8
                } else {
                    shift
                }
            }
            Kind::Mc68040 if self.registers.tc & LARGE_PAGES != 0 => 13,
            Kind::Mc68040 => 12,
        }
    }

    /// The bits of an address that are the same throughout a page.
    pub(super) const fn page_mask(&self, kind: Kind) -> u32 {
        u32::MAX << self.page_shift(kind)
    }

    /// The entries that can hold the translation of `target`.
    fn slots(&self, kind: Kind, target: Target) -> core::ops::Range<usize> {
        match kind {
            Kind::Mc68030 => 0..ENTRIES_030,
            Kind::Mc68040 => {
                let set = (target.address >> self.page_shift(kind)) as usize & 15;
                let start = unit(target.fc) * ENTRIES_040 + set * WAYS;
                start..start + WAYS
            }
        }
    }

    /// The entry that translates `target`.
    fn find(&self, kind: Kind, target: Target) -> Option<usize> {
        let page = target.address & self.page_mask(kind);
        let tag = tag(kind, target.fc);
        self.slots(kind, target).find(|&slot| {
            let entry = &self.entries[slot];
            entry.valid && entry.page == page && entry.fc == tag
        })
    }

    /// Keep what a search found.
    fn load(&mut self, kind: Kind, target: Target, search: &Search) -> usize {
        let slots = self.slots(kind, target);
        let free = slots
            .clone()
            .find(|&slot| !self.entries[slot].valid)
            .unwrap_or_else(|| match kind {
                // One of them has no history: `touch` sees to that.
                Kind::Mc68030 => slots
                    .clone()
                    .find(|&slot| !self.entries[slot].recent)
                    .unwrap_or(0),
                Kind::Mc68040 => slots.start + usize::from(self.counters[unit(target.fc)]) % WAYS,
            });
        self.entries[free] = Entry {
            page: target.address & self.page_mask(kind),
            frame: search.frame.unwrap_or(0),
            fc: tag(kind, target.fc),
            valid: true,
            recent: false,
            fault: search.frame.is_none() || search.supervisor_violation,
            write_protected: search.write_protected,
            modified: search.modified,
            global: search.attributes & GLOBAL != 0,
        };
        free
    }

    /// Note a use of the entry, for the choice of one to replace.
    fn touch(&mut self, kind: Kind, slot: usize) {
        match kind {
            Kind::Mc68030 => {
                if self.entries[slot].recent {
                    return;
                }
                self.entries[slot].recent = true;
                let atc = &mut self.entries[..ENTRIES_030];
                if atc.iter().all(|entry| entry.recent) {
                    for (other, entry) in atc.iter_mut().enumerate() {
                        entry.recent = other == slot;
                    }
                }
            }
            Kind::Mc68040 => {
                let counter = &mut self.counters[slot / ENTRIES_040];
                *counter = counter.wrapping_add(1);
            }
        }
    }

    /// Drop the 68030's entries for the function codes that are like `fc` in
    /// the bits of `mask`, or only that for the page of `address`.
    pub(super) fn flush_030(&mut self, fc: u8, mask: u8, address: Option<u32>) {
        let page_mask = self.page_mask(Kind::Mc68030);
        for entry in &mut self.entries {
            let on_page = address.map_or(true, |address| address & page_mask == entry.page);
            if on_page && (entry.fc ^ fc) & mask & 7 == 0 {
                entry.valid = false;
            }
        }
    }

    /// Drop the 68040's entries, in both ATCs, for the page of `address` if
    /// there is one, and keep those of global pages if `keep_global`.
    pub(super) fn flush_040(&mut self, fc: u8, address: Option<u32>, keep_global: bool) {
        let page_mask = self.page_mask(Kind::Mc68040);
        for entry in &mut self.entries {
            let selected = address.map_or(true, |address| {
                address & page_mask == entry.page && tag(Kind::Mc68040, fc) == entry.fc
            });
            if selected && !(keep_global && entry.global) {
                entry.valid = false;
            }
        }
    }

    /// `MMUSR` after a `PTEST` of the 68030's ATC, level 0 (MC68030UM, table
    /// 9-3).
    pub(super) fn test_atc(&self, target: Target) -> u32 {
        if self.transparent_030(target, false) {
            return 1 << 6;
        }
        match self.find(Kind::Mc68030, target) {
            None => 1 << 10,
            Some(slot) => {
                let entry = &self.entries[slot];
                (if entry.fault { 1 << 15 | 1 << 10 } else { 0 })
                    | u32::from(entry.write_protected) << 11
                    | u32::from(entry.modified) << 9
            }
        }
    }

    /// Whether one of the 68030's transparent translation registers has the
    /// address (MC68030UM 9.3). `locked` is for a read-modify-write access,
    /// which only a register that ignores the direction matches.
    fn transparent_030(&self, target: Target, locked: bool) -> bool {
        self.registers.data_transparent.iter().any(|&register| {
            let ignores_direction = register & 1 << 8 != 0;
            let for_reads = register & 1 << 9 != 0;
            let code = u32::from(target.fc);
            register & ENABLE_BLOCK != 0
                && (target.address ^ register) >> 24 & !(register >> 16) & 0xFF == 0
                && (code ^ register >> 4) & !register & 7 == 0
                && (ignores_direction || !locked && for_reads != target.write)
        })
    }

    /// The 68040's transparent translation register for the address, if one has
    /// it (M68040UM 3.1.3).
    pub(super) fn transparent_040(&self, target: Target) -> Option<u32> {
        let registers = if unit(target.fc) == 0 {
            self.registers.data_transparent
        } else {
            self.registers.instruction_transparent
        };
        registers.into_iter().find(|register| {
            let ignores_mode = register & 1 << 14 != 0;
            let for_supervisor = register & 1 << 13 != 0;
            register & ENABLE_BLOCK != 0
                && (target.address ^ register) >> 24 & !(register >> 16) & 0xFF == 0
                && (ignores_mode || for_supervisor == (target.fc & 4 != 0))
        })
    }
}

/// Which of the 68040's ATCs a function code uses: 0 is data, 1 instructions.
const fn unit(fc: u8) -> usize {
    (fc >> 1 & 1) as usize
}

/// The part of the function code that an ATC compares.
const fn tag(kind: Kind, fc: u8) -> u8 {
    match kind {
        Kind::Mc68030 => fc & 7,
        Kind::Mc68040 => fc & 4,
    }
}

/// `width` bits of `address`, below the `taken` highest.
fn field(address: u32, taken: u32, width: u32) -> u32 {
    let below = 32u32.saturating_sub(taken + width);
    address.checked_shr(below).unwrap_or(0) & !(u32::MAX << width)
}

/// Whether `index` is outside the limit in the first long word of a long
/// descriptor or a root pointer.
fn out_of_bounds(word: u32, index: u32) -> bool {
    let limit = word >> 16 & 0x7FFF;
    if word >> 31 != 0 {
        index < limit
    } else {
        index > limit
    }
}

/// A bus on the far side of an MMU: it takes logical addresses.
pub(super) struct Paged<'a, B: Bus> {
    pub mmu: &'a mut Mmu,
    pub bus: &'a mut B,
    pub kind: Kind,
    /// The read and write are parts of one indivisible access.
    pub locked: bool,
}

impl<B: Bus> Paged<'_, B> {
    /// The physical address for an access.
    fn translate(&mut self, address: u32, fc: FunctionCode, write: bool) -> Result<u32, BusError> {
        let target = Target {
            address,
            fc: fc.0,
            write: write || self.locked,
        };
        let transparent = match self.kind {
            // The CPU space is never translated.
            Kind::Mc68030 => {
                let as_cycle = Target { write, ..target };
                self.mmu.registers.tc & ENABLE_030 == 0
                    || fc == FunctionCode::CPU
                    || self.mmu.transparent_030(as_cycle, self.locked)
            }
            // Nor are the spaces that only MOVES reaches (M68040UM 3.2.5).
            Kind::Mc68040 if matches!(fc.0 & 3, 0 | 3) => true,
            Kind::Mc68040 => match self.mmu.transparent_040(target) {
                // That is not a fault of the ATC.
                Some(register) if register & PROTECT_BLOCK != 0 && target.write => {
                    return Err(BusError::bus(address));
                }
                Some(_) => true,
                None => self.mmu.registers.tc & ENABLE_040 == 0,
            },
        };
        if transparent {
            return Ok(address);
        }
        // What is found at first may still have to be marked as modified.
        for _ in 0..2 {
            let slot = match self.mmu.find(self.kind, target) {
                Some(slot) => slot,
                None => self.look_up(target),
            };
            let entry = self.mmu.entries[slot];
            if entry.fault || target.write && entry.write_protected {
                return Err(self.refused(address));
            }
            if !target.write || entry.modified {
                self.mmu.touch(self.kind, slot);
                return Ok(entry.frame | address & !self.mmu.page_mask(self.kind));
            }
            self.mmu.entries[slot].valid = false;
        }
        Err(self.refused(address))
    }

    fn refused(&mut self, address: u32) -> BusError {
        self.mmu.failure.translation = true;
        BusError::bus(address)
    }

    /// Search the tables for `target` as an access does, and load the ATC.
    fn look_up(&mut self, target: Target) -> usize {
        let search = self.search(target, true, u8::MAX);
        self.mmu.load(self.kind, target, &search)
    }

    /// Load the ATC with a new translation of `target`, in place of one that is
    /// there, and say what the search found.
    pub(super) fn preload(&mut self, target: Target) -> Search {
        if let Some(slot) = self.mmu.find(self.kind, target) {
            self.mmu.entries[slot].valid = false;
        }
        let search = self.search(target, true, u8::MAX);
        self.mmu.load(self.kind, target, &search);
        search
    }

    /// Search the tables for `target`, reading `levels` descriptors at most. With
    /// `history`, mark those on the way as used and the page as modified.
    pub(super) fn search(&mut self, target: Target, history: bool, levels: u8) -> Search {
        let mut search = Search::default();
        // An error leaves what the search had got to.
        let found = match self.kind {
            Kind::Mc68030 => self.search_030(target, history, levels, &mut search),
            Kind::Mc68040 => self.search_040(target, history, &mut search),
        };
        match found {
            Ok(frame) => {
                let mask = self.mmu.page_mask(self.kind);
                search.frame = frame.map(|frame| frame & mask);
            }
            Err(_) => search.bus_error = true,
        }
        search
    }

    fn read_table(&mut self, address: u32) -> Result<u32, BusError> {
        self.bus.read_u32_fc(address, FunctionCode::SUPERVISOR_DATA)
    }

    /// Set history bits in a descriptor that does not have them yet.
    fn mark(&mut self, address: u32, descriptor: u32, bits: u32) -> Result<(), BusError> {
        if descriptor & bits == bits {
            return Ok(());
        }
        let fc = FunctionCode::SUPERVISOR_DATA;
        self.bus.write_u32_fc(address, descriptor | bits, fc)
    }

    /// Read the descriptor at `address`, whose second long word is its address
    /// field if it is `long`.
    fn descriptor_030(
        &mut self,
        address: u32,
        long: bool,
        search: &mut Search,
    ) -> Result<(u32, u32), BusError> {
        let first = self.read_table(address)?;
        let last = if long {
            self.read_table(address.wrapping_add(4))?
        } else {
            first
        };
        search.descriptor = address;
        search.levels += 1;
        Ok((first, last))
    }

    /// Add the protection of the descriptor just read to what was met before,
    /// and mark it: a page as modified too, for a write that is allowed.
    fn protect_030(
        &mut self,
        first: u32,
        long: bool,
        target: Target,
        history: bool,
        search: &mut Search,
    ) -> Result<(), BusError> {
        search.write_protected |= first & WRITE_PROTECTED != 0;
        search.supervisor_violation |= long && first & SUPERVISOR_030 != 0 && target.fc & 4 == 0;
        let page = first & 3 == 1;
        let mut bits = USED;
        if page {
            search.modified = first & MODIFIED != 0;
            if target.write && !search.write_protected {
                bits |= MODIFIED;
            }
        }
        if !history || search.supervisor_violation {
            return Ok(());
        }
        search.modified |= bits & MODIFIED != 0;
        self.mark(search.descriptor, first, bits)
    }

    /// The 68030's search (MC68030UM 9.5).
    fn search_030(
        &mut self,
        target: Target,
        history: bool,
        levels: u8,
        search: &mut Search,
    ) -> Result<Option<u32>, BusError> {
        let Target { address, fc, .. } = target;
        let registers = self.mmu.registers;
        let tc = registers.tc;
        let root = if tc & SUPERVISOR_ROOT != 0 && fc & 4 != 0 {
            registers.supervisor_root
        } else {
            registers.user_root
        };
        let widths = [tc >> 12 & 15, tc >> 8 & 15, tc >> 4 & 15, tc & 15];
        // The fields after one of no width are not used.
        let depth = widths.iter().take_while(|&&width| width != 0).count();
        let mut used = 0;
        let mut taken = tc >> 16 & 15;

        let head = (root >> 32) as u32;
        let mut table = root as u32 & !15;
        let mut kind = head & 3;
        let mut by_function = tc & FUNCTION_LOOKUP != 0;
        let mut limit = if by_function { None } else { Some(head) };
        let unused = |taken: u32| address & u32::MAX.checked_shr(taken).unwrap_or(0);
        match kind {
            0 => {
                search.invalid = true;
                return Ok(None);
            }
            1 => {
                // No tables: the whole address space is moved. The limit counts
                // with a lookup by function code too (MC68030UM 9.7.1).
                search.limit = out_of_bounds(head, field(address, taken, widths[0]));
                let frame = table.wrapping_add(unused(taken));
                return Ok((!search.limit).then_some(frame));
            }
            _ => {}
        }
        while search.levels < levels {
            let index = if by_function {
                by_function = false;
                u32::from(fc)
            } else if used < depth {
                let width = widths[used];
                let index = field(address, taken, width);
                if limit.is_some_and(|limit| out_of_bounds(limit, index)) {
                    search.limit = true;
                    return Ok(None);
                }
                used += 1;
                taken += width;
                index
            } else {
                // Only a TC that the hardware would have refused has no fields.
                return Ok(None);
            };
            let mut long = kind == 3;
            let at = table.wrapping_add(index << if long { 3 } else { 2 });
            let (mut first, mut last) = self.descriptor_030(at, long, search)?;
            if used == depth && first & 2 != 0 {
                // The bottom of the tree has the address of a page descriptor
                // in place of one.
                if search.levels >= levels {
                    return Ok(None);
                }
                long = first & 3 == 3;
                (first, last) = self.descriptor_030(last & !3, long, search)?;
                if first & 3 != 1 {
                    search.invalid = true;
                    return Ok(None);
                }
            }
            match first & 3 {
                0 => {
                    search.invalid = true;
                    return Ok(None);
                }
                1 => {
                    let next = widths.get(used).copied().unwrap_or(0);
                    if long && used < depth && out_of_bounds(first, field(address, taken, next)) {
                        search.limit = true;
                        return Ok(None);
                    }
                    self.protect_030(first, long, target, history, search)?;
                    // A page descriptor above the bottom maps all that the
                    // fields below it would have selected.
                    return Ok(Some((last & !0xFF).wrapping_add(unused(taken))));
                }
                next => {
                    self.protect_030(first, long, target, history, search)?;
                    limit = if long { Some(first) } else { None };
                    table = last & !15;
                    kind = next;
                }
            }
        }
        Ok(None)
    }

    /// The 68040's search (M68040UM 3.2).
    fn search_040(
        &mut self,
        target: Target,
        history: bool,
        search: &mut Search,
    ) -> Result<Option<u32>, BusError> {
        let Target { address, fc, .. } = target;
        let registers = self.mmu.registers;
        let root = if fc & 4 != 0 {
            registers.supervisor_root
        } else {
            registers.user_root
        };
        let mut table = root as u32 & !0x1FF;
        for shift in [25, 18] {
            let at = table | (address >> shift & 0x7F) << 2;
            let descriptor = self.read_table(at)?;
            if descriptor & 2 == 0 {
                return Ok(None);
            }
            search.write_protected |= descriptor & WRITE_PROTECTED != 0;
            if history {
                self.mark(at, descriptor, USED)?;
            }
            table = descriptor & !0x1FF;
            // The tables of pages are smaller, so their addresses are longer.
            if shift == 18 {
                table = descriptor;
            }
        }
        let mut at = if registers.tc & LARGE_PAGES != 0 {
            table & !0x7F | (address >> 13 & 0x1F) << 2
        } else {
            table & !0xFF | (address >> 12 & 0x3F) << 2
        };
        let mut page = self.read_table(at)?;
        if page & 3 == 2 {
            at = page & !3;
            page = self.read_table(at)?;
        }
        if page & 1 == 0 {
            return Ok(None);
        }
        search.write_protected |= page & WRITE_PROTECTED != 0;
        search.supervisor_violation = page & SUPERVISOR_040 != 0 && fc & 4 == 0;
        let allowed = !search.write_protected && !search.supervisor_violation;
        if history {
            let bits = if target.write && allowed {
                USED | MODIFIED
            } else {
                USED
            };
            self.mark(at, page, bits)?;
            page |= bits;
        }
        search.modified = page & MODIFIED != 0;
        search.attributes = page & PAGE_ATTRIBUTES;
        Ok(Some(page))
    }

    /// Where the second page starts, for an access to more than one.
    fn boundary(&self, address: u32, size: AccessSize) -> Option<u32> {
        let mask = self.mmu.page_mask(self.kind);
        let last = address.wrapping_add(size.bytes() - 1);
        ((address ^ last) & mask != 0).then_some(last & mask)
    }

    /// Where the parts of an access are that goes over a page boundary: the
    /// physical address of its start, and that of the second page.
    fn both_pages(
        &mut self,
        address: u32,
        boundary: u32,
        fc: FunctionCode,
        write: bool,
    ) -> Result<(u32, u32), BusError> {
        // Nothing is transferred unless both are there.
        let first = self.translate(address, fc, write)?;
        let second = self.translate(boundary, fc, write);
        self.mmu.failure.second_page = second.is_err();
        Ok((first, second?))
    }

    /// Read an operand.
    pub(super) fn read(
        &mut self,
        address: u32,
        size: AccessSize,
        fc: FunctionCode,
    ) -> Result<u32, BusError> {
        let Some(boundary) = self.boundary(address, size) else {
            let physical = self.translate(address, fc, false)?;
            let value = match size {
                AccessSize::Byte => self.bus.read_u8_fc(physical, fc).map(u32::from),
                AccessSize::Word => self.bus.read_u16_fc(physical, fc).map(u32::from),
                AccessSize::Long => self.bus.read_u32_fc(physical, fc),
            };
            return value.map_err(|error| at(address, error));
        };
        let (first, second) = self.both_pages(address, boundary, fc, false)?;
        let before = boundary.wrapping_sub(address);
        let mut value = 0;
        for offset in 0..size.bytes() {
            let physical = if offset < before {
                first + offset
            } else {
                second + (offset - before)
            };
            let byte = self.bus.read_u8_fc(physical, fc);
            value = value << 8 | u32::from(byte.map_err(|error| at(address, error))?);
        }
        Ok(value)
    }

    /// Write an operand.
    pub(super) fn write(
        &mut self,
        address: u32,
        size: AccessSize,
        value: u32,
        fc: FunctionCode,
    ) -> Result<(), BusError> {
        let Some(boundary) = self.boundary(address, size) else {
            let physical = self.translate(address, fc, true)?;
            let written = match size {
                AccessSize::Byte => self.bus.write_u8_fc(physical, value as u8, fc),
                AccessSize::Word => self.bus.write_u16_fc(physical, value as u16, fc),
                AccessSize::Long => self.bus.write_u32_fc(physical, value, fc),
            };
            return written.map_err(|error| at(address, error));
        };
        let (first, second) = self.both_pages(address, boundary, fc, true)?;
        let before = boundary.wrapping_sub(address);
        for offset in 0..size.bytes() {
            let physical = if offset < before {
                first + offset
            } else {
                second + (offset - before)
            };
            let byte = (value >> (8 * (size.bytes() - 1 - offset))) as u8;
            let written = self.bus.write_u8_fc(physical, byte, fc);
            written.map_err(|error| at(address, error))?;
        }
        Ok(())
    }

    /// [`Bus::tas`] at a logical address.
    pub(super) fn test_and_set(&mut self, address: u32, fc: FunctionCode) -> Result<u8, BusError> {
        let physical = self.translate(address, fc, true)?;
        let value = self.bus.tas(physical, fc);
        value.map_err(|error| at(address, error))
    }
}

/// `error` as the program sees it, at its own address.
fn at(address: u32, error: BusError) -> BusError {
    BusError {
        address: Some(address),
        ..error
    }
}

/// For the exception frames. An access with no function code is the
/// supervisor's to data.
impl<B: Bus> Bus for Paged<'_, B> {
    fn read_u8(&mut self, address: u32) -> Result<u8, BusError> {
        self.read_u8_fc(address, FunctionCode::SUPERVISOR_DATA)
    }
    fn read_u16(&mut self, address: u32) -> Result<u16, BusError> {
        self.read_u16_fc(address, FunctionCode::SUPERVISOR_DATA)
    }
    fn read_u32(&mut self, address: u32) -> Result<u32, BusError> {
        self.read_u32_fc(address, FunctionCode::SUPERVISOR_DATA)
    }
    fn write_u8(&mut self, address: u32, value: u8) -> Result<(), BusError> {
        self.write_u8_fc(address, value, FunctionCode::SUPERVISOR_DATA)
    }
    fn write_u16(&mut self, address: u32, value: u16) -> Result<(), BusError> {
        self.write_u16_fc(address, value, FunctionCode::SUPERVISOR_DATA)
    }
    fn write_u32(&mut self, address: u32, value: u32) -> Result<(), BusError> {
        self.write_u32_fc(address, value, FunctionCode::SUPERVISOR_DATA)
    }
    fn read_u8_fc(&mut self, address: u32, fc: FunctionCode) -> Result<u8, BusError> {
        Ok(self.read(address, AccessSize::Byte, fc)? as u8)
    }
    fn read_u16_fc(&mut self, address: u32, fc: FunctionCode) -> Result<u16, BusError> {
        Ok(self.read(address, AccessSize::Word, fc)? as u16)
    }
    fn read_u32_fc(&mut self, address: u32, fc: FunctionCode) -> Result<u32, BusError> {
        self.read(address, AccessSize::Long, fc)
    }
    fn write_u8_fc(&mut self, address: u32, value: u8, fc: FunctionCode) -> Result<(), BusError> {
        self.write(address, AccessSize::Byte, value.into(), fc)
    }
    fn write_u16_fc(&mut self, address: u32, value: u16, fc: FunctionCode) -> Result<(), BusError> {
        self.write(address, AccessSize::Word, value.into(), fc)
    }
    fn write_u32_fc(&mut self, address: u32, value: u32, fc: FunctionCode) -> Result<(), BusError> {
        self.write(address, AccessSize::Long, value, fc)
    }
}

#[cfg(test)]
mod tests;
