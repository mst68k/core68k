//! The 68020's instruction cache, its three-word pipe, and its clock.
//!
//! [`PrefetchModel::Exact`](super::PrefetchModel::Exact) runs these on a 68020.
//! The cache and the pipe are real state: a program that writes over its own
//! code runs the old words until it clears the cache, as it does on the part.
//!
//! **The cache** (M68020UM section 4) is 64 long words, direct mapped, with a
//! tag of A31-A8 and FC2. Only instruction fetches go through it.
//!
//! **The pipe** (M68030UM 11.2.2 describes it best) holds three words, so taking
//! the word at `PC` asks for the one at `PC + 6`. Fetches are of aligned long
//! words, which the cache holding register keeps, so that the second word costs
//! nothing. A bus error on a fetch is taken when the word is used, if it is.
//!
//! **The clock** runs the bus and the rest of the processor, the sequencer,
//! side by side. The manual says that its tables give bounds and not times; the
//! four examples it works through, clock by clock, settle these rules:
//!
//! - A fetch runs whenever the bus is free, one at a time. A read goes ahead of
//!   a fetch that is still waiting, and a write goes behind it.
//! - An instruction is done with the sequencer before its last write is over, by
//!   its tail. The next can begin, by at most its head, before that write ends.
//! - One that does nothing on the bus can run wholly under that write.
//!
//! The tables have the greatest time for a multiplication or a division, which
//! on the part depends on the operands, and so this does too.

use crate::bus::{AccessSize, Bus, BusErrorKind, FunctionCode};

use super::exceptions::Exception;
use super::timing::{self, Cost};
use super::{Cpu, FpuVariant, Model};

/// Clocks in a bus cycle without wait states.
const BUS_CYCLE: u32 = 3;

/// `CACR`: the cache is on.
const ENABLE: u32 = 1;
/// `CACR`: a miss leaves the cache as it is.
const FREEZE: u32 = 1 << 1;
/// `CACR`, written only: empty the entry that `CAAR` points at.
pub(super) const CLEAR_ENTRY: u32 = 1 << 2;
/// `CACR`, written only: empty the cache.
pub(super) const CLEAR: u32 = 1 << 3;

/// 64 long words of instructions.
#[derive(Clone, Debug)]
pub(super) struct InstructionCache {
    /// A31-A8, with FC2 in bit 0.
    tags: [u32; 64],
    data: [u32; 64],
    valid: u64,
}

impl InstructionCache {
    const fn new() -> Self {
        Self {
            tags: [0; 64],
            data: [0; 64],
            valid: 0,
        }
    }

    const fn index(address: u32) -> usize {
        (address >> 2 & 63) as usize
    }

    const fn tag(address: u32, fc: FunctionCode) -> u32 {
        address & 0xFFFF_FF00 | (fc.0 >> 2 & 1) as u32
    }

    fn get(&self, address: u32, fc: FunctionCode) -> Option<u32> {
        let index = Self::index(address);
        let hit = self.valid >> index & 1 != 0 && self.tags[index] == Self::tag(address, fc);
        hit.then(|| self.data[index])
    }

    fn put(&mut self, address: u32, fc: FunctionCode, data: u32) {
        let index = Self::index(address);
        self.tags[index] = Self::tag(address, fc);
        self.data[index] = data;
        self.valid |= 1 << index;
    }

    pub(super) fn clear(&mut self) {
        self.valid = 0;
    }

    pub(super) fn clear_entry(&mut self, address: u32) {
        self.valid &= !(1 << Self::index(address));
    }
}

/// A word of the instruction stream.
#[derive(Clone, Copy, Debug)]
struct Word {
    value: u16,
    fault: Option<BusErrorKind>,
    /// The fetch that brings it, or 0 if it came from the cache.
    fetch: u32,
}

impl Word {
    const NONE: Self = Self {
        value: 0,
        fault: None,
        fetch: 0,
    };
}

/// The long word fetched last.
#[derive(Clone, Copy, Debug)]
struct Holding {
    address: u32,
    data: u32,
    fault: Option<BusErrorKind>,
    fetch: u32,
}

/// A fetch from memory.
#[derive(Clone, Copy, Debug)]
struct Fetch {
    number: u32,
    /// Clocks past the shortest bus cycle.
    extra: u32,
}

/// What an instruction takes from the pipe: a word, and the fetch it sets off.
#[derive(Clone, Copy, Debug)]
struct Taken {
    /// The fetch that the word came with, or 0.
    needs: u32,
    starts: Option<Fetch>,
}

