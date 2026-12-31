//! How long each 68020 instruction takes, from M68020UM section 8.2.
//!
//! The manual gives a best, a cache and a worst case. The cache case is the
//! time with every word of the instruction in the cache and nothing to share it
//! with. The best case is less by what can run while the instruction before is
//! still writing, its *head*. The worst case adds the fetches of the instruction
//! stream, which [`super::pipeline`] works out for itself; only where a change of
//! flow starts to refill the pipe comes from it.
//!
//! The manual does not say when an instruction is done with the processor while
//! its last write goes on, its *tail*. M68030UM section 11.6 does, for that
//! processor, whose write is a clock shorter. Both tails that the 68020 manual's
//! worked examples show are the 68030's and that clock.

use super::exceptions::Exception;
use super::pipeline::Activity;

/// What an instruction or an exception costs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Cost {
    /// Clocks with everything in the cache.
    pub cached: u32,
    /// How many of them can run while the instruction before is still writing.
    pub head: u32,
    /// Clocks before the first operand is read.
    pub lead: u32,
    /// How long the last write goes on once the processor is done.
    pub tail: u32,
    /// Clocks before the pipe is refilled, if it is.
    pub refill: Option<u32>,
    /// What the floating-point coprocessor does meanwhile.
    pub coprocessor: Option<Coprocessor>,
}

/// The time an instruction has the 68881 or 68882 for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Coprocessor {
    /// Clocks until the main processor can go on.
    pub head: u32,
    /// Clocks until the operation is complete.
    pub total: u32,
    /// How many of those another floating-point instruction can start in.
    pub tail: u32,
}

/// Best case, cache case.
type Clocks = (u16, u16);

/// The addressing modes as the manual's tables have them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Form {
    Dn,
    An,
    Indirect,
    PostInc,
    PreDec,
    Disp16,
    AbsW,
    AbsL,
    ImmWord,
    ImmLong,
    Index,
    /// A full extension word: how many words of base displacement, whether a
    /// base and an index are both there, and the memory indirection with how
    /// many words of outer displacement.
    Full {
        base: u8,
        both: bool,
        outer: Option<u8>,
    },
}

impl Form {
    /// The mode in a 6-bit field, with the next extension word of `words` if it
    /// has one.
    fn decode(field: u16, long: bool, words: &mut &[u16]) -> Self {
        match (field >> 3 & 7, field & 7) {
            (0, _) => Self::Dn,
            (1, _) => Self::An,
            (2, _) => Self::Indirect,
            (3, _) => Self::PostInc,
            (4, _) => Self::PreDec,
            (5, _) | (7, 2) => Self::Disp16,
            (7, 0) => Self::AbsW,
            (7, 1) => Self::AbsL,
            (6, _) | (7, 3) => {
                let word = words.first().copied().unwrap_or(0);
                *words = words.get(1..).unwrap_or(&[]);
                Self::index(word)
            }
            _ if long => Self::ImmLong,
            _ => Self::ImmWord,
        }
    }

    const fn index(word: u16) -> Self {
        if word & 0x0100 == 0 {
            return Self::Index;
        }
        Self::Full {
            base: displacement_words(word >> 4),
            both: word & 0x00C0 == 0,
            outer: match word & 3 {
                0 => None,
                _ => Some(displacement_words(word)),
            },
        }
    }

    /// Reads that work out the address.
    const fn indirections(self) -> u32 {
        matches!(self, Self::Full { outer: Some(_), .. }) as u32
    }

    const fn is_memory(self) -> bool {
        !matches!(self, Self::Dn | Self::An | Self::ImmWord | Self::ImmLong)
    }
}

/// The words that a size field of a full extension word stands for: 1 is null,
/// 2 a word and 3 a long.
const fn displacement_words(field: u16) -> u8 {
    match field & 3 {
        2 => 1,
        3 => 2,
        _ => 0,
    }
}

