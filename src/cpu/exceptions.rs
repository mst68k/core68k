//! Exception vectors and stack frames.
//!
//! The vector table is 256 longwords at `$000000`, so a vector supplies only
//! the new program counter; the status register is adjusted by the CPU. Frame
//! layouts follow the *M68000 Family Programmer's Reference Manual*,
//! Appendix B.

use crate::bus::{Bus, BusError, BusErrorKind, FunctionCode};

use super::CpuVariant;

/// A CPU exception that can be dispatched through the vector table.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Exception {
    /// Initial reset.
    Reset,
    /// `BERR` on a bus access.
    BusError,
    /// Odd word/long access on 68000/68010.
    AddressError,
    /// Undefined opcode.
    IllegalInstruction,
    /// Division by zero.
    ZeroDivide,
    /// `CHK` failed.
    Chk,
    /// `TRAPV` with `V` set.
    Trapv,
    /// Privileged instruction in user mode.
    PrivilegeViolation,
    /// Trace exception after a traced instruction.
    Trace,
    /// `A`-line opcode.
    LineA,
    /// `F`-line opcode with no coprocessor to run it, or an encoding the
    /// coprocessor does not have. The frame points at the instruction.
    LineF,
    /// A floating-point instruction the 68040 leaves to software, or any for a
    /// 68LC040. The frame points at the next instruction and has the address of
    /// the operand; `FPIAR` holds this one's address.
    UnimplementedLineF {
        /// Where the operand is, or 0 if it is not in memory.
        address: u32,
    },
    /// A floating-point exception trap, with its vector (48-55).
    FpuTrap {
        /// Its vector number.
        vector: u8,
    },
    /// The same from a store to memory or a data register, which is reported at
    /// once. The operand is, or on a 68040 would be, at `address`.
    FpuStoreTrap {
        /// Its vector number.
        vector: u8,
        /// Where the operand is.
        address: u32,
    },
    /// `PMOVE` loaded something into a register of the 68030's MMU that it
    /// cannot work with.
    MmuConfiguration,
    /// Bad stack frame detected by `RTE`.
    FormatError,
    /// Interrupt at `level` (1-7).
    Interrupt {
        /// The interrupt level, 1-7.
        level: u8,
    },
    /// `TRAP #n`.
    Trap {
        /// The number in the instruction, 0-15.
        number: u8,
    },
}

impl Exception {
    /// The vector number used by this exception.
    pub const fn vector(self) -> u8 {
        match self {
            Self::Reset => 0,
            Self::BusError => 2,
            Self::AddressError => 3,
            Self::IllegalInstruction => 4,
            Self::ZeroDivide => 5,
            Self::Chk => 6,
            Self::Trapv => 7,
            Self::PrivilegeViolation => 8,
            Self::Trace => 9,
            Self::LineA => 10,
            Self::LineF | Self::UnimplementedLineF { .. } => 11,
            Self::FpuTrap { vector } | Self::FpuStoreTrap { vector, .. } => vector,
            Self::FormatError => 14,
            Self::MmuConfiguration => 56,
            Self::Interrupt { level } => 24 + level,
            Self::Trap { number } => 32 + number,
        }
    }

    /// Whether this exception uses a group 0 (bus/address error) frame on the
    /// 68000/68010.
    pub const fn uses_group0_frame(self) -> bool {
        matches!(self, Self::BusError | Self::AddressError)
    }

    /// Whether the instruction that raised this ran to its end, so that tracing
    /// it still means something: a trap does, an illegal instruction does not.
    /// These are the manual's group 2, which count as processing the instruction.
    pub const fn completes_instruction(self) -> bool {
        matches!(
            self,
            Self::ZeroDivide | Self::Chk | Self::Trapv | Self::Trap { .. } | Self::MmuConfiguration
        )
    }

    /// The exception for a failed bus access.
    pub const fn from_bus_error(error: BusErrorKind) -> Self {
        match error {
            BusErrorKind::Bus => Self::BusError,
            BusErrorKind::Address => Self::AddressError,
        }
    }
}