/// The longest instruction is `MOVE` with two full extension words, five words
/// each with their displacements.
const LONGEST: usize = 11;

/// What an instruction has done that its time depends on.
#[derive(Clone, Copy, Debug)]
pub(super) struct Activity {
    taken: [Taken; LONGEST],
    taken_count: usize,
    refill: [Option<Fetch>; 2],
    refilling: bool,
    /// The word after the opcode.
    pub extension: u16,
    index_words: [u16; 2],
    index_count: usize,
    /// Operand reads and writes, and the clocks they took past the shortest.
    pub reads: u32,
    pub writes: u32,
    read_extra: u32,
    write_extra: u32,
    last_write_extra: u32,
    /// The time of an instruction that the tables give a formula for.
    pub clocks: Option<u32>,
    /// `DBcc` got as far as its counter.
    pub counted: bool,
    pub is_68882: bool,
}

impl Activity {
    const NONE: Self = Self {
        taken: [Taken {
            needs: 0,
            starts: None,
        }; LONGEST],
        taken_count: 0,
        refill: [None; 2],
        refilling: false,
        extension: 0,
        index_words: [0; 2],
        index_count: 0,
        reads: 0,
        writes: 0,
        read_extra: 0,
        write_extra: 0,
        last_write_extra: 0,
        clocks: None,
        counted: false,
        is_68882: false,
    };

    /// The extension words of the indexed operands, in order.
    pub(super) fn index_words(&self) -> &[u16] {
        &self.index_words[..self.index_count]
    }

    /// Count the operand as `reads` reads and `writes` writes: it went over the
    /// bus in other pieces here.
    fn regroup(&mut self, reads: u32, writes: u32) {
        let scale =
            |extra: u32, count: u32, was: u32| (extra * count).checked_div(was).unwrap_or(0);
        self.read_extra = scale(self.read_extra, reads, self.reads);
        self.write_extra = scale(self.write_extra, writes, self.writes);
        self.reads = reads;
        self.writes = writes;
    }
}

/// When the parts of the processor are free, in clocks since the reset.
#[derive(Clone, Copy, Debug)]
struct Clock {
    sequencer: u64,
    bus: u64,
    /// When the last write is over.
    written: u64,
    /// A fetch that has yet to get the bus, and since when it has wanted it.
    waiting: Option<(Fetch, u64)>,
    /// The last two fetches and when they were over.
    fetched: [(u32, u64); 2],
    /// When the floating-point coprocessor is done, and how much of the end of
    /// that another of its instructions can overlap.
    coprocessor: u64,
    coprocessor_tail: u64,
}

impl Clock {
    const ZERO: Self = Self {
        sequencer: 0,
        bus: 0,
        written: 0,
        waiting: None,
        fetched: [(0, 0); 2],
        coprocessor: 0,
        coprocessor_tail: 0,
    };

    /// Run the bus for a cycle wanted at `time`. Returns when it starts.
    fn run_bus(&mut self, time: u64, extra: u32) -> u64 {
        let start = time.max(self.bus);
        self.bus = start + u64::from(BUS_CYCLE + extra);
        start
    }

    fn run_fetch(&mut self, fetch: Fetch, time: u64) -> u64 {
        self.run_bus(time, fetch.extra);
        self.fetched = [(fetch.number, self.bus), self.fetched[0]];
        self.bus
    }

    /// Let the waiting fetch have the bus.
    fn run_waiting(&mut self) {
        if let Some((fetch, since)) = self.waiting.take() {
            self.run_fetch(fetch, since);
        }
    }

    /// When the words of fetch `number` are there.
    fn arrival(&mut self, number: u32) -> u64 {
        if matches!(self.waiting, Some((fetch, _)) if fetch.number == number) {
            self.run_waiting();
        }
        let fetched = self.fetched.iter().find(|fetch| fetch.0 == number);
        fetched.map_or(0, |fetch| fetch.1)
    }

    /// When the bus has nothing left to do.
    fn settled(&self) -> u64 {
        match self.waiting {
            Some((fetch, since)) => since.max(self.bus) + u64::from(BUS_CYCLE + fetch.extra),
            None => self.bus,
        }
    }

