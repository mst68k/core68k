//! The memory/peripheral interface a 68000 host machine implements.
//!
//! A minimal host only needs the six `read_*`/`write_*` methods. The `_fc`
//! variants, [`Bus::idle`], [`Bus::reset_asserted`], [`Bus::interrupt_ack`] and
//! [`Bus::breakpoint_ack`] have defaults, so a simple bus pays nothing for them; a bus that wants to
//! reproduce real bus activity (function codes, idle cycles, interrupt
//! acknowledge) overrides them.

use core::fmt;

/// Width of a bus access.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AccessSize {
    /// One byte.
    Byte,
    /// Two bytes.
    Word,
    /// Four bytes.
    Long,
}

impl AccessSize {
    /// Size in bytes.
    pub const fn bytes(self) -> u32 {
        match self {
            Self::Byte => 1,
            Self::Word => 2,
            Self::Long => 4,
        }
    }

    /// Whether `address` is aligned for this access size.
    ///
    /// The 68000/68010 only require *word* alignment: a long access is two
    /// word cycles, so an address that is 2 mod 4 is legal. Only the 68020
    /// can access unaligned operands.
    pub const fn is_aligned(self, address: u32) -> bool {
        match self {
            Self::Byte => true,
            Self::Word | Self::Long => address & 1 == 0,
        }
    }
}

/// The 68000 function code driven during a bus cycle.
///
/// The value is the three-bit code as it appears on `FC2..FC0`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FunctionCode(pub u8);

impl FunctionCode {
    /// User data space (`FC = 1`).
    pub const USER_DATA: Self = Self(1);
    /// User program space (`FC = 2`).
    pub const USER_PROGRAM: Self = Self(2);
    /// Supervisor data space (`FC = 5`).
    pub const SUPERVISOR_DATA: Self = Self(5);
    /// Supervisor program space (`FC = 6`).
    pub const SUPERVISOR_PROGRAM: Self = Self(6);
    /// CPU space, used for interrupt acknowledge (`FC = 7`).
    pub const CPU: Self = Self(7);

    /// Whether this access is a program-space (instruction) fetch.
    pub const fn is_program(self) -> bool {
        matches!(self, Self::USER_PROGRAM | Self::SUPERVISOR_PROGRAM)
    }
}

impl fmt::Display for FunctionCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match *self {
            Self::USER_DATA => "user data",
            Self::USER_PROGRAM => "user program",
            Self::SUPERVISOR_DATA => "supervisor data",
            Self::SUPERVISOR_PROGRAM => "supervisor program",
            Self::CPU => "CPU",
            _ => "reserved",
        };
        write!(f, "{name} (FC={})", self.0)
    }
}

/// Why a bus access failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BusErrorKind {
    /// The device asserted `BERR` (unmapped memory, device fault, ...).
    Bus,
    /// The 68000/68010 rejected an odd word/long address.
    Address,
}

/// A failed bus access, carrying the faulting address when known.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct BusError {
    /// Whether this was a bus error or an address error.
    pub kind: BusErrorKind,
    /// The address that faulted, if the source knows it.
    pub address: Option<u32>,
}

impl BusError {
    /// A `BERR`-style bus error.
    pub const fn bus(address: u32) -> Self {
        Self {
            kind: BusErrorKind::Bus,
            address: Some(address),
        }
    }

    /// A 68000/68010 address error (odd word/long address).
    pub const fn address(address: u32) -> Self {
        Self {
            kind: BusErrorKind::Address,
            address: Some(address),
        }
    }
}

impl fmt::Display for BusError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.kind, self.address) {
            (BusErrorKind::Bus, Some(address)) => write!(f, "bus error at {address:#010X}"),
            (BusErrorKind::Address, Some(address)) => {
                write!(f, "address error at {address:#010X}")
            }
            (BusErrorKind::Bus, None) => f.write_str("bus error"),
            (BusErrorKind::Address, None) => f.write_str("address error"),
        }
    }
}

/// Big-endian memory and peripherals.
///
/// Implementations must return [`BusError`] rather than panicking for
/// unmapped or faulting accesses: the CPU turns those into exceptions.
///
/// What the CPU asks for depends on the processor:
///
/// - The 68000, 68010 and 68EC020 have 24 address lines, so the top byte of
///   every address is already clear.
/// - The 68000 and 68010 access a long operand as two words. They raise the
///   address error for an odd word or long address themselves, without calling
///   the bus.
/// - The 68020 and later make word and long accesses at any address, odd ones
///   included.
/// - After a bus error, the 68020 and later run the instruction again from the
///   start, so accesses that it made before the error are repeated.
pub trait Bus {
    /// Read one byte.
    fn read_u8(&mut self, address: u32) -> Result<u8, BusError>;
    /// Read one big-endian word.
    fn read_u16(&mut self, address: u32) -> Result<u16, BusError>;
    /// Read one big-endian long.
    fn read_u32(&mut self, address: u32) -> Result<u32, BusError>;
    /// Write one byte.
    fn write_u8(&mut self, address: u32, value: u8) -> Result<(), BusError>;
    /// Write one big-endian word.
    fn write_u16(&mut self, address: u32, value: u16) -> Result<(), BusError>;
    /// Write one big-endian long.
    fn write_u32(&mut self, address: u32, value: u32) -> Result<(), BusError>;

