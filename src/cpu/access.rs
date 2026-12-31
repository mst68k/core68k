//! Variant helpers, timing helpers and the bus access layer.

use super::exceptions::FaultInfo;
use super::mmu::{Failure, Kind, Paged};
use super::sr::StatusRegister;
use super::{Cpu, CpuVariant, Model, PrefetchModel, Size};
use crate::bus::{AccessSize, Bus, BusErrorKind, FunctionCode};
impl<M: Model> Cpu<M> {
    pub(super) const fn variant(&self) -> CpuVariant {
        match M::VARIANT {
            Some(variant) => variant,
            None => self.config.variant,
        }
    }

    pub(super) const fn wants_exact(&self) -> bool {
        let model = match M::PREFETCH {
            Some(model) => model,
            None => self.config.prefetch_model,
        };
        matches!(model, PrefetchModel::Exact)
    }

    /// Whether the prefetch queue of a 68000 or 68010 and its bus cycles are
    /// modelled. [`Cpu::pipelined`] is for what a 68020 has instead.
    pub(super) const fn exact(&self) -> bool {
        self.wants_exact() && !self.is_32_bit()
    }

    pub(super) const fn is_68000(&self) -> bool {
        matches!(self.variant(), CpuVariant::Mc68000)
    }

    /// `value` as this processor's status register can hold it: only the 68020
    /// and later have `T0` and `M`.
    pub(super) const fn implemented_sr(&self, value: u16) -> StatusRegister {
        StatusRegister::from_bits(value & if self.is_32_bit() { 0xF71F } else { 0xA71F })
    }

    /// Whether this is a 68020 or one of its successors, EC versions
    /// included. This is about the instruction set, not the bus width:
    /// a 68EC020 is 32-bit here and 24-bit in [`Cpu::address_mask`].
    pub(super) const fn is_32_bit(&self) -> bool {
        matches!(
            self.variant(),
            CpuVariant::Mc68020
                | CpuVariant::Mc68EC020
                | CpuVariant::Mc68030
                | CpuVariant::Mc68EC030
                | CpuVariant::Mc68040
                | CpuVariant::Mc68EC040
        )
    }

    /// The 68020 alone (and its EC version): the only parts with
    /// `CALLM`/`RTM` and with the modelled instruction cache and pipe.
    pub(super) const fn is_68020(&self) -> bool {
        matches!(self.variant(), CpuVariant::Mc68020 | CpuVariant::Mc68EC020)
    }

    /// A 68040 or its EC version, for everything but the MMU and FPU,
    /// which [`Cpu::mmu_kind`] and the FPU variant decide.
    pub(super) const fn is_68040(&self) -> bool {
        matches!(self.variant(), CpuVariant::Mc68040 | CpuVariant::Mc68EC040)
    }

    /// The memory management unit of this processor, if it has one.
    pub(super) const fn mmu_kind(&self) -> Option<Kind> {
        match self.variant() {
            CpuVariant::Mc68030 => Some(Kind::Mc68030),
            CpuVariant::Mc68040 => Some(Kind::Mc68040),
            _ => None,
        }
    }

    /// Whether accesses go through the memory management unit.
    #[inline(always)]
    pub(super) const fn paged(&self) -> bool {
        match self.mmu_kind() {
            Some(kind) => self.mmu.active(kind),
            None => false,
        }
    }

    /// `bus` behind the memory management unit.
    pub(super) fn paged_bus<'a, B: Bus>(&'a mut self, bus: &'a mut B) -> Paged<'a, B> {
        Paged {
            kind: self.mmu_kind().unwrap_or(Kind::Mc68030),
            mmu: &mut self.mmu,
            bus,
            locked: self.now.locked,
        }
    }

    /// Note that a 68040 empties its pipe for the instruction, which `T0`
    /// traces then (M68040UM 8.2.6).
    pub(super) fn synchronize(&mut self) {
        self.now.flow_changed |= self.is_68040();
    }

    // Both function codes are worked out without a branch, so that a bus that
    // ignores them pays nothing.
    pub(super) const fn program_fc(&self) -> FunctionCode {
        FunctionCode(FunctionCode::USER_PROGRAM.0 | self.supervisor_fc())
    }

    /// The bit that tells a supervisor function code from a user one.
    pub(super) const fn supervisor_fc(&self) -> u8 {
        (self.registers.sr.bits() >> 11) as u8 & 4
    }

    pub(super) const fn data_fc(&self) -> FunctionCode {
        FunctionCode(FunctionCode::USER_DATA.0 | self.supervisor_fc())
    }