    /// Run an instruction that costs `cost` and does `activity`.
    fn run(&mut self, cost: &Cost, activity: &Activity) {
        let extends = |clocks: u32| u64::from(clocks);
        let on_bus = activity.reads + activity.writes != 0;
        // 3 clocks are all that a write without wait states leaves to overlap,
        // so a head of 3 is no limit.
        let free = !on_bus && (cost.head >= BUS_CYCLE || cost.head == cost.cached);
        let mut begin = self.sequencer;
        if !free {
            begin = begin.max(self.written.saturating_sub(extends(cost.head)));
        }
        if let Some(coprocessor) = cost.coprocessor {
            let overlap = self.coprocessor_tail.min(extends(coprocessor.head));
            begin = begin.max(self.coprocessor.saturating_sub(overlap));
        }

        let mut now = begin;
        for taken in &activity.taken[..activity.taken_count] {
            if taken.needs != 0 {
                now = now.max(self.arrival(taken.needs));
            }
            if let Some(fetch) = taken.starts {
                self.run_waiting();
                self.waiting = Some((fetch, now));
            }
        }
        let begin = now;

        let mut internal = cost.cached;
        if activity.reads != 0 {
            now += extends(cost.lead);
            if matches!(self.waiting, Some((_, since)) if since.max(self.bus) < now) {
                self.run_waiting();
            }
            let cycles = activity.reads * BUS_CYCLE;
            now = self.run_bus(now, cycles - BUS_CYCLE + activity.read_extra);
            now += extends(cycles + activity.read_extra);
            internal = internal.saturating_sub(cost.lead + cycles);
        }
        now += extends(internal.saturating_sub(activity.writes * BUS_CYCLE));
        if activity.writes != 0 {
            if matches!(self.waiting, Some((_, since)) if since <= now) {
                self.run_waiting();
            }
            let cycles = activity.writes * BUS_CYCLE;
            let start = self.run_bus(now, cycles - BUS_CYCLE + activity.write_extra);
            now = start + extends(cycles + activity.write_extra);
            self.written = now;
            // The last write, less what the sequencer does not wait for.
            let last = now - extends(BUS_CYCLE + activity.last_write_extra);
            let busy = extends(BUS_CYCLE.saturating_sub(cost.tail));
            self.sequencer = if activity.reads == 0 {
                // With nothing to wait for before it, it has been working on
                // while the write waited for the bus.
                last.max(begin + extends(cost.cached.saturating_sub(cost.tail)))
            } else {
                last + busy
            };
        } else {
            self.sequencer = now;
        }

        if let Some(refill) = cost.refill {
            self.run_waiting();
            // What held the instruction up holds this up too.
            let end = now.max(begin + extends(cost.cached));
            let mut from = end + extends(refill) - extends(cost.cached);
            let mut first = None;
            for fetch in activity.refill.iter().flatten() {
                from = self.run_fetch(*fetch, from);
                first.get_or_insert(from);
            }
            self.sequencer = end.max(first.unwrap_or(0));
        }
        if let Some(coprocessor) = cost.coprocessor {
            let held = self.sequencer.saturating_sub(begin + extends(cost.cached));
            self.coprocessor = begin + held + extends(coprocessor.total);
            self.coprocessor_tail = extends(coprocessor.tail);
        }
    }
}

/// The cache, the pipe and the clock together.
#[derive(Clone, Debug)]
pub(super) struct Pipeline {
    pub cache: InstructionCache,
    /// The words from `PC` on.
    words: [Word; 3],
    /// Where the first of them is, if they are there at all.
    head: Option<u32>,
    holding: Option<Holding>,
    fetches: u32,
    pub activity: Activity,
    clock: Clock,
}

impl Pipeline {
    pub(super) const fn new() -> Self {
        Self {
            cache: InstructionCache::new(),
            words: [Word::NONE; 3],
            head: None,
            holding: None,
            fetches: 0,
            activity: Activity::NONE,
            clock: Clock::ZERO,
        }
    }

    /// Empty the pipe, so that it is filled again from the PC.
    pub(super) fn flush(&mut self) {
        self.head = None;
        self.holding = None;
    }

    /// Everything but the cache's contents, which a reset only makes invalid.
    pub(super) fn reset(&mut self) {
        self.cache.clear();
        self.flush();
        self.activity = Activity::NONE;
        self.clock = Clock::ZERO;
    }
}

impl<M: Model> Cpu<M> {
    /// Whether the cache, the pipe and the clock of a 68020 are modelled.
    pub(super) const fn pipelined(&self) -> bool {
        self.is_68020() && self.wants_exact()
    }

