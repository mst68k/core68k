//! CPU state: construction, register access, reset and interrupts.

use super::exceptions::FaultInfo;
use super::mmu::MmuRegisters;
use super::prefetch::Prefetch;
use super::registers::{ControlRegisters, Registers};
use super::sr::StatusRegister;
use super::{Cpu, CpuConfig, Model, Progress};
use core::marker::PhantomData;

use super::mmu::Mmu;
use super::pipeline::Pipeline;
use crate::bus::{Bus, BusError, FunctionCode};
use crate::fpu::arith::Intermediate;
use crate::fpu::{Extended80, FpuRegisters};

impl<M: Model> Cpu<M> {
    pub(super) const fn with_config(config: CpuConfig) -> Self {
        Self {
            model: PhantomData,
            config,
            now: Progress::NONE,
            registers: Registers::new(),
            cycles: 0,
            current_ir: 0,
            fault: FaultInfo::new(0, 0, true, true, FunctionCode::SUPERVISOR_PROGRAM, 2),
            trace_pending: false,
            pending_interrupt: 0,
            stopped: false,
            attention: false,
            instruction_pc: 0,
            vector_address: 0,
            prefetch: Prefetch::new(),
            prefetch_next: 0,
            extension_pending: false,
            pending_fpu_trap: None,
            exceptional_operand: Extended80::ZERO,
            intermediate: Intermediate::exact(Extended80::ZERO),
            state_frame: None,
            fpu_used: false,
            step_start_cycles: 0,
            halted: false,
            control: ControlRegisters::new(),
            fpu: FpuRegisters::new(),
            pipeline: Pipeline::new(),
            mmu: Mmu::new(),
        }
    }

    /// The active configuration.
    pub const fn config(&self) -> CpuConfig {
        self.config
    }

    /// The register file.
    pub const fn registers(&self) -> &Registers {
        &self.registers
    }

    /// Mutable access to the register file.
    ///
    /// After changing the PC with [`PrefetchModel::Exact`](super::PrefetchModel::Exact),
    /// call [`Cpu::invalidate_prefetch`]: the words fetched from the old address
    /// run otherwise. Change `S` or `M` with [`Registers::set_sr`], which also
    /// changes the stack pointer.
    pub fn registers_mut(&mut self) -> &mut Registers {
        &mut self.registers
    }

    /// The registers that `MOVEC` reaches.
    pub const fn control(&self) -> &ControlRegisters {
        &self.control
    }

    /// Mutable access to the registers that `MOVEC` reaches. Nothing checks
    /// that the processor has the one that is set, or the bits it is set to.
    pub fn control_mut(&mut self) -> &mut ControlRegisters {
        &mut self.control
    }

    /// The registers of the 68030's or 68040's memory management unit.
    pub const fn mmu(&self) -> &MmuRegisters {
        &self.mmu.registers
    }

    /// Mutable access to those registers. Nothing checks what they are set to,
    /// and translations that are cached already stay until they are flushed.
    pub fn mmu_mut(&mut self) -> &mut MmuRegisters {
        &mut self.mmu.registers
    }

    /// Whether the processor executed `STOP` and is waiting for an interrupt.
    pub const fn is_stopped(&self) -> bool {
        self.stopped
    }

    /// Whether the processor has stopped for good after a double fault.
    pub const fn is_halted(&self) -> bool {
        self.halted
    }

    /// The floating-point register file.
    pub const fn fpu(&self) -> &FpuRegisters {
        &self.fpu
    }

    /// Mutable access to the floating-point register file. The registers count
    /// as used from here on, so `FSAVE` has something to save.
    pub fn fpu_mut(&mut self) -> &mut FpuRegisters {
        self.fpu_used = true;
        &mut self.fpu
    }

    /// Address of the instruction being executed, or of the last one.
    pub const fn instruction_pc(&self) -> u32 {
        self.instruction_pc
    }

    /// Total cycles executed since construction or reset.
    pub const fn cycles(&self) -> u64 {
        self.cycles
    }

    /// Load the initial stack pointer and program counter from the reset
    /// vectors and enter supervisor mode with interrupts masked.
    pub fn reset(&mut self, bus: &mut impl Bus) -> Result<(), BusError> {
        let ssp = bus.read_u32(0)?;
        let pc = bus.read_u32(4)?;
        self.registers = Registers::new();
        self.registers.sr = StatusRegister::from_bits(0x2700);
        self.registers.a[7] = ssp;
        self.registers.pc = pc;
        self.cycles = 0;
        self.stopped = false;
        self.halted = false;
        self.trace_pending = false;
        self.reset_fpu();
        self.control = ControlRegisters::new();
        self.pending_interrupt = 0;
        self.attention = false;
        self.prefetch = Prefetch::new();
        self.pipeline.reset();
        self.mmu.reset();
        self.extension_pending = false;
        self.prefetch_next = self.registers.pc;
        if self.exact() {
            // The 68000 prefetches two words after reset.
            let fc = FunctionCode::SUPERVISOR_PROGRAM;
            let first = self
                .read16(bus, fc, self.registers.pc)
                .map_err(|kind| self.access_error(kind))?;
            let second = self
                .read16(bus, fc, self.registers.pc.wrapping_add(2))
                .map_err(|kind| self.access_error(kind))?;
            self.prefetch.set(first, second);
            self.prefetch_next = self.registers.pc.wrapping_add(4);
            self.charge(8);
        }
        Ok(())
    }

    /// Request an interrupt at `level` (1-7). It is taken at the next
    /// instruction boundary if it is above the current mask, and stays pending
    /// until then. Level 7 is always taken, and level 0 does nothing.
    ///
    /// Each level is latched once however often it is requested, and taking it
    /// clears it. Request it again if the device still asserts its line after
    /// the handler has run.
    pub fn request_interrupt(&mut self, level: u8) {
        if level == 0 {
            return;
        }
        // Latched as a bitmask so a lower interrupt survives a higher one.
        self.pending_interrupt |= 1 << (level & 7);
        self.attention = true;
    }

    pub(super) fn pending_interrupt_level(&self) -> Option<u8> {
        if self.pending_interrupt == 0 {
            None
        } else {
            Some(7 - self.pending_interrupt.leading_zeros() as u8)
        }
    }

    pub(super) fn interrupt_unmasked(&self, level: u8) -> bool {
        // Level 7 is non-maskable on the 68000.
        level == 7 || level > self.registers.sr.interrupt_mask()
    }
}
