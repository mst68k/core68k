//! Instruction fetch and the 68000 prefetch queue.

use super::prefetch::Prefetch;
use super::{Cpu, Model};
use crate::bus::{Bus, BusErrorKind};
impl<M: Model> Cpu<M> {
    #[inline(always)]
    pub(super) fn fetch_word(&mut self, bus: &mut impl Bus) -> Result<u16, BusErrorKind> {
        if self.exact() {
            return self.prefetch_word(bus, true);
        }
        if self.pipelined() {
            return self.pipe_word(bus);
        }
        let address = self.registers.pc;
        let word = self.read_instruction(bus, address)?;
        self.registers.pc = address.wrapping_add(2);
        self.charge(4);
        Ok(word)
    }

    /// Consume one word from the prefetch queue.
    ///
    /// `extension` marks instruction-stream operand words, whose refill is
    /// deferred until the next data access or the end of the instruction.
    pub(super) fn prefetch_word(
        &mut self,
        bus: &mut impl Bus,
        extension: bool,
    ) -> Result<u16, BusErrorKind> {
        if !self.prefetch.ir_valid() {
            self.fetch_prefetch_word(bus)?;
        }
        let word = match self.prefetch.pop() {
            Some(word) => word,
            None => return Err(BusErrorKind::Bus),
        };
        self.registers.pc = self.registers.pc.wrapping_add(2);
        if extension {
            self.extension_pending = true;
        }
        Ok(word)
    }

    pub(super) fn fetch_prefetch_word(&mut self, bus: &mut impl Bus) -> Result<(), BusErrorKind> {
        let address = self.prefetch_next;
        let word = self.read_instruction(bus, address)?;
        self.prefetch.push_back(word);
        self.prefetch_next = address.wrapping_add(2);
        self.charge(4);
        Ok(())
    }

    /// Perform a deferred refill after an extension-word fetch, if any.
    pub(super) fn flush_extension_prefetch(
        &mut self,
        bus: &mut impl Bus,
    ) -> Result<(), BusErrorKind> {
        if !self.exact() || !self.extension_pending {
            return Ok(());
        }
        self.extension_pending = false;
        self.fetch_prefetch_word(bus)
    }

    pub(super) fn fill_prefetch(&mut self, bus: &mut impl Bus) -> Result<(), BusErrorKind> {
        while !self.prefetch.full() {
            self.fetch_prefetch_word(bus)?;
        }
        Ok(())
    }

    /// Fetch the first two words of an exception handler.
    pub(super) fn prefetch_handler(&mut self, bus: &mut impl Bus) -> Result<(), BusErrorKind> {
        let address = self.registers.pc;
        let first = self.read_instruction(bus, address)?;
        self.prefetch.push_back(first);
        self.charge(4);
        self.idle(bus, 2);
        let second = self.read_instruction(bus, address.wrapping_add(2))?;
        self.prefetch.push_back(second);
        self.charge(4);
        self.prefetch_next = address.wrapping_add(4);
        Ok(())
    }

    /// Load the prefetch queue directly (test harness support).
    pub fn set_prefetch(&mut self, ir: u16, irc: u16) {
        self.prefetch.set(ir, irc);
        self.prefetch_next = self.registers.pc.wrapping_add(4);
        self.extension_pending = false;
    }

    /// The current prefetch queue.
    pub const fn prefetch(&self) -> &Prefetch {
        &self.prefetch
    }

    pub(super) fn fetch_long(&mut self, bus: &mut impl Bus) -> Result<u32, BusErrorKind> {
        let high = self.fetch_word(bus)?;
        let low = self.fetch_word(bus)?;
        Ok(u32::from(high) << 16 | u32::from(low))
    }
}