/// Table 8.2.1, fetch effective address.
fn fetch(form: Form) -> Clocks {
    match form {
        Form::Dn | Form::An => (0, 0),
        Form::Indirect | Form::AbsW | Form::AbsL => (3, 4),
        Form::PostInc => (4, 4),
        Form::PreDec | Form::Disp16 => (3, 5),
        Form::ImmWord => (0, 2),
        Form::ImmLong => (0, 4),
        Form::Index => (4, 7),
        Form::Full { base, both, outer } => {
            let (best, cached) = match (outer, base) {
                (None, 0) => (4, 7),
                (None, 1) if both => (4, 7),
                (None, 1) => (6, 9),
                (None, _) => (10, 13),
                (Some(_), 0) => (9, 12),
                (Some(_), 1) => (11, 14),
                (Some(_), _) => (15, 18),
            };
            // An outer displacement of either size takes two clocks.
            let outer = if matches!(outer, Some(1..)) { 2 } else { 0 };
            (best + outer, cached + outer)
        }
    }
}

/// Table 8.2.2, fetch immediate effective address: an extension word or an
/// immediate operand, and then the operand in memory.
fn fetch_immediate(form: Form, long: bool) -> Clocks {
    let (word, longer) = match form {
        Form::Dn | Form::An => ((0, 2), (1, 4)),
        Form::Indirect => ((3, 4), (3, 4)),
        Form::PostInc => ((4, 6), (5, 8)),
        Form::PreDec | Form::Disp16 | Form::AbsW => ((3, 5), (4, 7)),
        Form::AbsL => ((3, 6), (4, 8)),
        Form::ImmWord => ((0, 4), (1, 6)),
        Form::ImmLong => ((0, 6), (1, 8)),
        Form::Index | Form::Full { .. } => {
            let (best, cached) = fetch(form);
            ((best, cached + 2), (best + 1, cached + 4))
        }
    };
    if long {
        longer
    } else {
        word
    }
}

/// Table 8.2.3, calculate effective address.
fn calculate(form: Form) -> Clocks {
    match form {
        Form::Dn | Form::An | Form::ImmWord | Form::ImmLong => (0, 0),
        Form::AbsL => (1, 4),
        Form::Index => (1, 4),
        Form::Full { .. } => {
            let (best, cached) = fetch(form);
            (best - 1, cached - 1)
        }
        _ => (2, 2),
    }
}

/// Table 8.2.4, calculate immediate effective address. It leaves `-(An)` out;
/// M68030UM 11.6.4 gives it the time of `(An)`.
fn calculate_immediate(form: Form, long: bool) -> Clocks {
    let (word, longer) = match form {
        Form::Disp16 | Form::AbsW => ((1, 4), (3, 6)),
        Form::PostInc => ((2, 4), (3, 6)),
        Form::AbsL => ((2, 4), (3, 8)),
        Form::Index => ((0, 6), (2, 8)),
        Form::Full { .. } => {
            let (best, cached) = calculate(form);
            ((best, cached + 2), (best + 1, cached + 4))
        }
        _ => ((0, 2), (1, 4)),
    };
    if long {
        longer
    } else {
        word
    }
}

/// Table 8.2.5, jump effective address.
fn jump(form: Form) -> Clocks {
    match form {
        Form::Indirect | Form::AbsW | Form::AbsL => (0, 2),
        Form::Disp16 => (1, 4),
        Form::Index => (3, 6),
        _ => calculate(form),
    }
}

/// Table 8.2.6, `MOVE` and `MOVEA`, whole.
fn move_instruction(source: Form, destination: Form) -> Clocks {
    let (from_register, from_memory) = match destination {
        Form::Dn | Form::An => ((0, 2), (3, 6)),
        Form::Indirect | Form::AbsW => ((3, 4), (6, 7)),
        Form::PostInc => ((4, 4), (6, 7)),
        Form::PreDec | Form::Disp16 => ((3, 5), (6, 7)),
        Form::AbsL => ((5, 6), (8, 9)),
        Form::Index => ((4, 7), (8, 9)),
        Form::Full { base, both, outer } => {
            let (best, cached) = match (outer, base) {
                (None, 0) => (5, 8),
                (None, 1) if both => (6, 9),
                (None, 1) => (7, 10),
                (None, _) => (11, 14),
                (Some(_), 0) => (9, 12),
                (Some(_), 1) => (11, 14),
                (Some(_), _) => (15, 18),
            };
            let outer = match outer {
                Some(0) | None => 0,
                Some(words) => u16::from(words) + 1,
            };
            let (best, cached) = (best + outer, cached + outer);
            ((best, cached), (best + 4, cached + 2))
        }
        Form::ImmWord | Form::ImmLong => ((0, 0), (0, 0)),
    };
    let indexed = matches!(destination, Form::Index | Form::Full { .. });
    let (best, cached) = from_register;
    match source {
        Form::Dn | Form::An => from_register,
        Form::ImmWord => (best, cached + if indexed { 0 } else { 2 }),
        Form::ImmLong => (best, cached + if indexed { 2 } else { 4 }),
        _ => {
            let source = fetch(source);
            (from_memory.0 + source.0 - 3, from_memory.1 + source.1 - 4)
        }
    }
}