    /// Empty the instruction cache and the pipe, as a host has to when it
    /// changes code behind the processor's back and does not have the guest's
    /// own software do it. It does nothing with [`super::PrefetchModel::Fast`],
    /// which reads every word as it needs it.
    pub fn flush_instruction_cache(&mut self) {
        self.pipeline.cache.clear();
        self.pipeline.flush();
    }

    /// Take the word at the PC from the pipe.
    #[inline(never)]
    pub(super) fn pipe_word(&mut self, bus: &mut impl Bus) -> Result<u16, BusErrorKind> {
        let pc = self.registers.pc;
        if self.pipeline.head != Some(pc) {
            self.pipeline.flush();
            self.refill_pipe(bus);
        }
        let word = self.pipeline.words[0];
        if let Some(kind) = word.fault {
            let fc = self.program_fc();
            self.record_fault(pc, true, fc, 2);
            self.fault.instruction = true;
            return Err(kind);
        }
        let (next, starts) = self.fetch_to_pipe(bus, pc.wrapping_add(6));
        let pipeline = &mut self.pipeline;
        pipeline.words = [pipeline.words[1], pipeline.words[2], next];
        self.registers.pc = pc.wrapping_add(2);
        pipeline.head = Some(self.registers.pc);

        let activity = &mut pipeline.activity;
        if activity.taken_count == 1 {
            activity.extension = word.value;
        }
        if let Some(taken) = activity.taken.get_mut(activity.taken_count) {
            *taken = Taken {
                needs: word.fetch,
                starts,
            };
            activity.taken_count += 1;
        }
        Ok(word.value)
    }

    /// Fill the empty pipe from the PC.
    fn refill_pipe(&mut self, bus: &mut impl Bus) {
        let pc = self.registers.pc;
        let mut fetches = [None; 2];
        let mut count = 0;
        for index in 0..3 {
            let address = pc.wrapping_add(2 * index as u32);
            let (word, fetch) = self.fetch_to_pipe(bus, address);
            self.pipeline.words[index] = word;
            if fetch.is_some() {
                fetches[count] = fetch;
                // Three words are in two long words at most.
                count = 1;
            }
        }
        self.pipeline.head = Some(pc);
        self.pipeline.activity.refill = fetches;
        self.pipeline.activity.refilling = true;
    }

    /// The word at `address`, and the fetch it took if it was in neither the
    /// holding register nor the cache.
    fn fetch_to_pipe(&mut self, bus: &mut impl Bus, address: u32) -> (Word, Option<Fetch>) {
        let long = address & !3;
        let word = |holding: Holding| Word {
            value: (holding.data >> if address & 2 == 0 { 16 } else { 0 }) as u16,
            fault: holding.fault,
            fetch: holding.fetch,
        };
        if let Some(holding) = self.pipeline.holding {
            if holding.address == long {
                return (word(holding), None);
            }
        }
        let fc = self.program_fc();
        let cacr = self.control.cacr;
        let cached = self.pipeline.cache.get(long, fc);
        let mut holding = Holding {
            address: long,
            data: cached.unwrap_or(0),
            fault: None,
            fetch: 0,
        };
        let mut fetch = None;
        if cacr & ENABLE == 0 || cached.is_none() {
            self.pipeline.fetches = self.pipeline.fetches.wrapping_add(1).max(1);
            holding.fetch = self.pipeline.fetches;
            fetch = Some(Fetch {
                number: holding.fetch,
                extra: bus.wait_states(long, AccessSize::Long, fc, true),
            });
            match bus.read_u32_fc(long, fc) {
                Ok(data) => {
                    holding.data = data;
                    if cacr & (ENABLE | FREEZE) == ENABLE {
                        self.pipeline.cache.put(long, fc, data);
                    }
                }
                Err(error) => holding.fault = Some(error.kind),
            }
        }
        self.pipeline.holding = Some(holding);
        (word(holding), fetch)
    }

    /// Remember an operand access for the clock.
    #[inline(never)]
    pub(super) fn note_access(
        &mut self,
        bus: &mut impl Bus,
        address: u32,
        size: AccessSize,
        fc: FunctionCode,
        read: bool,
    ) {
        // An operand that crosses into another long word takes two cycles.
        let cycles = 1 + u32::from((address & 3) + size.bytes() > 4);
        let waits = bus.wait_states(address, size, fc, read);
        let extra = (cycles - 1) * BUS_CYCLE + cycles * waits;
        let activity = &mut self.pipeline.activity;
        if read {
            activity.reads += 1;
            activity.read_extra += extra;
        } else {
            activity.writes += 1;
            activity.write_extra += extra;
            activity.last_write_extra = waits;
        }
    }