/// Details a bus or address error frame records about the faulting access.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FaultInfo {
    /// Address of the faulting access.
    pub address: u32,
    /// Instruction being executed when the fault occurred.
    pub instruction_register: u16,
    /// Whether the access was a read (`R/W` bit = 1).
    pub read: bool,
    /// Whether the access was an instruction fetch.
    pub instruction: bool,
    /// Function code driven during the access.
    pub function_code: FunctionCode,
    /// Width of the access in bytes.
    pub size: u8,
    /// Whether the processor was taking a group 0 or 1 exception at the time
    /// rather than processing an instruction (the 68000's `I/N` bit).
    pub not_instruction: bool,
    /// Whether the access was part of an indivisible read and write: those of
    /// `TAS`, `CAS` and `CAS2`.
    pub locked: bool,
    /// Whether the memory management unit refused it, and not the bus.
    pub translation: bool,
    /// Whether it did for the second of two pages.
    pub second_page: bool,
}

impl FaultInfo {
    /// Build fault details.
    pub const fn new(
        address: u32,
        instruction_register: u16,
        read: bool,
        instruction: bool,
        function_code: FunctionCode,
        size: u8,
    ) -> Self {
        Self {
            address,
            instruction_register,
            read,
            instruction,
            function_code,
            size,
            not_instruction: false,
            locked: false,
            translation: false,
            second_page: false,
        }
    }

    /// The 68000 group 0 "special status word".
    ///
    /// Hardware composes this from the instruction register with the access
    /// status in the low bits: bit 4 is `R/W` (1 = read) and bits 2-0 are the
    /// function code. The upper bits mirror the instruction register. This
    /// matches the published vector corpus; the programmer's reference manual
    /// only documents the low status bits.
    pub const fn status_word(self) -> u16 {
        (self.instruction_register & 0xFFE0)
            | (if self.read { 0x10u16 } else { 0 })
            | (if self.not_instruction { 0x08u16 } else { 0 })
            | (self.function_code.0 & 0x07) as u16
    }

    /// The 68010 special status word: instruction or data fetch, byte transfer,
    /// and the direction and function code of the access.
    const fn status_word_68010(self) -> u16 {
        (if self.instruction { 0x2000u16 } else { 0 })
            | (if self.read && !self.instruction {
                0x1000u16
            } else {
                0
            })
            | (if self.locked { 0x0800u16 } else { 0 })
            | (if self.size == 1 { 0x0200u16 } else { 0 })
            | (if self.read { 0x0100u16 } else { 0 })
            | (self.function_code.0 & 0x07) as u16
    }

    /// The 68020 special status word (*MC68020 User's Manual*, Figure 6-8).
    ///
    /// An instruction fetch is reported against pipe stage C. An address error
    /// sets only the rerun bit, not the fault bit.
    const fn status_word_68020(self, bus_error: bool) -> u16 {
        if self.instruction {
            return if bus_error { 0xA000 } else { 0x2000 };
        }
        let size = match self.size {
            1 => 0x10u16,
            2 => 0x20,
            _ => 0,
        };
        0x0100
            | (if self.locked { 0x80u16 } else { 0 })
            | (if self.read { 0x40u16 } else { 0 })
            | size
            | (self.function_code.0 & 0x07) as u16
    }

    /// The 68040 special status word (M68040UM 8.4.6.2). None of the four flags
    /// for something to go on with is set: an instruction starts again.
    const fn status_word_68040(self) -> u16 {
        // The spaces that only MOVES reaches have a transfer type of their own,
        // and so has MOVE16, which moves a line.
        let code = self.function_code.0 as u16 & 7;
        let alternate = matches!(code & 3, 0 | 3);
        let (size, kind) = match self.size {
            1 => (0x20u16, 0u16),
            2 => (0x40, 0),
            16 => (0x60, 0x08),
            _ => (0, 0),
        };
        (if self.second_page { 0x0800u16 } else { 0 })
            | (if self.translation { 0x0400u16 } else { 0 })
            | (if self.locked { 0x0200u16 } else { 0 })
            | (if self.read { 0x0100u16 } else { 0 })
            | size
            | (if alternate { 0x10 } else { kind })
            | code
    }
}

const STACK_FC: FunctionCode = FunctionCode::SUPERVISOR_DATA;