/// Which table an instruction adds its effective address from.
#[derive(Clone, Copy)]
enum Table {
    Fetch,
    FetchImmediate { long: bool },
    Calculate,
    CalculateImmediate,
    Jump,
}

/// The rest of an instruction's cost.
struct Operation {
    clocks: Clocks,
    table: Option<Table>,
    /// Clocks before the first read of an instruction without one.
    lead: u32,
    tail: u32,
    refill: Option<u32>,
}

impl Operation {
    const fn new(best: u16, cached: u16) -> Self {
        Self {
            clocks: (best, cached),
            table: None,
            lead: 1,
            tail: 1,
            refill: None,
        }
    }

    const fn with(self, table: Table) -> Self {
        Self {
            table: Some(table),
            ..self
        }
    }

    const fn lead(self, lead: u32) -> Self {
        Self { lead, ..self }
    }

    const fn tail(self, tail: u32) -> Self {
        Self { tail, ..self }
    }

    const fn refill(self, after: u32) -> Self {
        Self {
            refill: Some(after),
            ..self
        }
    }

    /// 2 clocks on a register, 4 that end in a write on memory: the manual's
    /// `ADD Dn,<ea>` and the many like it.
    const fn read_modify_write(memory: bool, table: Table) -> Self {
        if memory {
            Self::new(3, 4).with(table).tail(2)
        } else {
            Self::new(0, 2).with(table)
        }
    }
}

/// An instruction that took `count` transfers of `each` clocks after `first`.
/// The time goes into the cache case alone, as the best case is the same.
fn transfers(first: u32, each: u32, count: u32) -> u32 {
    first + each * count
}

/// The cost of the instruction `opcode`, which did what `activity` says.
/// `branched` is whether it loaded the PC.
pub(super) fn instruction(opcode: u16, activity: &Activity, branched: bool) -> Cost {
    let mut words = activity.index_words();
    let line = opcode >> 12;
    if matches!(line, 1..=3) {
        let source = Form::decode(opcode & 0x3F, line == 2, &mut words);
        let destination = (opcode >> 3) & 0x38 | (opcode >> 9) & 7;
        let destination = Form::decode(destination, false, &mut words);
        let clocks = move_instruction(source, destination);
        // M68030UM 11.6.6: 1 for these two and 2 for this one, none otherwise.
        let tail = match destination {
            Form::Indirect | Form::PostInc if !source_waits(source) => 2,
            Form::PreDec if !source_waits(source) => 3,
            _ => 1,
        };
        let fetched = u32::from(fetch(source).1);
        return Cost {
            cached: clocks.1.into(),
            head: u32::from(clocks.1 - clocks.0),
            lead: lead(source, fetched, true),
            tail,
            refill: None,
            coprocessor: None,
        };
    }
    if line == 0xF {
        return coprocessor_interface(opcode, activity, branched);
    }

    let form = Form::decode(opcode & 0x3F, has_long_operand(opcode), &mut words);
    let operation = operation(opcode, form, activity, branched);
    let (best, cached) = operation.clocks;
    let (mut best, mut cached) = (u32::from(best), u32::from(cached));
    // A time that depends on how much there was to transfer.
    if let Some(clocks) = activity.clocks {
        cached = clocks;
        best = best.max(clocks);
    }
    let mut lead_time = operation.lead;
    let mut refill = operation.refill;
    if let Some(table) = operation.table {
        let ea = match table {
            Table::Fetch => fetch(form),
            Table::FetchImmediate { long } => fetch_immediate(form, long),
            Table::Calculate => calculate(form),
            Table::CalculateImmediate => calculate_immediate(form, false),
            Table::Jump => jump(form),
        };
        let fetches = matches!(table, Table::Fetch | Table::FetchImmediate { .. });
        lead_time = lead(form, ea.1.into(), fetches);
        best += u32::from(ea.0);
        cached += u32::from(ea.1);
        refill = refill.map(|after| after + u32::from(ea.1));
    }
    Cost {
        cached,
        head: cached.saturating_sub(best),
        lead: lead_time,
        tail: operation.tail,
        refill,
        coprocessor: None,
    }
}