    /// Note that an operand's address is relative to the PC or not. All are
    /// data to a 68040 (M68040UM 3.4).
    pub(super) fn set_operand_space(&mut self, space: FunctionCode) {
        self.now.operand_space = if self.is_68040() {
            FunctionCode::USER_DATA.0
        } else {
            space.0
        };
    }

    /// The function code for reading the operand whose address was worked out
    /// last.
    pub(super) const fn operand_fc(&self) -> FunctionCode {
        FunctionCode(self.now.operand_space | self.supervisor_fc())
    }

    /// Count `cycles`, if this model counts them as it goes.
    #[inline]
    pub(super) fn charge(&mut self, cycles: u32) {
        if M::TIMED && !self.pipelined() {
            self.cycles += u64::from(cycles);
        }
    }

    /// Charge internal (non-bus) cycles to both the bus and the CPU.
    #[inline]
    pub(super) fn idle(&mut self, bus: &mut impl Bus, cycles: u32) {
        if M::TIMED && cycles != 0 && !self.pipelined() {
            bus.idle(cycles);
            self.charge(cycles);
        }
    }

    /// Complete an instruction whose documented total cycle count is known.
    ///
    /// Fills the prefetch queue, then idles for whatever remains of `total`.
    pub(super) fn finish_instruction(
        &mut self,
        bus: &mut impl Bus,
        total: u32,
    ) -> Result<(), BusErrorKind> {
        if self.exact() {
            self.fill_prefetch(bus)?;
        }
        let elapsed = (self.cycles - self.step_start_cycles) as u32;
        self.idle(bus, total.saturating_sub(elapsed));
        Ok(())
    }

    /// Complete an instruction whose bus activity after the idle is a single
    /// final prefetch (the DIV microcode runs the division first).
    pub(super) fn finish_instruction_idle_first(
        &mut self,
        bus: &mut impl Bus,
        total: u32,
    ) -> Result<(), BusErrorKind> {
        self.flush_extension_prefetch(bus)?;
        let elapsed = (self.cycles - self.step_start_cycles) as u32;
        self.idle(bus, total.saturating_sub(elapsed).saturating_sub(4));
        if self.exact() {
            self.fill_prefetch(bus)?;
        }
        Ok(())
    }

    /// Restart prefetching after a control/status transfer.
    ///
    /// Charges `idle_cycles`, then refills the queue with the words at the
    /// new `PC` and `PC + 2`.
    pub(super) fn restart_prefetch(
        &mut self,
        bus: &mut impl Bus,
        idle_cycles: u32,
    ) -> Result<(), BusErrorKind> {
        self.now.flow_changed = true;
        // An operand-extension refill still owed runs before the restart.
        self.flush_extension_prefetch(bus)?;
        self.idle(bus, idle_cycles);
        if self.exact() {
            self.prefetch.clear();
            self.prefetch_next = self.registers.pc;
            self.extension_pending = false;
            self.fetch_prefetch_word(bus)?;
            self.fetch_prefetch_word(bus)?;
        }
        Ok(())
    }

    /// Restart prefetching after a branch, discarding the old queue.
    pub(super) fn restart_prefetch_discard(
        &mut self,
        bus: &mut impl Bus,
        idle_cycles: u32,
    ) -> Result<(), BusErrorKind> {
        self.now.flow_changed = true;
        self.idle(bus, idle_cycles);
        if self.exact() {
            self.prefetch.clear();
            self.prefetch_next = self.registers.pc;
            self.extension_pending = false;
            self.fetch_prefetch_word(bus)?;
            self.fetch_prefetch_word(bus)?;
        }
        Ok(())
    }

    /// Fill the prefetch queue, then charge trailing internal cycles.
    ///
    /// Used by instructions whose execution time follows the last bus cycle
    /// (for example the extra four cycles of a long register ADD).
    pub(super) fn idle_after_prefetch(
        &mut self,
        bus: &mut impl Bus,
        cycles: u32,
    ) -> Result<(), BusErrorKind> {
        if self.exact() {
            self.fill_prefetch(bus)?;
        }
        self.idle(bus, cycles);
        Ok(())
    }

    /// The read the 68000 makes of a destination `CLR`, `Scc` and `MOVE from SR`
    /// are about to overwrite. Later processors only write.
    pub(super) fn read_before_write(
        &mut self,
        bus: &mut impl Bus,
        address: u32,
        size: Size,
    ) -> Result<(), BusErrorKind> {
        if self.is_68000() {
            self.read_sized(bus, address, size)?;
        }
        Ok(())
    }