fn write(stack: &mut impl Bus, address: u32, value: u16) -> Result<(), BusError> {
    stack.write_u16_fc(address, value, STACK_FC)
}

/// Write a 68000 group 0 frame (7 words) below `sp` and return the new SP.
///
/// Layout from the new SP: status word, access address (long), instruction
/// register, status register, program counter (long).
pub fn write_group0_frame(
    stack: &mut impl Bus,
    sp: u32,
    sr: u16,
    pc: u32,
    fault: FaultInfo,
) -> Result<u32, BusError> {
    let new_sp = sp.wrapping_sub(14);
    // Exact 68000 push order: PC low, SR, PC high, IR, access address
    // low, status word, access address high.
    write(stack, new_sp + 12, pc as u16)?;
    write(stack, new_sp + 8, sr)?;
    write(stack, new_sp + 10, (pc >> 16) as u16)?;
    write(stack, new_sp + 6, fault.instruction_register)?;
    write(stack, new_sp + 4, fault.address as u16)?;
    write(stack, new_sp, fault.status_word())?;
    write(stack, new_sp + 2, (fault.address >> 16) as u16)?;
    Ok(new_sp)
}

/// Write a 68000 group 1/2 frame (3 words) below `sp` and return the new SP.
///
/// Layout: status register, program counter (long).
pub fn write_group12_frame(
    stack: &mut impl Bus,
    sp: u32,
    sr: u16,
    pc: u32,
) -> Result<u32, BusError> {
    let new_sp = sp.wrapping_sub(6);
    // Hardware push order: PC low, SR, PC high.
    write(stack, new_sp + 4, pc as u16)?;
    write(stack, new_sp, sr)?;
    write(stack, new_sp + 2, (pc >> 16) as u16)?;
    Ok(new_sp)
}

/// [`write_group12_frame`] for an interrupt, which the 68000 acknowledges once
/// the first word is written.
pub fn write_interrupt_frame<B: Bus>(
    stack: &mut B,
    sp: u32,
    sr: u16,
    pc: u32,
    acknowledge: impl FnOnce(&mut B),
) -> Result<u32, BusError> {
    let new_sp = sp.wrapping_sub(6);
    write(stack, new_sp + 4, pc as u16)?;
    acknowledge(stack);
    write(stack, new_sp, sr)?;
    write(stack, new_sp + 2, (pc >> 16) as u16)?;
    Ok(new_sp)
}

/// Write the four words every 68010 and 68020 frame starts with at `sp`.
fn write_header(
    stack: &mut impl Bus,
    sp: u32,
    sr: u16,
    pc: u32,
    format: u16,
) -> Result<(), BusError> {
    write(stack, sp, sr)?;
    write(stack, sp.wrapping_add(2), (pc >> 16) as u16)?;
    write(stack, sp.wrapping_add(4), pc as u16)?;
    write(stack, sp.wrapping_add(6), format)
}

fn write_long(stack: &mut impl Bus, address: u32, value: u32) -> Result<(), BusError> {
    write(stack, address, (value >> 16) as u16)?;
    write(stack, address.wrapping_add(2), value as u16)
}

/// Write a four-word frame and return the new SP: format `$0`, or `$1` for the
/// throwaway copy an interrupt taken in master state leaves on the interrupt
/// stack.
pub fn write_short_frame(
    stack: &mut impl Bus,
    sp: u32,
    sr: u16,
    pc: u32,
    vector: u8,
    throwaway: bool,
) -> Result<u32, BusError> {
    let new_sp = sp.wrapping_sub(8);
    write_header(stack, new_sp, sr, pc, format_word(throwaway as u8, vector))?;
    Ok(new_sp)
}

/// Write a six-word format `$2` frame and return the new SP. `pc` is the next
/// instruction and `instruction` the address of the one that trapped.
pub fn write_format2_frame(
    stack: &mut impl Bus,
    sp: u32,
    sr: u16,
    pc: u32,
    vector: u8,
    instruction: u32,
) -> Result<u32, BusError> {
    let new_sp = sp.wrapping_sub(12);
    write_header(stack, new_sp, sr, pc, format_word(2, vector))?;
    write_long(stack, new_sp.wrapping_add(8), instruction)?;
    Ok(new_sp)
}