/// Whether an immediate operand of `opcode` would be a long.
const fn has_long_operand(opcode: u16) -> bool {
    match opcode >> 12 {
        // MUL.L, DIV.L and CHK.L.
        4 if opcode & 0x0F80 == 0x0C00 || opcode & 0x01C0 == 0x0100 => true,
        // ADDA.L, SUBA.L and CMPA.L.
        9 | 0xB | 0xD if opcode & 0x01C0 == 0x01C0 => true,
        _ => opcode & 0xC0 == 0x80,
    }
}

/// Whether a `MOVE` has to wait for its source.
const fn source_waits(source: Form) -> bool {
    !matches!(source, Form::Dn | Form::An)
}

/// When the first read starts, if working out and fetching an operand takes
/// `clocks` and ends with the last of its reads, of 3 clocks each.
fn lead(form: Form, clocks: u32, fetches: bool) -> u32 {
    let reads = form.indirections() + u32::from(fetches && form.is_memory());
    clocks.saturating_sub(3 * reads)
}

/// Tables 8.2.7 to 8.2.18 for every line but `MOVE` and the coprocessors'.
fn operation(opcode: u16, form: Form, activity: &Activity, branched: bool) -> Operation {
    let memory = form.is_memory();
    let rmw = |table| Operation::read_modify_write(memory, table);
    let new = Operation::new;
    let long = opcode >> 6 & 3 == 2;
    let wrote = activity.writes != 0;
    let opmode = opcode >> 6 & 7;
    match opcode >> 12 {
        0x0 => match opcode {
            // ORI, ANDI and EORI to the CCR or the SR.
            0x003C | 0x007C | 0x023C | 0x027C | 0x0A3C | 0x0A7C => new(9, 12).refill(9),
            // MOVES
            _ if opcode & 0xFF00 == 0x0E00 && opcode & 0xC0 != 0xC0 => {
                let operation = if wrote { new(5, 5) } else { new(7, 7) };
                operation.with(Table::CalculateImmediate).tail(2)
            }
            // RTM, by type.
            0x06C0..=0x06CF if wrote => new(31, 32).refill(29),
            0x06C0..=0x06CF => new(18, 19).refill(16),
            // CALLM: the module gives its own time.
            0x06D0..=0x06FF => new(28, 30)
                .with(Table::FetchImmediate { long: false })
                .refill(activity.clocks.unwrap_or(30)),
            // CAS2, CAS, CHK2 and CMP2.
            0x0CFC | 0x0EFC if wrote => new(23, 25),
            0x0CFC | 0x0EFC => new(19, 22),
            _ if opcode & 0xF9C0 == 0x08C0 && opcode & 0x0600 != 0 => {
                let clocks = if wrote { 15 } else { 12 };
                new(clocks, clocks).with(Table::CalculateImmediate)
            }
            _ if opcode & 0xF9C0 == 0x00C0 => {
                new(16, 18).with(Table::FetchImmediate { long: false })
            }
            // MOVEP
            //
            // Its worst case is its cache case, so no fetch holds up its first
            // read.
            _ if opcode & 0x0138 == 0x0108 => match opmode {
                4 => new(10, 12).lead(3),
                5 => new(16, 18).lead(3),
                6 => new(8, 11),
                _ => new(14, 17),
            },
            // The bit instructions, with the number in a register or a word.
            _ if opcode & 0x0100 != 0 || opcode & 0x0F00 == 0x0800 => {
                if !memory && !matches!(form, Form::ImmWord | Form::ImmLong) {
                    new(1, 4)
                } else if opcode & 0x0100 != 0 {
                    new(4, 4).with(Table::Fetch)
                } else {
                    new(4, 4).with(Table::FetchImmediate { long: false })
                }
            }
            _ if opcode & 0x0F00 == 0x0C00 => new(0, 2).with(Table::FetchImmediate { long }),
            _ => rmw(Table::FetchImmediate { long }),
        },
        0x4 => system(opcode, memory, activity),
        0x5 if opcode & 0xC0 != 0xC0 => rmw(Table::Fetch),
        0x5 => match opcode & 0x3F {
            0x08..=0x0F if branched => new(3, 6).refill(3),
            // The count ran out, unless it was the condition.
            0x08..=0x0F if activity.counted => new(7, 10),
            0x08..=0x0F => new(3, 6),
            0x3A => new(3, 6),
            0x3B => new(5, 8),
            0x3C => new(1, 4),
            _ if memory => new(6, 6).with(Table::Calculate).tail(2),
            _ => new(1, 4),
        },
        0x6 if opcode & 0x0F00 == 0x0100 => new(5, 7).refill(7),
        0x6 if branched => new(3, 6).refill(3),
        0x6 if matches!(opcode & 0xFF, 0x00 | 0xFF) => new(3, 6),
        0x6 => new(1, 4),
        0x7 => new(0, 2),
        0x8 | 0xC => match opmode {
            3 if opcode >> 12 == 8 => new(42, 44).with(Table::Fetch),
            7 if opcode >> 12 == 8 => new(54, 56).with(Table::Fetch),
            3 | 7 => new(25, 27).with(Table::Fetch),
            // ABCD and SBCD.
            4 if opcode & 0x30 == 0 && opcode & 8 != 0 => new(14, 16).tail(2),
            4 if opcode & 0x30 == 0 => new(4, 4),
            // PACK and UNPK on the 8 line; EXG on the other.
            5 | 6 if opcode & 0x30 == 0 && opcode >> 12 == 8 => match (opcode & 8, opmode) {
                (0, 5) => new(3, 6),
                (0, _) => new(5, 8),
                // As for MOVEP.
                _ => new(11, 13).lead(3).tail(2),
            },
            5 | 6 if opcode & 0x30 == 0 => new(0, 2),
            4..=6 => rmw(Table::Fetch),
            _ => new(0, 2).with(Table::Fetch),
        },
        0x9 | 0xD => match opmode {
            4..=6 if opcode & 0x38 == 0x08 => new(10, 12).tail(2),
            4..=6 if opcode & 0x38 == 0 => new(2, 2),
            4..=6 => rmw(Table::Fetch),
            _ => new(0, 2).with(Table::Fetch),
        },
        0xB => match opmode {
            3 | 7 => new(1, 4).with(Table::Fetch),
            4..=6 if opcode & 0x38 == 0x08 => new(8, 9),
            4..=6 => rmw(Table::Fetch),
            _ => new(0, 2).with(Table::Fetch),
        },
        0xE => shift(opcode, memory, activity),
        _ => new(0, 2),
    }
}

