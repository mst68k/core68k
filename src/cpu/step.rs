//! Stepping: one instruction, batch runs, snapshots.

use super::exceptions::Exception;
use super::sr::StatusRegister;
use super::{
    BatchInfo, Cpu, CpuHalt, CpuSnapshot, ExecError, Model, Progress, RunStop, StepInfo, BKPT,
};
use crate::bus::Bus;

/// One traced instruction (feature `trace`).
#[cfg(feature = "trace")]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct TraceLine {
    /// Address of the instruction.
    pub pc: u32,
    /// Its opcode word.
    pub opcode: u16,
    /// Cycles it spent.
    pub cycles: u32,
}

impl<M: Model> Cpu<M> {
    /// The last completed step as a trace line (feature `trace`).
    #[cfg(feature = "trace")]
    pub fn trace_line(&self, info: StepInfo) -> TraceLine {
        TraceLine {
            pc: info.pc_before,
            opcode: self.current_ir,
            cycles: info.cycles,
        }
    }
    /// Execute one instruction (or take one pending exception).
    pub fn step(&mut self, bus: &mut impl Bus) -> Result<StepInfo, CpuHalt> {
        self.step_with(bus, |_, _, _| false)
    }

    /// Like [`Cpu::step`], but `take` sees an instruction's exception first.
    ///
    /// This is for a host that supplies its own system software: it can run an
    /// A-line trap, or stop on an illegal instruction, with no vector table and
    /// nothing written to the guest's stack. `take` is called before the frame
    /// is built, with the registers as the instruction left them and
    /// [`Cpu::instruction_pc`] holding the instruction's address. It returns
    /// `true` when it has dealt with the exception; on `false` the CPU takes the
    /// exception as usual. Trace exceptions and interrupts are not offered.
    ///
    /// After `true`, execution goes on at the program counter. For an A-line or
    /// F-line word and for `TRAP` that is already past the opcode word, and for
    /// [`Exception::UnimplementedLineF`] past the whole instruction. For an
    /// illegal instruction or a privilege violation it is still the instruction
    /// itself, so `take` has to move it or the same exception comes up again. If
    /// `take` changes the program counter with
    /// [`PrefetchModel::Exact`](super::PrefetchModel::Exact), it also has to call
    /// [`Cpu::invalidate_prefetch`].
    #[inline]
    pub fn step_with<B: Bus>(
        &mut self,
        bus: &mut B,
        take: impl FnOnce(&mut Self, &mut B, Exception) -> bool,
    ) -> Result<StepInfo, CpuHalt> {
        self.step_opcode(bus, None, take)
    }

    /// What [`Cpu::step_with`] does when the last step, or the host, left
    /// something to do before the next instruction. `None` is to go on with it.
    #[cold]
    pub(super) fn before_instruction(
        &mut self,
        bus: &mut impl Bus,
    ) -> Option<Result<StepInfo, CpuHalt>> {
        if self.halted {
            return Some(Err(CpuHalt::DoubleFault));
        }
        let interrupt = self
            .pending_interrupt_level()
            .filter(|&level| self.interrupt_unmasked(level));
        if self.stopped {
            if interrupt.is_none() {
                return Some(Err(CpuHalt::Stopped));
            }
            self.stopped = false;
        }
        let pc_before = self.registers.pc;
        let cycles_before = self.cycles;
        self.now = Progress::NONE;
        // A traced instruction's trace exception has a step of its own, before
        // any interrupt. `instruction_pc` still holds that instruction.
        let exception = if self.trace_pending {
            self.trace_pending = false;
            Exception::Trace
        } else {
            let level = interrupt?;
            self.instruction_pc = pc_before;
            self.pending_interrupt &= !(1 << level);
            Exception::Interrupt { level }
        };
        self.step_start_cycles = cycles_before;
        let result = self.raise_exception(bus, exception);
        Some(result.map(|()| self.step_info(pc_before, cycles_before)))
    }