    /// Remember the extension word of an indexed operand for the clock.
    pub(super) fn note_index(&mut self, word: u16) {
        if self.pipelined() {
            let activity = &mut self.pipeline.activity;
            if let Some(slot) = activity.index_words.get_mut(activity.index_count) {
                *slot = word;
                activity.index_count += 1;
            }
        }
    }

    /// Give the current instruction a time that the tables have a formula for.
    pub(super) fn note_clocks(&mut self, clocks: u32) {
        if self.pipelined() {
            self.pipeline.activity.clocks = Some(clocks);
        }
    }

    /// Remember that a `DBcc` counted.
    pub(super) fn note_counted(&mut self) {
        if self.pipelined() {
            self.pipeline.activity.counted = true;
        }
    }

    /// Fill the pipe if the instruction emptied it, and count its time.
    #[inline(never)]
    pub(super) fn finish_pipelined(&mut self, bus: &mut impl Bus) {
        let opcode = self.current_ir;
        let moved = self.pipeline.head != Some(self.registers.pc);
        let activity = &mut self.pipeline.activity;
        activity.is_68882 = matches!(self.config.fpu, FpuVariant::Mc68882);
        if opcode & 0xF8C0 == 0xE8C0 {
            // Bit fields go over the bus a byte at a time here, and those that
            // change the field read it twice.
            let changes = matches!(opcode >> 8 & 7, 2 | 4 | 6 | 7);
            let bytes = activity.reads / if changes { 2 } else { 1 };
            if bytes != 0 {
                let cycles = 1 + bytes / 5;
                activity.regroup(cycles, if changes { cycles } else { 0 });
            }
        }
        if opcode & 0xFB80 == 0x4880 && opcode & 0x38 != 0 {
            let count = activity.reads.max(activity.writes);
            activity.clocks = Some(timing::move_multiple(opcode & 0x0400 == 0, count));
        }
        let branched = moved || self.now.flow_changed;
        let cost = timing::instruction(opcode, &self.pipeline.activity, branched);
        if cost.refill.is_some() || moved {
            self.pipeline.flush();
            self.refill_pipe(bus);
        }
        self.run_clock(&cost);
    }

    /// Fill the pipe for the handler of `exception`, and count the time it took
    /// to get there.
    #[inline(never)]
    pub(super) fn finish_exception(
        &mut self,
        bus: &mut impl Bus,
        exception: Exception,
        master: bool,
    ) {
        let (reads, writes) = timing::exception_cycles(exception, master);
        let fc = FunctionCode::SUPERVISOR_DATA;
        let stack = self.registers.a[7];
        let vector = self.vector_address;
        let read = bus.wait_states(vector, AccessSize::Long, fc, true);
        let write = bus.wait_states(stack, AccessSize::Long, fc, false);
        let activity = &mut self.pipeline.activity;
        activity.reads = reads;
        activity.read_extra = reads * read;
        activity.writes = writes;
        activity.write_extra = writes * write;
        activity.last_write_extra = write;
        self.pipeline.flush();
        self.refill_pipe(bus);
        self.run_clock(&timing::exception(exception, master));
    }

    /// Count the time of an exception that the host took itself.
    pub(super) fn abandon_pipelined(&mut self) {
        let cost = Cost {
            cached: 0,
            head: 0,
            lead: 0,
            tail: 0,
            refill: None,
            coprocessor: None,
        };
        self.pipeline.activity.reads = 0;
        self.pipeline.activity.writes = 0;
        self.run_clock(&cost);
    }

    fn run_clock(&mut self, cost: &Cost) {
        let pipeline = &mut self.pipeline;
        if pipeline.activity.refilling && cost.refill.is_none() {
            // The host moved the PC, and the pipe was filled in the step.
            for fetch in pipeline.activity.refill.iter().flatten() {
                pipeline.clock.run_waiting();
                let since = pipeline.clock.sequencer;
                pipeline.clock.waiting = Some((*fetch, since));
            }
        }
        pipeline.clock.run(cost, &pipeline.activity);
        pipeline.activity = Activity::NONE;
        let clock = &pipeline.clock;
        let finished = clock.sequencer.max(clock.written).max(clock.settled());
        self.cycles = self.cycles.max(finished);
    }
}

#[cfg(test)]
mod tests;
