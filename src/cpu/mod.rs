//! The CPU core, for the 68000 to the 68040.
//!
//! # Running
//!
//! [`Cpu::reset`] loads the stack pointer and PC from the vectors at address 0.
//! A host with no vectors can set them through [`Cpu::registers_mut`] instead.
//! Then:
//!
//! - [`Cpu::step`] executes one instruction or takes one pending exception.
//! - [`Cpu::step_with`] does the same, but offers an instruction's exception to
//!   the host first.
//! - [`Cpu::run`] steps until a number of cycles has passed.
//! - [`Cpu::run_instructions`] steps for a number of instructions, or up to an
//!   address.
//!
//! An exception that the guest handles is not an error: the step that takes it
//! returns `Ok`. Only [`CpuHalt`] is an error.
//!
//! # Interrupts and `STOP`
//!
//! [`Cpu::request_interrupt`] latches a level, which is taken before a later
//! instruction once the interrupt mask allows it. [`Bus::interrupt_ack`] can
//! supply a vector; the default is the autovector. Taking the interrupt clears
//! the latch, so the host requests it again for a device that still asserts its
//! line.
//!
//! The step that executes `STOP` returns `Ok`. Each one after it returns
//! [`CpuHalt::Stopped`], and adds no cycles, until an interrupt is taken. A host
//! that derives device time from [`Cpu::cycles`] has to advance it by other
//! means meanwhile. [`CpuHalt::DoubleFault`] lasts until [`Cpu::reset`].
//!
//! # Changing the PC or code from the host
//!
//! With [`PrefetchModel::Exact`], instruction words that were fetched already
//! are run even if the PC or memory has changed since. Call
//! [`Cpu::invalidate_prefetch`] after setting the PC or writing over code. With
//! [`PrefetchModel::Fast`] this is not needed, but it does no harm.
//!
//! # Cycle counts
//!
//! With [`PrefetchModel::Exact`], cycles are modelled for the 68000, 68010 and
//! 68020. With [`PrefetchModel::Fast`], and always on the 68030 and 68040, they
//! are nominal: use them for pacing and not for measurement. A [`Fast68020`]
//! counts 4 for every instruction.

pub mod ea;
pub mod exceptions;
pub mod flags;
pub mod prefetch;
pub mod registers;
pub mod sr;

mod access;
mod addsub;
mod bcd;
mod bitfield;
mod bits;
mod cas;
mod control;
mod dispatch;
mod f_line;
mod fetch;
mod logic;
mod misc;
mod mmu;
mod module;
mod movem;
mod muldiv;
mod pack;
mod pipeline;
mod raise;
mod shift;
mod state;
mod step;
mod supervisor;
mod timing;

pub use self::mmu::MmuRegisters;
#[cfg(feature = "trace")]
pub use self::step::TraceLine;

use core::marker::PhantomData;

// Shared names for the `cpu` submodules (including the test modules, which
// glob-import this module). Some are used only there since the step/fetch/
// access code moved into its own files.
#[allow(unused_imports)]
use self::ea::Ea;
#[allow(unused_imports)]
use self::exceptions::{
    write_format8_frame, write_frame_32_bit, write_group0_frame, write_group12_frame,
    write_interrupt_frame, write_short_frame, Exception, FaultInfo, Trapped,
};
#[allow(unused_imports)]
use self::f_line::StateFrame;
#[allow(unused_imports)]
use self::mmu::{Failure, Kind, Mmu, Paged};
#[allow(unused_imports)]
use self::pipeline::Pipeline;
#[allow(unused_imports)]
use self::prefetch::Prefetch;
#[allow(unused_imports)]
use self::registers::{ControlRegisters, Registers};
#[allow(unused_imports)]
use self::sr::StatusRegister;
#[allow(unused_imports)]
use crate::bus::{AccessSize, Bus, BusError, BusErrorKind, FunctionCode};
#[allow(unused_imports)]
use crate::fpu::arith::Intermediate;
#[allow(unused_imports)]
use crate::fpu::{Extended80, FpuRegisters};

/// Width of an operand.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Size {
    /// 8 bits.
    Byte,
    /// 16 bits.
    Word,
    /// 32 bits.
    Long,
}

impl Size {
    /// Width in bits.
    pub const fn bits(self) -> u32 {
        match self {
            Self::Byte => 8,
            Self::Word => 16,
            Self::Long => 32,
        }
    }

    /// Mask of the low `bits` bits.
    pub const fn mask(self) -> u32 {
        match self {
            Self::Byte => 0x00FF,
            Self::Word => 0xFFFF,
            Self::Long => 0xFFFF_FFFF,
        }
    }

    /// The most significant bit of an operand of this size.
    pub const fn sign_bit(self) -> u32 {
        1 << (self.bits() - 1)
    }

    /// Truncate a value to this size.
    pub const fn truncate(self, value: u32) -> u32 {
        value & self.mask()
    }