/// The `$4` line.
fn system(opcode: u16, memory: bool, activity: &Activity) -> Operation {
    let new = Operation::new;
    let wrote = activity.writes != 0;
    match opcode {
        // MOVE from the SR and the CCR.
        0x40C0..=0x40FF | 0x42C0..=0x42FF if memory => new(5, 5).with(Table::Calculate),
        0x40C0..=0x40FF | 0x42C0..=0x42FF => new(1, 4),
        0x44C0..=0x44FF => new(4, 4).with(Table::Fetch),
        0x46C0..=0x46FF => new(8, 8).with(Table::Fetch).refill(5),
        0x4200..=0x42BF => Operation::read_modify_write(memory, Table::Calculate),
        0x4808..=0x480F => new(4, 6),
        // The manual has NBCD on a register only. Memory costs the others here
        // two clocks more.
        0x4800..=0x483F if memory => new(8, 8).with(Table::Fetch),
        0x4800..=0x483F => new(6, 6),
        0x4848..=0x484F => new(9, 10),
        0x4850..=0x487F => new(3, 5).with(Table::Calculate).tail(3),
        0x4880..=0x48FF | 0x4C80..=0x4CFF if memory => {
            let operation = if opcode & 0x0400 != 0 {
                new(8, 8)
            } else {
                new(4, 4)
            };
            operation.with(Table::CalculateImmediate)
        }
        0x4AC0..=0x4AFF if memory => new(12, 12).with(Table::Calculate),
        0x4A00..=0x4ABF => new(0, 2).with(Table::Fetch),
        // MULU.L and MULS.L, DIVU.L and DIVS.L.
        0x4C00..=0x4C3F => new(41, 43).with(Table::FetchImmediate { long: false }),
        0x4C40..=0x4C7F if activity.extension & 0x0800 == 0 => {
            new(76, 78).with(Table::FetchImmediate { long: false })
        }
        0x4C40..=0x4C7F => new(88, 90).with(Table::FetchImmediate { long: false }),
        0x4E50..=0x4E57 => new(3, 5),
        0x4E58..=0x4E5F => new(5, 6),
        0x4E60..=0x4E6F => new(0, 2),
        0x4E70 => new(518, 518),
        0x4E71 => new(2, 2),
        0x4E72 => new(8, 8),
        0x4E73 => new(20, 21).refill(18),
        0x4E74 => new(9, 10).refill(6),
        0x4E75 => new(9, 10).refill(6),
        0x4E77 => new(13, 14).refill(9),
        0x4E7A => new(3, 6),
        0x4E7B => new(9, 12),
        0x4E80..=0x4EBF => new(3, 5).with(Table::Jump).refill(5),
        0x4EC0..=0x4EFF => new(1, 4).with(Table::Jump).refill(1),
        _ if opcode & 0x01C0 == 0x01C0 && memory => new(2, 2).with(Table::Calculate),
        _ if opcode & 0x0140 == 0x0100 => new(8, 8).with(Table::Fetch),
        // NEGX, NEG and NOT.
        0x4000..=0x40BF | 0x4400..=0x44BF | 0x4600..=0x46BF => {
            Operation::read_modify_write(wrote, Table::Fetch)
        }
        // SWAP, EXT, TAS of a register and TRAPV.
        _ => new(1, 4),
    }
}