/// Write the ten-word format `$9` frame of a coprocessor exception in the middle
/// of an instruction and return the new SP. The last long holds the address of
/// the operand (MC68881 User's Manual, 6.1.3).
pub fn write_format9_frame(
    stack: &mut impl Bus,
    sp: u32,
    sr: u16,
    pc: u32,
    vector: u8,
    instruction: u32,
    operand: u32,
) -> Result<u32, BusError> {
    let new_sp = sp.wrapping_sub(20);
    write_header(stack, new_sp, sr, pc, format_word(9, vector))?;
    write_long(stack, new_sp.wrapping_add(8), instruction)?;
    write_long(stack, new_sp.wrapping_add(12), 0)?;
    write_long(stack, new_sp.wrapping_add(16), operand)?;
    Ok(new_sp)
}

/// Write the 68010's 29-word format `$8` bus or address error frame and return
/// the new SP. The buffers and the 16 words of internal state are zero.
pub fn write_format8_frame(
    stack: &mut impl Bus,
    sp: u32,
    sr: u16,
    pc: u32,
    vector: u8,
    fault: FaultInfo,
) -> Result<u32, BusError> {
    let new_sp = sp.wrapping_sub(58);
    write_header(stack, new_sp, sr, pc, format_word(8, vector))?;
    write(stack, new_sp.wrapping_add(8), fault.status_word_68010())?;
    write_long(stack, new_sp.wrapping_add(10), fault.address)?;
    for offset in (14..58).step_by(2) {
        write(stack, new_sp.wrapping_add(offset), 0)?;
    }
    Ok(new_sp)
}

/// Write the 68020's 46-word format `$B` bus or address error frame and return
/// the new SP.
///
/// It holds what a handler can use: the special status word, the data fault
/// address and, for an instruction fetch, the stage B address, which is two past
/// the word that faulted. The rest is the processor's internal state, zero here.
pub fn write_format_b_frame(
    stack: &mut impl Bus,
    sp: u32,
    sr: u16,
    pc: u32,
    vector: u8,
    fault: FaultInfo,
) -> Result<u32, BusError> {
    let new_sp = sp.wrapping_sub(92);
    for offset in (8..92).step_by(2) {
        write(stack, new_sp.wrapping_add(offset), 0)?;
    }
    let bus_error = vector == Exception::BusError.vector();
    let status = fault.status_word_68020(bus_error);
    write(stack, new_sp.wrapping_add(0x0A), status)?;
    if fault.instruction {
        let stage_b = fault.address.wrapping_add(2);
        write_long(stack, new_sp.wrapping_add(0x24), stage_b)?;
    } else {
        write_long(stack, new_sp.wrapping_add(0x10), fault.address)?;
    }
    write_header(stack, new_sp, sr, pc, format_word(11, vector))?;
    Ok(new_sp)
}

/// Write the 68040's 30-word format `$7` access error frame and return the new
/// SP.
///
/// The faulted write is not among the three that a handler may have to finish,
/// as `pc` is that of the instruction, which makes it again. So no more of the
/// frame means anything than the special status word and the address.
pub fn write_format7_frame(
    stack: &mut impl Bus,
    sp: u32,
    sr: u16,
    pc: u32,
    vector: u8,
    fault: FaultInfo,
) -> Result<u32, BusError> {
    let new_sp = sp.wrapping_sub(60);
    for offset in (8..60).step_by(4) {
        write_long(stack, new_sp.wrapping_add(offset), 0)?;
    }
    let status = fault.status_word_68040();
    write(stack, new_sp.wrapping_add(0x0C), status)?;
    write_long(stack, new_sp.wrapping_add(0x14), fault.address)?;
    write_header(stack, new_sp, sr, pc, format_word(7, vector))?;
    Ok(new_sp)
}