    /// Sign-extend a value of this size to 32 bits.
    pub const fn sign_extend(self, value: u32) -> u32 {
        let shift = 32 - self.bits();
        ((value << shift) as i32 >> shift) as u32
    }
}

/// Which processor variant to emulate.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CpuVariant {
    /// Motorola 68000.
    Mc68000,
    /// Motorola 68010.
    Mc68010,
    /// Motorola 68020.
    Mc68020,
    /// Motorola 68EC020: a 68020 on a 24-bit address bus.
    Mc68EC020,
    /// Motorola 68030, with its memory management unit.
    Mc68030,
    /// Motorola 68EC030: a 68030 without its memory management unit.
    Mc68EC030,
    /// Motorola 68040, with its memory management unit. Without an FPU it is a
    /// 68LC040.
    Mc68040,
    /// Motorola 68EC040: a 68040 without FPU or memory management unit.
    /// Use it with [`FpuVariant::None`].
    Mc68EC040,
}

/// Which floating-point coprocessor is present.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FpuVariant {
    /// No FPU: `F`-line instructions raise the F-line exception.
    None,
    /// MC68881.
    Mc68881,
    /// MC68882.
    Mc68882,
    /// The FPU of the 68040, which leaves the functions, packed decimal and
    /// more to software.
    Mc68040,
}

/// How bus activity is modelled.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PrefetchModel {
    /// On a 68000 or 68010, run the two-word prefetch queue and put every bus
    /// cycle on its clock. On a 68020, run the instruction cache and the
    /// three-word pipe, and count the clocks from its manual's tables with the
    /// overlap between one instruction and the next. On a 68030 or 68040 it is
    /// the same as [`PrefetchModel::Fast`].
    Exact,
    /// Fetch operands on demand; `PC` semantics are identical.
    Fast,
}

/// CPU configuration.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CpuConfig {
    /// Processor variant.
    pub variant: CpuVariant,
    /// Floating-point coprocessor, if any.
    pub fpu: FpuVariant,
    /// Bus/prefetch model.
    pub prefetch_model: PrefetchModel,
}

impl CpuConfig {
    /// A 68000 with no FPU and the fast prefetch model.
    pub const fn new() -> Self {
        Self {
            variant: CpuVariant::Mc68000,
            fpu: FpuVariant::None,
            prefetch_model: PrefetchModel::Fast,
        }
    }
}

impl Default for CpuConfig {
    fn default() -> Self {
        Self::new()
    }
}

/// Outcome of a completed instruction or exception.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct StepInfo {
    /// Cycles spent by this step.
    pub cycles: u32,
    /// Program counter before the step.
    pub pc_before: u32,
    /// Program counter after the step.
    pub pc_after: u32,
}

/// A condition that stops normal instruction execution.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CpuHalt {
    /// A bus error occurred while stacking an exception frame.
    DoubleFault,
    /// The CPU executed `STOP` and is waiting for an interrupt.
    Stopped,
}

/// Why [`Cpu::run_instructions`] stopped.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RunStop {
    /// The instruction budget was spent.
    Budget,
    /// The next instruction is at the requested address.
    AtAddress,
    /// The CPU halted or stopped.
    Halted(CpuHalt),
}

/// Outcome of [`Cpu::run_instructions`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct BatchInfo {
    /// Instructions executed.
    pub instructions: u64,
    /// Cycles spent.
    pub cycles: u32,
    /// Why the run stopped.
    pub stop: RunStop,
    /// Program counter when the run stopped.
    pub pc: u32,
}

/// Full architectural state, for a host save-state or debugger snapshot.
/// No `serde`: a host derives its own file format on this.
#[derive(Clone, Copy, Debug)]
pub struct CpuSnapshot {
    /// Data/address registers, PC and SR.
    pub registers: Registers,
    /// `MOVEC` registers (VBR, CACR, stack pointers, ...).
    pub control: ControlRegisters,
    /// Floating-point registers and control/status.
    pub fpu: FpuRegisters,
    /// 68030/68040 MMU registers.
    pub mmu: MmuRegisters,
    /// Total cycles at the snapshot.
    pub cycles: u64,
    /// Whether `STOP` is in effect.
    pub stopped: bool,
    /// Whether a double fault halted the CPU.
    pub halted: bool,
}

/// Internal result of executing one instruction.
#[derive(Clone, Copy, Debug)]
enum ExecError {
    Bus(BusErrorKind),
    Illegal,
    Privilege,
    Exception(Exception),
}

/// `BKPT #0`. The number is in the low three bits.
const BKPT: u16 = 0x4848;

impl From<BusErrorKind> for ExecError {
    fn from(error: BusErrorKind) -> Self {
        Self::Bus(error)
    }
}

/// What a [`Cpu`] type settles when it is compiled.
///
/// [`Configured`] settles nothing: the [`CpuConfig`] decides at run time, and
/// one type does for every processor. A host that only ever runs one kind can
/// name it in the type instead, and gets code with no such decisions in it.
pub trait Model: Copy + core::fmt::Debug {
    /// The processor, if the type fixes it.
    const VARIANT: Option<CpuVariant>;
    /// The bus model, if the type fixes it.
    const PREFETCH: Option<PrefetchModel>;
    /// Whether the cycles of each instruction are added up. Without this every
    /// instruction counts as 4, and the bus is never told of idle cycles.
    const TIMED: bool;
}

