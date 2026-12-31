//! The 68000 two-word instruction prefetch queue.
//!
//! The queue holds up to two fetched words. The head (`ir`) is the word at
//! `PC`; the back (`irc`) is the word at `PC + 2` once refilled. Refills are
//! performed lazily by the CPU at microcode points where the bus is free, so
//! either slot may be empty at any moment.

/// Instruction prefetch queue state.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Prefetch {
    /// Word at the current program counter.
    pub ir: u16,
    /// Word at the program counter plus two.
    pub irc: u16,
    ir_valid: bool,
    irc_valid: bool,
}

impl Prefetch {
    /// An empty queue.
    pub const fn new() -> Self {
        Self {
            ir: 0,
            irc: 0,
            ir_valid: false,
            irc_valid: false,
        }
    }

    /// Load a known queue, as a test harness does from a vector's initial
    /// state.
    pub fn set(&mut self, ir: u16, irc: u16) {
        self.ir = ir;
        self.irc = irc;
        self.ir_valid = true;
        self.irc_valid = true;
    }

    /// Empty the queue (after a control transfer or an exception).
    pub fn clear(&mut self) {
        self.ir_valid = false;
        self.irc_valid = false;
    }

    /// Whether the head word is present.
    pub const fn ir_valid(&self) -> bool {
        self.ir_valid
    }

    /// Whether both queue slots are present.
    pub const fn full(&self) -> bool {
        self.ir_valid && self.irc_valid
    }

    /// Add a fetched word to the back of the queue.
    ///
    /// Does nothing if the queue is already full.
    pub fn push_back(&mut self, word: u16) {
        if !self.ir_valid {
            self.ir = word;
            self.ir_valid = true;
        } else if !self.irc_valid {
            self.irc = word;
            self.irc_valid = true;
        }
    }

    /// Consume the head word.
    ///
    /// Returns `None` if the head is empty; the caller must refill first.
    pub fn pop(&mut self) -> Option<u16> {
        if !self.ir_valid {
            return None;
        }
        let word = self.ir;
        self.ir = self.irc;
        self.ir_valid = self.irc_valid;
        self.irc_valid = false;
        Some(word)
    }
}