/// Write a frame of six or eight words, formats `$2`, `$3` and `$4`, and return
/// the new SP. `address` is the long after the header and `last` that after it.
fn write_address_frame(
    stack: &mut impl Bus,
    sp: u32,
    trapped: Trapped,
    format: u8,
    address: u32,
    last: Option<u32>,
) -> Result<u32, BusError> {
    let Trapped { sr, pc, vector, .. } = trapped;
    let new_sp = sp.wrapping_sub(if last.is_some() { 16 } else { 12 });
    write_header(stack, new_sp, sr, pc, format_word(format, vector))?;
    write_long(stack, new_sp.wrapping_add(8), address)?;
    if let Some(last) = last {
        write_long(stack, new_sp.wrapping_add(12), last)?;
    }
    Ok(new_sp)
}

/// What the frame of a 68020, 68030 or 68040 is made from.
#[derive(Clone, Copy, Debug)]
pub(super) struct Trapped {
    pub variant: CpuVariant,
    /// Whether there is no FPU.
    pub no_fpu: bool,
    pub exception: Exception,
    pub vector: u8,
    pub sr: u16,
    /// The PC to stack.
    pub pc: u32,
    /// The instruction at fault.
    pub instruction: u32,
    pub fault: FaultInfo,
}

/// Write the frame that a 68020, 68030 or 68040 has for an exception and return
/// the new SP.
pub(super) fn write_frame_32_bit(
    stack: &mut impl Bus,
    sp: u32,
    trapped: Trapped,
) -> Result<u32, BusError> {
    let Trapped {
        sr,
        pc,
        vector,
        instruction,
        fault,
        ..
    } = trapped;
    let is_68040 = matches!(trapped.variant, CpuVariant::Mc68040);
    match trapped.exception {
        Exception::BusError if is_68040 => write_format7_frame(stack, sp, sr, pc, vector, fault),
        // The address is that of the fetch, made even (M68040UM 8.2.2).
        Exception::AddressError if is_68040 => {
            write_format2_frame(stack, sp, sr, pc, vector, fault.address & !1)
        }
        Exception::BusError | Exception::AddressError => {
            write_format_b_frame(stack, sp, sr, pc, vector, fault)
        }
        Exception::Chk
        | Exception::Trapv
        | Exception::Trace
        | Exception::ZeroDivide
        | Exception::MmuConfiguration => {
            write_format2_frame(stack, sp, sr, pc, vector, instruction)
        }
        Exception::UnimplementedLineF { address } if trapped.no_fpu => {
            write_address_frame(stack, sp, trapped, 4, address, Some(instruction))
        }
        Exception::UnimplementedLineF { address } => {
            write_address_frame(stack, sp, trapped, 2, address, None)
        }
        Exception::FpuStoreTrap { address, .. } if is_68040 => {
            write_address_frame(stack, sp, trapped, 3, address, None)
        }
        Exception::FpuStoreTrap { address, .. } => {
            write_format9_frame(stack, sp, sr, pc, vector, instruction, address)
        }
        _ => write_short_frame(stack, sp, sr, pc, vector, false),
    }
}