    /// [`Cpu::step_with`], given the word at the PC if the host has read it.
    #[inline(always)]
    pub(super) fn step_opcode<B: Bus>(
        &mut self,
        bus: &mut B,
        opcode: Option<u16>,
        take: impl FnOnce(&mut Self, &mut B, Exception) -> bool,
    ) -> Result<StepInfo, CpuHalt> {
        if self.attention {
            let step = self.before_instruction(bus);
            self.attention =
                self.halted | self.stopped | self.trace_pending | (self.pending_interrupt != 0);
            if let Some(step) = step {
                return step;
            }
        }
        let pc_before = self.registers.pc;
        let cycles_before = self.cycles;
        self.now = Progress::NONE;
        self.instruction_pc = pc_before;
        if M::TIMED {
            self.step_start_cycles = cycles_before;
        } else {
            self.cycles = cycles_before.wrapping_add(4);
        }

        // The trace bits count as they were when the instruction started.
        let trace = self.registers.sr;
        let result = self.execute_next(bus, opcode);
        if trace.trace() {
            self.trace_pending = match result {
                Ok(()) => trace.bits() & StatusRegister::T1 != 0 || self.now.flow_changed,
                Err(exception) => exception.completes_instruction(),
            };
            self.attention |= self.trace_pending;
        }
        if let Err(exception) = result {
            if !take(self, bus, exception) {
                self.raise_exception(bus, exception)?;
            } else if self.pipelined() {
                self.abandon_pipelined();
            }
        }
        Ok(self.step_info(pc_before, cycles_before))
    }

    /// Fetch, unless `opcode` is the word already fetched, and execute the
    /// instruction at the PC. An exception comes back untaken, with the PC where
    /// [`Cpu::raise_exception`] expects it.
    #[inline(always)]
    pub(super) fn execute_next(
        &mut self,
        bus: &mut impl Bus,
        opcode: Option<u16>,
    ) -> Result<(), Exception> {
        let pc_before = self.registers.pc;
        let opcode = if self.exact() {
            self.prefetch_word(bus, false)
                .map_err(Exception::from_bus_error)?
        } else if self.pipelined() {
            self.pipe_word(bus).map_err(Exception::from_bus_error)?
        } else {
            let word = match opcode {
                Some(word) => word,
                None => self
                    .read_instruction(bus, pc_before)
                    .map_err(Exception::from_bus_error)?,
            };
            self.registers.pc = pc_before.wrapping_add(2);
            self.charge(4);
            word
        };
        self.current_ir = opcode;
        if !self.is_32_bit() || !(bus.can_fail() || self.paged()) {
            return self.execute_opcode(bus, opcode, pc_before);
        }
        // A 68020 resumes a faulted instruction from the state in its stack
        // frame. Here the frame leads back to the start of the instruction, so
        // undo what it did to the registers. (An odd address for the PC is
        // found before anything changes: see `check_target`.)
        let mut before = self.registers;
        before.pc = pc_before;
        let result = self.execute_opcode(bus, opcode, pc_before);
        if let Err(Exception::BusError | Exception::AddressError) = result {
            self.registers = before;
        }
        result
    }

    #[inline(always)]
    pub(super) fn execute_opcode(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
        pc_before: u32,
    ) -> Result<(), Exception> {
        match self.execute(bus, opcode) {
            Ok(()) => {
                if self.exact() {
                    if self.now.fill_suppressed {
                        self.now.fill_suppressed = false;
                    } else {
                        self.fill_prefetch(bus).map_err(Exception::from_bus_error)?;
                    }
                } else if !self.is_32_bit() && self.registers.pc & 1 != 0 {
                    // The fast model has no prefetch, so a branch to an odd
                    // address is detected here.
                    let pc = self.registers.pc;
                    self.record_odd_target(pc);
                    return Err(Exception::AddressError);
                } else if self.pipelined() {
                    self.finish_pipelined(bus);
                }
                Ok(())
            }
            Err(error) => self.unfinished(bus, opcode, error, pc_before),
        }
    }

    /// `opcode`, which began at `pc_before`, ended in `error`. The exception, or
    /// for a `BKPT` the result of what the host has in its place.
    #[cold]
    #[inline(never)]
    pub(super) fn unfinished(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
        error: ExecError,
        pc_before: u32,
    ) -> Result<(), Exception> {
        if opcode & 0xFFF8 == BKPT && !self.is_68000() {
            let replacement = bus.breakpoint_ack((opcode & 7) as u8);
            match replacement {
                // Another BKPT would only ask again.
                Some(opcode) if self.is_32_bit() && !self.is_68040() && opcode & 0xFFF8 != BKPT => {
                    self.current_ir = opcode;
                    return self.execute_opcode(bus, opcode, pc_before);
                }
                _ => {}
            }
        }
        Err(self.exception_of(error, pc_before))
    }