/// The `$E` line: shifts, rotates and bit fields.
fn shift(opcode: u16, memory: bool, activity: &Activity) -> Operation {
    let new = Operation::new;
    if opcode & 0xC0 != 0xC0 {
        let dynamic = opcode & 0x20 != 0;
        return match (opcode >> 3 & 3, opcode & 0x0100 != 0) {
            (0, false) => new(3, 6),
            (0, true) => new(5, 8),
            (1, _) if dynamic => new(3, 6),
            (1, _) => new(1, 4),
            (2, _) => new(9, 12),
            _ => new(5, 8),
        };
    }
    if opcode & 0x0800 == 0 {
        let clocks = match opcode >> 8 & 7 {
            1 => 6,
            6 | 7 => 7,
            _ => 5,
        };
        return new(clocks, clocks).with(Table::Fetch);
    }
    // On a register, four bytes of memory, and five.
    let [register, four, five] = match opcode >> 8 & 7 {
        0 => [6, 11, 15],
        1 | 3 => [8, 13, 18],
        5 => [18, 24, 32],
        7 => [10, 14, 20],
        _ => [12, 16, 24],
    };
    if !memory {
        new(register - 3, register)
    } else {
        let clocks = if activity.reads > 1 { five } else { four };
        new(clocks, clocks).with(Table::CalculateImmediate)
    }
}

/// The cost of taking `exception`, from tables 8.2.17 and 8.2.18. `master` is
/// whether an interrupt found the master stack in use.
pub(super) fn exception(exception: Exception, master: bool) -> Cost {
    let clocks = match exception {
        Exception::Interrupt { .. } if master => 41,
        Exception::Interrupt { .. } => 26,
        Exception::BusError | Exception::AddressError => 79,
        // The six-word frame. The manual has no time for a CHK that traps, nor
        // for a division by zero, which write the same one as TRAPV.
        Exception::Trace
        | Exception::Trapv
        | Exception::Chk
        | Exception::ZeroDivide
        | Exception::FpuStoreTrap { .. } => 25,
        _ => 20,
    };
    Cost {
        cached: clocks,
        head: 0,
        lead: 0,
        tail: 0,
        refill: Some(clocks + 1),
        coprocessor: None,
    }
}