/// The configuration decides everything at run time.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Configured {}

impl Model for Configured {
    const VARIANT: Option<CpuVariant> = None;
    const PREFETCH: Option<PrefetchModel> = None;
    const TIMED: bool = true;
}

/// A 68020 with the fast bus model, which does not time its instructions: the
/// fast model's cycles are not a 68020's in any case.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fast68020 {}

impl Model for Fast68020 {
    const VARIANT: Option<CpuVariant> = Some(CpuVariant::Mc68020);
    const PREFETCH: Option<PrefetchModel> = Some(PrefetchModel::Fast);
    const TIMED: bool = false;
}

/// What an instruction has done so far that the rest of it, or its exception,
/// needs to know.
#[derive(Clone, Copy, Debug)]
struct Progress {
    source_was_memory: bool,
    reserved_extension: bool,
    /// It loaded the PC or the SR, or had a 68040 empty its pipe, which is what
    /// `T0` traces.
    flow_changed: bool,
    /// It has started on an indivisible read and write.
    locked: bool,
    fill_suppressed: bool,
    /// Function code of the operand in user mode: the program space for one
    /// addressed relative to the PC, the data space for any other.
    operand_space: u8,
    index_idle: u8,
    predec_idle: u8,
}

impl Progress {
    const NONE: Self = Self {
        source_was_memory: false,
        reserved_extension: false,
        flow_changed: false,
        locked: false,
        fill_suppressed: false,
        operand_space: FunctionCode::USER_DATA.0,
        index_idle: 2,
        predec_idle: 2,
    };
}

/// A processor of the 68000 family.
///
/// [`Cpu::new`] makes one that is configured at run time, and
/// [`Cpu::fast_68020`] one whose processor and bus model are part of its type.
/// The [module documentation](self) describes how to run it.
#[derive(Clone, Debug)]
pub struct Cpu<M: Model = Configured> {
    model: PhantomData<M>,
    config: CpuConfig,
    /// What the current instruction has done so far.
    now: Progress,
    registers: Registers,
    cycles: u64,
    current_ir: u16,
    /// The last access that failed.
    fault: FaultInfo,
    /// The last instruction was traced and its trace exception is due.
    trace_pending: bool,
    pending_interrupt: u8,
    stopped: bool,
    /// Set with any of `halted`, `stopped`, `trace_pending` and
    /// `pending_interrupt`: the next step has something else to do first.
    attention: bool,
    instruction_pc: u32,
    /// Where the last exception vector was read from.
    vector_address: u32,
    prefetch: Prefetch,
    prefetch_next: u32,
    extension_pending: bool,
    pending_fpu_trap: Option<u8>,
    /// What FSAVE tells the handler of the last floating-point exception.
    exceptional_operand: Extended80,
    /// The last result of a 68040's FPU before it was rounded.
    intermediate: Intermediate,
    /// What FSAVE saves on a 68040 after an exception.
    state_frame: Option<StateFrame>,
    /// An FPU instruction has run since the last reset or NULL `FRESTORE`.
    fpu_used: bool,
    step_start_cycles: u64,
    halted: bool,
    control: ControlRegisters,
    fpu: FpuRegisters,
    pipeline: Pipeline,
    mmu: Mmu,
}

impl Cpu {
    /// Create a CPU with the given configuration, in supervisor mode with a
    /// zeroed register file. Call [`Cpu::reset`] to load the reset vectors, or
    /// set the registers and call [`Cpu::invalidate_prefetch`].
    pub const fn new(config: CpuConfig) -> Self {
        Self::with_config(config)
    }
}

impl Cpu<Fast68020> {
    /// Create a 68020 with the fast bus model and this FPU, as [`Cpu::new`]
    /// does.
    pub const fn fast_68020(fpu: FpuVariant) -> Self {
        Self::with_config(CpuConfig {
            variant: CpuVariant::Mc68020,
            fpu,
            prefetch_model: PrefetchModel::Fast,
        })
    }

    /// [`Cpu::step_with`] for a host that has read `opcode`, the word at the PC,
    /// itself. It is not read again, unless something else has to happen first:
    /// if a trace exception or an interrupt is due, the step takes that and does
    /// not run `opcode`. Read the word at the new PC for the next step.
    #[inline(always)]
    pub fn step_fetched<B: Bus>(
        &mut self,
        bus: &mut B,
        opcode: u16,
        take: impl FnOnce(&mut Self, &mut B, Exception) -> bool,
    ) -> Result<StepInfo, CpuHalt> {
        self.step_opcode(bus, Some(opcode), take)
    }
}

#[cfg(test)]
mod system_tests;

#[cfg(test)]
mod tests;