    /// The exception an instruction that began at `pc_before` ends in.
    pub(super) fn exception_of(&mut self, error: ExecError, pc_before: u32) -> Exception {
        match error {
            // The 68000 stacks the program counter as it stands when the
            // fault occurs (extension words already fetched).
            ExecError::Bus(error) if !self.now.reserved_extension => {
                Exception::from_bus_error(error)
            }
            ExecError::Bus(_) | ExecError::Illegal => {
                self.registers.pc = pc_before;
                Exception::IllegalInstruction
            }
            ExecError::Privilege => {
                self.registers.pc = pc_before;
                Exception::PrivilegeViolation
            }
            ExecError::Exception(exception) => exception,
        }
    }

    /// Run until `max_cycles` have elapsed or the CPU halts.
    ///
    /// Returns the cycles spent and the halt reason, if any. The last
    /// instruction can go past `max_cycles`. While the CPU is stopped by `STOP`
    /// this returns at once, having spent none.
    pub fn run(&mut self, bus: &mut impl Bus, max_cycles: u32) -> (u32, Option<CpuHalt>) {
        let start = self.cycles;
        while self.cycles - start < u64::from(max_cycles) {
            if let Err(halt) = self.step(bus) {
                return ((self.cycles - start) as u32, Some(halt));
            }
        }
        ((self.cycles - start) as u32, None)
    }

    /// Run up to `max_instructions`, stopping before an instruction at
    /// `stop_at` when given. Registers stay inside the CPU for the whole
    /// run, so a host need not copy them in and out per instruction.
    pub fn run_instructions<B: Bus>(
        &mut self,
        bus: &mut B,
        max_instructions: u64,
        stop_at: Option<u32>,
    ) -> BatchInfo {
        let start_cycles = self.cycles;
        let mut instructions = 0u64;
        let stop = loop {
            if instructions >= max_instructions {
                break RunStop::Budget;
            }
            if stop_at == Some(self.registers.pc) {
                break RunStop::AtAddress;
            }
            match self.step(bus) {
                Ok(_) => instructions += 1,
                Err(halt) => break RunStop::Halted(halt),
            }
        };
        BatchInfo {
            instructions,
            cycles: (self.cycles - start_cycles) as u32,
            stop,
            pc: self.registers.pc,
        }
    }

    /// Drop every prefetched or cached instruction word, as a host must
    /// after it changes the PC, or code behind the processor's back. The next step
    /// fetches again from the current PC.
    pub fn invalidate_prefetch(&mut self) {
        self.prefetch.clear();
        self.prefetch_next = self.registers.pc;
        self.extension_pending = false;
        self.flush_instruction_cache();
    }

    /// Capture [`CpuSnapshot`]. Transient state (prefetch, pipe, pending
    /// traps) is not captured; see [`Cpu::restore`].
    pub fn snapshot(&self) -> CpuSnapshot {
        CpuSnapshot {
            registers: self.registers,
            control: self.control,
            fpu: self.fpu,
            mmu: self.mmu.registers,
            cycles: self.cycles,
            stopped: self.stopped,
            halted: self.halted,
        }
    }

    /// Restore a [`Cpu::snapshot`]. Prefetch, pipe and pending interrupt /
    /// trace / FPU-trap state are cleared, so execution resumes by
    /// fetching afresh at the restored PC.
    pub fn restore(&mut self, snapshot: &CpuSnapshot) {
        self.registers = snapshot.registers;
        self.control = snapshot.control;
        self.fpu = snapshot.fpu;
        self.mmu.registers = snapshot.mmu;
        self.cycles = snapshot.cycles;
        self.stopped = snapshot.stopped;
        self.halted = snapshot.halted;
        self.pending_interrupt = 0;
        self.trace_pending = false;
        self.pending_fpu_trap = None;
        self.state_frame = None;
        self.attention = self.halted | self.stopped;
        self.instruction_pc = snapshot.registers.pc;
        self.invalidate_prefetch();
    }

    pub(super) fn step_info(&self, pc_before: u32, cycles_before: u64) -> StepInfo {
        StepInfo {
            cycles: (self.cycles - cycles_before) as u32,
            pc_before,
            pc_after: self.registers.pc,
        }
    }
}