    /// Read one byte with a function code.
    fn read_u8_fc(&mut self, address: u32, _fc: FunctionCode) -> Result<u8, BusError> {
        self.read_u8(address)
    }
    /// Read one word with a function code.
    fn read_u16_fc(&mut self, address: u32, _fc: FunctionCode) -> Result<u16, BusError> {
        self.read_u16(address)
    }
    /// Read one long with a function code.
    fn read_u32_fc(&mut self, address: u32, _fc: FunctionCode) -> Result<u32, BusError> {
        self.read_u32(address)
    }
    /// Write one byte with a function code.
    fn write_u8_fc(&mut self, address: u32, value: u8, _fc: FunctionCode) -> Result<(), BusError> {
        self.write_u8(address, value)
    }
    /// Write one word with a function code.
    fn write_u16_fc(
        &mut self,
        address: u32,
        value: u16,
        _fc: FunctionCode,
    ) -> Result<(), BusError> {
        self.write_u16(address, value)
    }
    /// Write one long with a function code.
    fn write_u32_fc(
        &mut self,
        address: u32,
        value: u32,
        _fc: FunctionCode,
    ) -> Result<(), BusError> {
        self.write_u32(address, value)
    }

    /// An indivisible test-and-set cycle: return the old byte and leave
    /// `old | 0x80` in memory.
    fn tas(&mut self, address: u32, _fc: FunctionCode) -> Result<u8, BusError> {
        let old = self.read_u8(address)?;
        self.write_u8(address, old | 0x80)?;
        Ok(old)
    }

    /// Called for internal (non-bus) CPU cycles. A 68020 works while its bus is
    /// busy, so none of its time is only that, and the
    /// [`Exact`](crate::cpu::PrefetchModel::Exact) model does not call this for
    /// one.
    fn idle(&mut self, _cycles: u32) {}

    /// How many wait states each bus cycle of an access has: the clocks past
    /// the three that the 68020's shortest cycle takes. A device on a narrower
    /// port can count the cycles that it adds here too.
    ///
    /// Only the [`Exact`](crate::cpu::PrefetchModel::Exact) model of the 68020
    /// asks, once for each access. It counts a second cycle itself for an
    /// operand that crosses a long-word boundary.
    fn wait_states(
        &mut self,
        _address: u32,
        _size: AccessSize,
        _fc: FunctionCode,
        _read: bool,
    ) -> u32 {
        0
    }

    /// Called when the `RESET` instruction asserts the reset line.
    fn reset_asserted(&mut self) {}

    /// Whether an access can return an error. On a bus where none ever does, a
    /// 68020 need not keep the registers it would go back to. This is a promise:
    /// return `false` only if no access ever returns an error.
    fn can_fail(&self) -> bool {
        true
    }

    /// Interrupt acknowledge.
    ///
    /// Return `Some(vector)` for a vectored interrupt, or `None` for
    /// autovectoring.
    fn interrupt_ack(&mut self, _level: u8) -> Option<u8> {
        None
    }

    /// Breakpoint acknowledge, for `BKPT #number` on the 68010 and 68020.
    ///
    /// Return `Some(opcode)` for the 68020 to execute that instead, with its
    /// extension words taken from after the `BKPT`. `None`, a bus error on the
    /// real cycle, makes the `BKPT` an illegal instruction. It always is one on
    /// the 68010, which runs the cycle and ignores the answer.
    fn breakpoint_ack(&mut self, _number: u8) -> Option<u16> {
        None
    }
}

impl<B: Bus + ?Sized> Bus for &mut B {
    fn read_u8(&mut self, address: u32) -> Result<u8, BusError> {
        (**self).read_u8(address)
    }
    fn read_u16(&mut self, address: u32) -> Result<u16, BusError> {
        (**self).read_u16(address)
    }
    fn read_u32(&mut self, address: u32) -> Result<u32, BusError> {
        (**self).read_u32(address)
    }
    fn write_u8(&mut self, address: u32, value: u8) -> Result<(), BusError> {
        (**self).write_u8(address, value)
    }
    fn write_u16(&mut self, address: u32, value: u16) -> Result<(), BusError> {
        (**self).write_u16(address, value)
    }
    fn write_u32(&mut self, address: u32, value: u32) -> Result<(), BusError> {
        (**self).write_u32(address, value)
    }
    fn read_u8_fc(&mut self, address: u32, fc: FunctionCode) -> Result<u8, BusError> {
        (**self).read_u8_fc(address, fc)
    }
    fn read_u16_fc(&mut self, address: u32, fc: FunctionCode) -> Result<u16, BusError> {
        (**self).read_u16_fc(address, fc)
    }
    fn read_u32_fc(&mut self, address: u32, fc: FunctionCode) -> Result<u32, BusError> {
        (**self).read_u32_fc(address, fc)
    }
    fn write_u8_fc(&mut self, address: u32, value: u8, fc: FunctionCode) -> Result<(), BusError> {
        (**self).write_u8_fc(address, value, fc)
    }
    fn write_u16_fc(&mut self, address: u32, value: u16, fc: FunctionCode) -> Result<(), BusError> {
        (**self).write_u16_fc(address, value, fc)
    }
    fn write_u32_fc(&mut self, address: u32, value: u32, fc: FunctionCode) -> Result<(), BusError> {
        (**self).write_u32_fc(address, value, fc)
    }
    fn tas(&mut self, address: u32, fc: FunctionCode) -> Result<u8, BusError> {
        (**self).tas(address, fc)
    }
    fn idle(&mut self, cycles: u32) {
        (**self).idle(cycles);
    }
    fn wait_states(&mut self, address: u32, size: AccessSize, fc: FunctionCode, read: bool) -> u32 {
        (**self).wait_states(address, size, fc, read)
    }
    fn reset_asserted(&mut self) {
        (**self).reset_asserted();
    }
    fn can_fail(&self) -> bool {
        (**self).can_fail()
    }
    fn interrupt_ack(&mut self, level: u8) -> Option<u8> {
        (**self).interrupt_ack(level)
    }
    fn breakpoint_ack(&mut self, number: u8) -> Option<u16> {
        (**self).breakpoint_ack(number)
    }
}