/// How many operand cycles `exception` runs: reads, writes.
pub(super) const fn exception_cycles(exception: Exception, master: bool) -> (u32, u32) {
    match exception {
        Exception::Interrupt { .. } if master => (2, 8),
        Exception::Interrupt { .. } => (2, 4),
        Exception::BusError | Exception::AddressError => (1, 24),
        Exception::Trace
        | Exception::Trapv
        | Exception::Chk
        | Exception::ZeroDivide
        | Exception::FpuStoreTrap { .. } => (1, 5),
        _ => (1, 4),
    }
}

/// `MOVEM`'s time for `count` registers.
pub(super) fn move_multiple(to_memory: bool, count: u32) -> u32 {
    if to_memory {
        transfers(4, 3, count)
    } else {
        transfers(8, 4, count)
    }
}

/// `CALLM`'s time, by the type of the module, with `words` of argument copied.
pub(super) fn call_module(module_type: u16, words: u32) -> u32 {
    match (module_type, words) {
        (0, _) => 30,
        (_, 0) => 57,
        _ => transfers(65, 6, words),
    }
}

/// The floating-point instructions, from MC68881UM section 8.5.1.
fn coprocessor_interface(opcode: u16, activity: &Activity, branched: bool) -> Cost {
    let mut words = activity.index_words();
    let form = Form::decode(opcode & 0x3F, false, &mut words);
    let is_68882 = activity.is_68882;
    let command = activity.extension;
    let simple = |cached: u32, refill| Cost {
        cached,
        head: 0,
        lead: 0,
        tail: 1,
        refill,
        coprocessor: Some(Coprocessor {
            head: cached,
            total: cached,
            tail: 0,
        }),
    };
    let ea = coprocessor_address(form);
    match opcode >> 6 & 7 {
        // Table 8-7. The best case and the worst are 2 and 3 clocks either side.
        1 if opcode & 0x38 == 0x08 && !branched && activity.counted => simple(24, None),
        1 if opcode & 0x38 == 0x08 => simple(20, branched.then_some(17)),
        1 if form.is_memory() => {
            let step = matches!(form, Form::PostInc | Form::PreDec);
            simple(if step { 22 } else { 20 + ea }, None)
        }
        // FScc on a register, and FTRAPcc with no, one and two more words.
        1 => {
            let words = match opcode & 0x3F {
                0x3A => 1,
                0x3B => 2,
                _ => 0,
            };
            simple(18 + 2 * words, None)
        }
        2 | 3 if branched => simple(20, Some(17)),
        2 | 3 => simple(18, None),
        // Table 8-8: FSAVE and FRESTORE, by the longs that they transfer.
        4 => simple(transfers(10, 6, activity.writes) + ea, None),
        5 => simple(transfers(15, 6, activity.reads) + ea, None),
        _ => {
            let extra = if is_68882 { 2 } else { 0 };
            match command >> 13 {
                // Table 8-6: the control registers and FMOVEM.
                4 if activity.reads == 0 => simple(28 + extra, None),
                4 => simple(transfers(27, 6, activity.reads) + ea + extra, None),
                5 if activity.writes == 0 => simple(31 + extra, None),
                5 => simple(transfers(27, 6, activity.writes) + ea + extra, None),
                6 | 7 => {
                    let dynamic = if command & 0x0800 != 0 { 14 } else { 0 };
                    let registers = activity.reads.max(activity.writes) / 3;
                    let clocks = if command >> 13 == 6 {
                        transfers(35, 31, registers)
                    } else {
                        transfers(37, 25, registers)
                    };
                    simple(clocks + dynamic + ea + extra, None)
                }
                _ => arithmetic(command, form, ea, is_68882),
            }
        }
    }
}

/// MC68881UM table 8-1, the cache case.
fn coprocessor_address(form: Form) -> u32 {
    match form {
        Form::Dn | Form::An | Form::ImmWord | Form::ImmLong => 0,
        Form::Indirect | Form::Disp16 | Form::AbsW => 2,
        Form::PostInc | Form::PreDec => 6,
        Form::AbsL | Form::Index => 4,
        Form::Full { base, both, outer } => match (outer, base) {
            (None, 0) => 6,
            (None, 1) if both => 6,
            (None, 1) => 8,
            (None, _) => 14,
            (Some(outer), _) => {
                let base = [11, 13, 19][usize::from(base).min(2)];
                base + if outer == 2 { 2 } else { 0 }
            }
        },
    }
}