    /// Write a read-modify-write result.
    ///
    /// Unlike a plain MOVE, the 68000 writes the low word of a long result
    /// first (at `address + 2`), then the high word. The 68020 writes it whole.
    pub(super) fn write_rmw(
        &mut self,
        bus: &mut impl Bus,
        address: u32,
        size: Size,
        value: u32,
    ) -> Result<(), BusErrorKind> {
        if matches!(size, Size::Long) && !self.is_32_bit() {
            self.write_word_data(bus, address.wrapping_add(2), value as u16)?;
            self.write_word_data(bus, address, (value >> 16) as u16)
        } else {
            self.write_sized(bus, address, size, value)
        }
    }

    /// Run one prefetch during an internal cycle if the queue has room.
    pub(super) fn prefetch_during_internal(
        &mut self,
        bus: &mut impl Bus,
    ) -> Result<(), BusErrorKind> {
        if self.exact() && !self.prefetch.full() {
            self.fetch_prefetch_word(bus)?;
        }
        Ok(())
    }

    /// The address bus width, which is not the instruction-set width:
    /// the 68000, 68010 and 68EC020 drive 24 bits, the rest 32.
    pub(super) const fn address_mask(&self) -> u32 {
        match self.variant() {
            CpuVariant::Mc68000 | CpuVariant::Mc68010 | CpuVariant::Mc68EC020 => 0x00FF_FFFF,
            _ => 0xFFFF_FFFF,
        }
    }

    #[inline(always)]
    pub(super) fn checked_address(
        &self,
        address: u32,
        size: AccessSize,
    ) -> Result<u32, BusErrorKind> {
        if !self.is_32_bit() && !size.is_aligned(address) {
            Err(BusErrorKind::Address)
        } else {
            Ok(address & self.address_mask())
        }
    }

    /// Remember a failed access for the exception frame, and hand back its error.
    #[cold]
    pub(super) fn record_fault(&mut self, address: u32, read: bool, fc: FunctionCode, size: u8) {
        self.fault = FaultInfo {
            locked: self.now.locked,
            translation: self.mmu.failure.translation,
            second_page: self.mmu.failure.second_page,
            ..FaultInfo::new(address, self.current_ir, read, false, fc, size)
        };
        self.mmu.failure = Failure::NONE;
    }

    /// Remember that an instruction was to be fetched from `target`, which is
    /// odd.
    #[cold]
    pub(super) fn record_odd_target(&mut self, target: u32) {
        let fc = self.program_fc();
        self.record_fault(target, true, fc, 2);
        self.fault.instruction = true;
    }

    /// Read a word of the instruction stream.
    #[inline(always)]
    pub(super) fn read_instruction(
        &mut self,
        bus: &mut impl Bus,
        address: u32,
    ) -> Result<u16, BusErrorKind> {
        let fc = self.program_fc();
        let result = self.read16(bus, fc, address);
        if result.is_err() {
            self.fault.instruction = true;
        }
        result
    }

    /// [`Cpu::record_fault`], and hand back the error.
    #[cold]
    pub(super) fn failed_access(
        &mut self,
        kind: BusErrorKind,
        address: u32,
        read: bool,
        fc: FunctionCode,
        size: u8,
    ) -> BusErrorKind {
        self.record_fault(address, read, fc, size);
        kind
    }

    #[inline(always)]
    pub(super) fn read8(
        &mut self,
        bus: &mut impl Bus,
        fc: FunctionCode,
        address: u32,
    ) -> Result<u8, BusErrorKind> {
        let address = address & self.address_mask();
        if self.pipelined() {
            self.note_access(bus, address, AccessSize::Byte, fc, true);
        }
        if self.paged() {
            let value = self.read_paged(bus, address, AccessSize::Byte, fc)?;
            return Ok(value as u8);
        }
        match bus.read_u8_fc(address, fc) {
            Ok(done) => Ok(done),
            Err(error) => Err(self.failed_access(error.kind, address, true, fc, 1)),
        }
    }

    #[inline(always)]
    pub(super) fn read16(
        &mut self,
        bus: &mut impl Bus,
        fc: FunctionCode,
        address: u32,
    ) -> Result<u16, BusErrorKind> {
        if self.pipelined() {
            self.note_access(bus, address, AccessSize::Word, fc, true);
        }
        if self.paged() {
            let value = self.read_paged(bus, address, AccessSize::Word, fc)?;
            return Ok(value as u16);
        }
        let result = match self.checked_address(address, AccessSize::Word) {
            Ok(address) => bus.read_u16_fc(address, fc),
            Err(kind) => return Err(self.failed_access(kind, address, true, fc, 2)),
        };
        match result {
            Ok(done) => Ok(done),
            Err(error) => Err(self.failed_access(error.kind, address, true, fc, 2)),
        }
    }

