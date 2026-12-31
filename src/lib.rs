//! An emulation core for the Motorola 68000 to 68040, with the MC68881/MC68882
//! and 68040 floating-point units.
//!
//! The crate is the processor only. A host provides memory and peripherals by
//! implementing [`bus::Bus`], creates a [`cpu::Cpu`] from a [`cpu::CpuConfig`],
//! and steps it. There are no dependencies and no allocation.
//!
//! # Where to start
//!
//! - [`bus::Bus`] is what a host implements. Six methods are required.
//! - [`cpu::Cpu`] is the processor. The [`cpu`] module describes how to run it:
//!   stepping, interrupts, `STOP`, host-handled traps and snapshots.
//! - [`cpu::PrefetchModel`] chooses between speed and bus-level timing.
//! - [`fpu`] has the 80-bit arithmetic, which also works without a CPU.
//!
//! # Example
//!
//! ```
//! use core68k::cpu::{Cpu, CpuConfig, CpuVariant, FpuVariant, PrefetchModel};
//!
//! let mut cpu = Cpu::new(CpuConfig {
//!     variant: CpuVariant::Mc68030,
//!     fpu: FpuVariant::Mc68882,
//!     prefetch_model: PrefetchModel::Fast,
//! });
//! cpu.registers_mut().pc = 0x1000;
//! assert!(cpu.registers().sr.supervisor());
//! ```
//!
//! The README has a complete program with a bus.
//!
//! # Cargo features
//!
//! - `disasm`: the `disasm` module, which names the family of an opcode.
//! - `trace`: `Cpu::trace_line`, for instruction traces.
//!
//! # Stability
//!
//! The stable host surface of 0.1 is [`cpu::Cpu::step`],
//! [`cpu::Cpu::step_with`], [`cpu::Cpu::run`], [`cpu::Cpu::run_instructions`],
//! [`cpu::Cpu::snapshot`], [`cpu::Cpu::restore`] and
//! [`cpu::Cpu::invalidate_prefetch`]. Breaking changes need a version bump.

#![no_std]
#![forbid(unsafe_code)]

pub mod bus;
pub mod cpu;
#[cfg(feature = "disasm")]
pub mod disasm;
pub mod fpu;

#[cfg(test)]
extern crate std;

#[cfg(test)]
pub(crate) mod test_support;

/// Compiles and runs the README's examples as tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;