/// MC68881UM tables 8-2 and 8-3: the moves and the arithmetic.
fn arithmetic(command: u16, form: Form, ea: u32, is_68882: bool) -> Cost {
    let format = usize::from(command >> 10 & 7);
    let data_register = matches!(form, Form::Dn);
    // Long, single, extended, packed, word, double, byte, packed.
    let integer = matches!(format, 0 | 4 | 6);
    let (head, total, tail) = match command >> 13 {
        // FMOVE to memory. The processor waits for the conversion.
        3 => {
            let total = if is_68882 {
                [110, 38, 50, 2006, 110, 44, 110, 2020][format]
            } else {
                [100, 80, 72, 2002, 100, 86, 100, 2016][format]
            };
            let total = total + ea - if data_register { 2 } else { 0 };
            (total, total, 0)
        }
        // FMOVECR
        2 if format == 7 && is_68882 => (10, 32, 0),
        2 if format == 7 => (17, 29, 0),
        source => {
            let (clocks, dyadic) = register_to_register(command & 0x7F);
            let is_move = command & 0x7F == 0;
            let from_memory = source == 2;
            let total = match (from_memory, is_68882) {
                (false, false) => clocks,
                (false, true) if is_move => 21,
                (false, true) => clocks + if dyadic { 5 } else { 3 },
                (true, false) => {
                    let conversion = [27, 19, 23, 837, 27, 25, 27, 837][format];
                    let both = if dyadic { 2 } else { 0 };
                    clocks + conversion + both
                }
                (true, true) if is_move => [48, 34, 46, 891, 48, 40, 48, 891][format],
                (true, true) if dyadic => clocks + [43, 18, 30, 858, 43, 24, 43, 858][format],
                (true, true) => clocks + [33, 16, 28, 858, 33, 22, 33, 858][format],
            };
            // The main processor is free once the operand is across.
            let (head, start) = match (from_memory, is_68882) {
                (false, _) => (17, 21),
                (true, _) => (
                    [21, 30, 42, 13, 21, 36, 21, 13][format],
                    [40, 31, 43, 82, 40, 37, 40, 82][format],
                ),
            };
            let register = if from_memory && integer | (format == 1) && data_register {
                5
            } else {
                0
            };
            let tail = if is_68882 {
                total.saturating_sub(start)
            } else {
                0
            };
            let total = total + ea - register;
            ((head + ea).min(total), total, tail)
        }
    };
    Cost {
        cached: head,
        head: 0,
        lead: ea,
        tail: 1,
        refill: None,
        coprocessor: Some(Coprocessor { head, total, tail }),
    }
}

/// MC68881UM table 8-2, `FPn to FPm`, and whether the operation has two
/// operands.
const fn register_to_register(command: u16) -> (u32, bool) {
    match command {
        0x00 => (33, false),
        0x01 | 0x03 => (55, false),
        0x02 => (687, false),
        0x04 => (107, false),
        0x06 => (571, false),
        0x08 => (545, false),
        0x09 => (661, false),
        0x0A => (403, false),
        0x0C => (581, false),
        0x0D => (693, false),
        0x0E | 0x1D => (391, false),
        0x0F => (473, false),
        0x10 => (497, false),
        0x11 | 0x12 => (567, false),
        0x14 => (525, false),
        0x15 | 0x16 => (581, false),
        0x18 | 0x1A => (35, false),
        0x19 => (607, false),
        0x1C => (625, false),
        0x1E => (45, false),
        0x1F => (31, false),
        0x20 => (103, true),
        0x21 => (70, true),
        0x23 => (71, true),
        0x24 => (69, true),
        0x25 => (100, true),
        0x26 => (41, true),
        0x27 => (59, true),
        0x30..=0x37 => (451, false),
        0x38 => (33, true),
        0x3A => (33, false),
        _ => (51, true),
    }
}