    #[inline(always)]
    pub(super) fn read32(
        &mut self,
        bus: &mut impl Bus,
        fc: FunctionCode,
        address: u32,
    ) -> Result<u32, BusErrorKind> {
        if self.pipelined() {
            self.note_access(bus, address, AccessSize::Long, fc, true);
        }
        if self.paged() {
            return self.read_paged(bus, address, AccessSize::Long, fc);
        }
        let result = match self.checked_address(address, AccessSize::Long) {
            // One access on its 32-bit bus.
            Ok(address) if self.is_32_bit() => bus.read_u32_fc(address, fc),
            Ok(address) => bus.read_u16_fc(address, fc).and_then(|high| {
                let low = bus.read_u16_fc(address.wrapping_add(2), fc)?;
                Ok(u32::from(high) << 16 | u32::from(low))
            }),
            Err(kind) => return Err(self.failed_access(kind, address, true, fc, 4)),
        };
        match result {
            Ok(done) => Ok(done),
            Err(error) => Err(self.failed_access(error.kind, address, true, fc, 4)),
        }
    }

    #[inline(always)]
    pub(super) fn write8(
        &mut self,
        bus: &mut impl Bus,
        fc: FunctionCode,
        address: u32,
        value: u8,
    ) -> Result<(), BusErrorKind> {
        let address = address & self.address_mask();
        if self.pipelined() {
            self.note_access(bus, address, AccessSize::Byte, fc, false);
        }
        if self.paged() {
            return self.write_paged(bus, address, AccessSize::Byte, value.into(), fc);
        }
        match bus.write_u8_fc(address, value, fc) {
            Ok(done) => Ok(done),
            Err(error) => Err(self.failed_access(error.kind, address, false, fc, 1)),
        }
    }

    #[inline(always)]
    pub(super) fn write16(
        &mut self,
        bus: &mut impl Bus,
        fc: FunctionCode,
        address: u32,
        value: u16,
    ) -> Result<(), BusErrorKind> {
        if self.pipelined() {
            self.note_access(bus, address, AccessSize::Word, fc, false);
        }
        if self.paged() {
            return self.write_paged(bus, address, AccessSize::Word, value.into(), fc);
        }
        let result = match self.checked_address(address, AccessSize::Word) {
            Ok(address) => bus.write_u16_fc(address, value, fc),
            Err(kind) => return Err(self.failed_access(kind, address, false, fc, 2)),
        };
        match result {
            Ok(done) => Ok(done),
            Err(error) => Err(self.failed_access(error.kind, address, false, fc, 2)),
        }
    }

    #[inline(always)]
    pub(super) fn write32(
        &mut self,
        bus: &mut impl Bus,
        fc: FunctionCode,
        address: u32,
        value: u32,
    ) -> Result<(), BusErrorKind> {
        if self.pipelined() {
            self.note_access(bus, address, AccessSize::Long, fc, false);
        }
        if self.paged() {
            return self.write_paged(bus, address, AccessSize::Long, value, fc);
        }
        let result = match self.checked_address(address, AccessSize::Long) {
            // One access on its 32-bit bus.
            Ok(address) if self.is_32_bit() => bus.write_u32_fc(address, value, fc),
            Ok(address) => bus
                .write_u16_fc(address, (value >> 16) as u16, fc)
                .and_then(|()| bus.write_u16_fc(address.wrapping_add(2), value as u16, fc)),
            Err(kind) => return Err(self.failed_access(kind, address, false, fc, 4)),
        };
        match result {
            Ok(done) => Ok(done),
            Err(error) => Err(self.failed_access(error.kind, address, false, fc, 4)),
        }
    }

    /// Read through the memory management unit.
    #[inline(never)]
    pub(super) fn read_paged(
        &mut self,
        bus: &mut impl Bus,
        address: u32,
        size: AccessSize,
        fc: FunctionCode,
    ) -> Result<u32, BusErrorKind> {
        let value = self.paged_bus(bus).read(address, size, fc);
        value.map_err(|error| self.failed_access(error.kind, address, true, fc, size.bytes() as u8))
    }

    /// Write through the memory management unit.
    #[inline(never)]
    pub(super) fn write_paged(
        &mut self,
        bus: &mut impl Bus,
        address: u32,
        size: AccessSize,
        value: u32,
        fc: FunctionCode,
    ) -> Result<(), BusErrorKind> {
        let written = self.paged_bus(bus).write(address, size, value, fc);
        written
            .map_err(|error| self.failed_access(error.kind, address, false, fc, size.bytes() as u8))
    }
}