/// The format/vector word used by 68020 frames: format in bits 15-12 and the
/// vector offset (vector number times four) in bits 9-0.
pub const fn format_word(format: u8, vector: u8) -> u16 {
    (format as u16) << 12 | (vector as u16) << 2
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::{Bus, BusError};
    use crate::test_support::FlatBus;

    fn word_at(bus: &FlatBus, address: u32) -> u16 {
        bus.peek_u16(address)
    }

    #[test]
    fn group0_layout_is_byte_exact() {
        let mut bus = FlatBus::new();
        let fault = FaultInfo::new(
            0x00AB_CDEF,
            0x4E71,
            true,
            true,
            FunctionCode::SUPERVISOR_PROGRAM,
            2,
        );
        let sp = write_group0_frame(&mut bus, 0x0800, 0x2700, 0x1234_5678, fault).unwrap();
        assert_eq!(sp, 0x0800 - 14);
        assert_eq!(word_at(&bus, sp), 0x4E76); // IR upper bits | read | FC 6
        assert_eq!(word_at(&bus, sp + 2), 0x00AB);
        assert_eq!(word_at(&bus, sp + 4), 0xCDEF);
        assert_eq!(word_at(&bus, sp + 6), 0x4E71);
        assert_eq!(word_at(&bus, sp + 8), 0x2700);
        assert_eq!(word_at(&bus, sp + 10), 0x1234);
        assert_eq!(word_at(&bus, sp + 12), 0x5678);
    }

    #[test]
    fn group0_status_word_encodes_write_and_data() {
        let fault = FaultInfo::new(0, 0, false, false, FunctionCode::SUPERVISOR_DATA, 2);
        assert_eq!(fault.status_word(), 0x0005); // write, data, FC 5

        // I/N says whether the processor was processing an instruction, not
        // what the access was for (MC68000UM, section 6.3.9.1).
        let mut fault = fault;
        fault.not_instruction = true;
        assert_eq!(fault.status_word(), 0x000D);
    }

    #[test]
    fn group12_layout_is_byte_exact() {
        let mut bus = FlatBus::new();
        let sp = write_group12_frame(&mut bus, 0x0800, 0x2704, 0x0000_1234).unwrap();
        assert_eq!(sp, 0x07FA);
        assert_eq!(word_at(&bus, sp), 0x2704);
        assert_eq!(word_at(&bus, sp + 2), 0x0000);
        assert_eq!(word_at(&bus, sp + 4), 0x1234);
    }

    #[test]
    fn format0_layout_is_byte_exact() {
        let mut bus = FlatBus::new();
        let sp = write_short_frame(&mut bus, 0x0800, 0x2700, 0x1234_5678, 4, false).unwrap();
        assert_eq!(sp, 0x07F8);
        assert_eq!(word_at(&bus, sp), 0x2700);
        assert_eq!(word_at(&bus, sp + 2), 0x1234);
        assert_eq!(word_at(&bus, sp + 4), 0x5678);
        assert_eq!(word_at(&bus, sp + 6), 0x0010); // format 0, vector 4
    }

    #[test]
    fn format2_layout_is_byte_exact() {
        let mut bus = FlatBus::new();
        let sp =
            write_format2_frame(&mut bus, 0x0800, 0x2700, 0x1234_5678, 3, 0x00AB_CDEE).unwrap();
        assert_eq!(sp, 0x07F4);
        assert_eq!(word_at(&bus, sp), 0x2700);
        assert_eq!(word_at(&bus, sp + 2), 0x1234);
        assert_eq!(word_at(&bus, sp + 4), 0x5678);
        assert_eq!(word_at(&bus, sp + 6), 0x200C); // format 2, vector 3
        assert_eq!(word_at(&bus, sp + 8), 0x00AB);
        assert_eq!(word_at(&bus, sp + 10), 0xCDEE);
    }

    #[test]
    fn vector_numbers() {
        assert_eq!(Exception::BusError.vector(), 2);
        assert_eq!(Exception::AddressError.vector(), 3);
        assert_eq!(Exception::LineF.vector(), 11);
        assert_eq!(Exception::UnimplementedLineF { address: 0 }.vector(), 11);
        assert_eq!(Exception::Interrupt { level: 5 }.vector(), 29);
        assert_eq!(Exception::Trap { number: 15 }.vector(), 47);
    }

    #[test]
    fn a_failing_frame_write_propagates_the_error() {
        // A bus with no memory: the very first stack write fails.
        struct NoBus;
        impl Bus for NoBus {
            fn read_u8(&mut self, a: u32) -> Result<u8, BusError> {
                Err(BusError::bus(a))
            }
            fn read_u16(&mut self, a: u32) -> Result<u16, BusError> {
                Err(BusError::bus(a))
            }
            fn read_u32(&mut self, a: u32) -> Result<u32, BusError> {
                Err(BusError::bus(a))
            }
            fn write_u8(&mut self, a: u32, _: u8) -> Result<(), BusError> {
                Err(BusError::bus(a))
            }
            fn write_u16(&mut self, a: u32, _: u16) -> Result<(), BusError> {
                Err(BusError::bus(a))
            }
            fn write_u32(&mut self, a: u32, _: u32) -> Result<(), BusError> {
                Err(BusError::bus(a))
            }
        }
        let mut bus = NoBus;
        assert!(write_group12_frame(&mut bus, 0x800, 0x2700, 0x100).is_err());
    }
}
