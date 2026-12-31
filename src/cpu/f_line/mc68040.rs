//! The 68040's FPU where it is not a 68881: what it leaves to software, when it
//! reports an exception, and the state that it saves then.
//!
//! Written from section 9 of the M68040 User's Manual (M68040UM), and appendix A
//! for the 68LC040, which has no FPU.

use crate::bus::Bus;
use crate::fpu::arith::Intermediate;

use super::*;

/// Vector of an operand of a type that the FPU does not do: denormalized,
/// unnormalized or packed decimal.
const UNSUPPORTED: u8 = 55;

/// Offsets in a BUSY frame (M68040UM, figure 9-10). The smaller frame of an
/// unimplemented instruction is the end of it.
mod field {
    /// The result before it goes to its register: 12 bytes.
    pub const RESULT: usize = 0x18;
    /// The address of the instruction.
    pub const INSTRUCTION: usize = 0x28;
    /// The command word of an exception that `E3` is for, encoded otherwise.
    pub const RESULT_COMMAND: usize = 0x34;
    /// Which exceptions that cannot be disabled are due. The manual says only
    /// that it is reserved; the name is from Motorola's `fpsp.h`.
    pub const NMCEXC: usize = 0x38;
    /// `STAG`, and the bits of the result beyond its 64.
    pub const SOURCE_TAG: usize = 0x3C;
    /// The command word of an exception that `E1` is for.
    pub const COMMAND: usize = 0x40;
    /// `DTAG`, and bit 15 of the result's exponent.
    pub const DESTINATION_TAG: usize = 0x44;
    /// `E1`, `E3` and `T`.
    pub const FLAGS: usize = 0x48;
    /// `FPTEMP`: the destination operand, 12 bytes.
    pub const DESTINATION: usize = 0x4C;
    /// `ETEMP`: the source operand, 12 bytes.
    pub const SOURCE: usize = 0x58;
}

/// The exception is one of an operand, or of a move, `FABS` or `FNEG`.
const E1: u32 = 1 << 26;
/// It is one of a result.
const E3: u32 = 1 << 25;
/// It is one of a store.
const T: u32 = 1 << 20;
/// `WBTE15`.
const EXPONENT_15: u32 = 1 << 20;
/// `WBTM1`, the first bit below the 64 of a result's mantissa, and `SBIT`.
const GUARD: u32 = 1 << 25;
const STICKY: u32 = 1 << 23;

/// The version byte of every frame but the NULL one.
const VERSION: u32 = 0x41;
/// Bytes after the format word of the frame of an unimplemented instruction,
/// and of a BUSY one.
const UNIMPLEMENTED_SIZE: u32 = 0x30;
const BUSY_SIZE: u32 = 0x60;

/// What `FSAVE` saves after an instruction that had an exception.
#[derive(Clone, Copy, Debug)]
pub(in crate::cpu) struct StateFrame {
    /// Everything after the format word of a BUSY frame.
    words: [u32; BUSY_SIZE as usize / 4],
    size: u32,
}

impl StateFrame {
    const EMPTY: Self = Self {
        words: [0; BUSY_SIZE as usize / 4],
        size: BUSY_SIZE,
    };

    /// The frame for the instruction at `address`.
    fn new(command: u16, address: u32, source: Operand, destination: Option<Extended80>) -> Self {
        let mut frame = Self::EMPTY;
        let command = match command & 0x7F {
            // Inside, FSQRT is $05.
            0x04 => command | 1,
            _ => command,
        };
        *frame.word(field::COMMAND) = u32::from(command) << 16;
        *frame.word(field::INSTRUCTION) = address;
        if let Some(destination) = destination {
            frame.set_value(field::DESTINATION, destination);
            *frame.word(field::DESTINATION_TAG) = Operand::Number(destination).tag();
        }
        if let Operand::Packed([high, middle, low]) = source {
            *frame.word(field::DESTINATION + 8) = high;
            *frame.word(field::SOURCE + 4) = middle;
            *frame.word(field::SOURCE + 8) = low;
        } else {
            frame.set_value(field::SOURCE, source.value());
            *frame.word(field::SOURCE_TAG) = source.tag();
        }
        frame
    }

    fn word(&mut self, offset: usize) -> &mut u32 {
        &mut self.words[offset / 4 - 1]
    }

    fn set_value(&mut self, offset: usize, value: Extended80) {
        let head = value.exponent | u16::from(value.sign) << 15;
        *self.word(offset) = u32::from(head) << 16;
        *self.word(offset + 4) = (value.mantissa >> 32) as u32;
        *self.word(offset + 8) = value.mantissa as u32;
    }

    /// The words that `FSAVE` writes after the format word.
    fn saved(&self) -> &[u32] {
        &self.words[self.words.len() - self.size as usize / 4..]
    }
}

/// A source operand, before anything is done to it.
#[derive(Clone, Copy)]
enum Operand {
    /// A number of any kind in extended precision.
    Number(Extended80),
    /// A denormalized single or double, with its fraction at the top of the
    /// mantissa and an exponent of 0 (M68040UM, figure 9-9).
    Denormal(Extended80),
    Packed([u32; 3]),
}

impl Operand {
    fn value(self) -> Extended80 {
        match self {
            Self::Number(value) | Self::Denormal(value) => value,
            Self::Packed(_) => Extended80::ZERO,
        }
    }

    /// Whether the FPU leaves it to software (M68040UM 9.6.2).
    fn is_unsupported(self) -> bool {
        match self {
            Self::Number(value) => value.is_denormal() || is_unnormalized(value),
            Self::Denormal(_) | Self::Packed(_) => true,
        }
    }

    /// What `STAG` or `DTAG` is for it, in place.
    fn tag(self) -> u32 {
        let tag = match self {
            Self::Denormal(_) => 5,
            Self::Packed(_) => 0,
            Self::Number(value) if self.is_unsupported() && !value.is_zero() => 4,
            Self::Number(value) if value.is_zero() => 1,
            Self::Number(value) if value.is_infinite() => 2,
            Self::Number(value) if value.is_nan() => 3,
            Self::Number(_) => 0,
        };
        tag << 29
    }
}

/// A zero can be written with any exponent, and is a zero all the same.
fn is_unnormalized(value: Extended80) -> bool {
    value.is_unnormalized() && value.mantissa != 0
}

/// Whether a command has two operands.
fn is_dyadic(command: u16) -> bool {
    matches!(command & 0x7F, 0x20..=0x28 | 0x38 | 0x60..=0x6F)
}

/// Whether the exceptions of a command's result are those of the unit that writes
/// it back, which the 68040 says with `E3`: not of a move, `FABS` or `FNEG`.
fn has_result_unit(command: u16) -> bool {
    matches!(command & 0x7F, 0x04 | 0x20..=0x28 | 0x41 | 0x45 | 0x60..=0x6F)
}

/// The encoding of a command word in `CMDREG3B` (M68040UM, figure 9-11).
fn result_command(command: u16) -> u16 {
    command & 0x03C3 | (command & 0x04) << 3 | (command & 0x38) >> 1
}

/// The precision that a command rounds to, unless it is the FPCR's.
fn forced_precision(command: u16) -> Option<Precision> {
    match command & 0x7F {
        code @ 0x40..=0x7F if code & 4 != 0 => Some(Precision::Double),
        0x40..=0x7F => Some(Precision::Single),
        _ => None,
    }
}

impl<M: Model> Cpu<M> {
    /// Whether the FPU is a 68040's.
    pub(super) const fn has_040_fpu(&self) -> bool {
        matches!(self.config.fpu, FpuVariant::Mc68040)
    }

    /// Take the exception of an earlier instruction before another, as all do but
    /// `FSAVE` and `FRESTORE`.
    pub(super) fn begin_040(&mut self) -> Result<(), ExecError> {
        self.take_pending_fpu_trap()?;
        self.state_frame = None;
        Ok(())
    }

    /// Keep what `FSAVE` is to tell the handler of an exception, and take it
    /// before the next instruction.
    fn post_040(&mut self, vector: u8, mut frame: StateFrame) {
        *frame.word(field::NMCEXC) = match vector {
            UNSUPPORTED => 1 << 20,
            54 => 1 << 19,
            52 => 1 << 18,
            53 => 1 << 17,
            51 => 1 << 16,
            _ => 0,
        };
        self.state_frame = Some(frame);
        self.pending_fpu_trap = Some(vector);
    }

    /// The exceptions that a 68040 takes: those that are enabled, and an overflow
    /// or underflow in any case. The same goes for both exceptions of an operand
    /// in a store of an integer (M68040UM 9.7.2 to 9.7.5).
    fn enabled_040(&self, stores_integer: bool) -> u8 {
        let always = exception::OVERFLOW | exception::UNDERFLOW;
        let operand = if stores_integer {
            exception::SNAN | exception::OPERR
        } else {
            0
        };
        self.fpu.exception_enable() | always | operand
    }

    /// The instructions with a command word: moves and arithmetic.
    #[inline(never)]
    pub(super) fn execute_fp_general_040(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        let command = self.fetch_word(bus)?;
        let format = command >> 10 & 7;
        match command >> 13 {
            4 | 5 => {
                self.synchronize();
                return self.execute_fmovem_control(bus, opcode, command);
            }
            class @ (6 | 7) => {
                self.synchronize();
                return self.execute_fmovem_data(bus, opcode, command, class == 6);
            }
            0 | 2 | 3 => {}
            _ => return Err(ExecError::Illegal),
        }
        self.fpu.fpiar = self.instruction_pc;
        self.fpu.fpsr &= 0xFFFF_00FF;
        if command >> 13 == 3 {
            return self.store_040(bus, opcode, command);
        }
        let code = command & 0x7F;
        let is_constant = command >> 10 == 0b010_111;
        let operation = if is_constant || self.fp_command_unimplemented(code) {
            None
        } else {
            Some(self.fp_operation(code).ok_or(ExecError::Illegal)?)
        };
        // The operand is read even for an instruction that the FPU does not do
        // (M68040UM 9.6.1).
        let (source, address) = if is_constant {
            (Operand::Number(Extended80::ZERO), 0)
        } else if command >> 13 == 2 {
            self.read_source_040(bus, opcode, format)?
        } else {
            (Operand::Number(self.fpu.fp[usize::from(format)]), 0)
        };
        let register = usize::from(command >> 7 & 7);
        let destination = is_dyadic(code).then_some(self.fpu.fp[register]);
        let instruction = self.instruction_pc;
        let mut frame = StateFrame::new(command, instruction, source, destination);

        let Some(operation) = operation else {
            if matches!(source, Operand::Packed(_)) {
                *frame.word(field::FLAGS) = E1;
            }
            frame.size = UNIMPLEMENTED_SIZE;
            self.state_frame = Some(frame);
            let exception = Exception::UnimplementedLineF { address };
            return Err(ExecError::Exception(exception));
        };
        let is_unsupported = |value| Operand::Number(value).is_unsupported();
        if source.is_unsupported() || destination.is_some_and(is_unsupported) {
            *frame.word(field::FLAGS) = E1;
            self.post_040(UNSUPPORTED, frame);
            return Ok(());
        }

        self.execute_fp_operation(operation, command, source.value().canonical());
        if let Some(vector) = self.fpu.trap_vector_among(self.enabled_040(false)) {
            *frame.word(field::FLAGS) = E1;
            if matches!(vector, 49 | 51 | 53) {
                let result = self.exceptional_result(vector, forced_precision(command));
                if has_result_unit(command) {
                    *frame.word(field::FLAGS) = E3;
                    let command = result_command((*frame.word(field::COMMAND) >> 16) as u16);
                    *frame.word(field::RESULT_COMMAND) = u32::from(command) << 16;
                    frame.set_value(field::RESULT, extended(result));
                    if result.exponent < 0 {
                        *frame.word(field::DESTINATION_TAG) |= EXPONENT_15;
                    }
                    let below = frame.word(field::SOURCE_TAG);
                    *below |= if result.guard { GUARD } else { 0 };
                    *below |= if result.sticky { STICKY } else { 0 };
                } else {
                    frame.set_value(field::DESTINATION, extended(result));
                }
            }
            self.post_040(vector, frame);
        }
        Ok(())
    }

    /// The last result as it was before it was rounded, or after an overflow with
    /// its mantissa rounded (M68040UM, table 9-16).
    fn exceptional_result(&self, vector: u8, precision: Option<Precision>) -> Intermediate {
        if vector == 53 {
            let precision = precision.unwrap_or(self.fpu.precision());
            self.intermediate
                .with_rounded_mantissa(precision, self.fpu.rounding_mode())
        } else {
            self.intermediate
        }
    }

    /// Read a source operand from memory or a data register, and say where it is.
    fn read_source_040(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
        format: u16,
    ) -> Result<(Operand, u32), ExecError> {
        let ea = Ea::decode((opcode >> 3 & 7) as u8, (opcode & 7) as u8);
        let ea = ea.ok_or(ExecError::Illegal)?;
        let mut words = [0; 3];
        let address = match ea {
            Ea::Dn(_) if matches!(format, 2 | 3 | 5) => return Err(ExecError::Illegal),
            Ea::Dn(register) => {
                words[0] = self.registers.d[usize::from(register)];
                0
            }
            Ea::Imm => {
                for word in &mut words[..operand_bytes(format)?.div_ceil(4) as usize] {
                    *word = match format {
                        4 | 6 => self.fetch_word(bus)?.into(),
                        _ => self.fetch_long(bus)?,
                    };
                }
                0
            }
            _ => {
                let bytes = operand_bytes(format)?;
                let (address, postincrement) = self.operand_ea(bus, ea, bytes)?;
                let fc = self.operand_fc();
                match format {
                    4 => words[0] = self.read16(bus, fc, address)?.into(),
                    6 => words[0] = self.read8(bus, fc, address)?.into(),
                    _ => {
                        for (word, offset) in words.iter_mut().zip((0..bytes).step_by(4)) {
                            *word = self.read32(bus, fc, address.wrapping_add(offset))?;
                        }
                    }
                }
                if let Some(register) = postincrement {
                    let pointer = &mut self.registers.a[usize::from(register)];
                    *pointer = pointer.wrapping_add(pointer_step(register, bytes));
                }
                address
            }
        };
        let [first, second, third] = words;
        let denormal =
            |sign, mantissa| Operand::Denormal(Extended80::from_parts(sign, 0, mantissa));
        let double = u64::from(first) << 32 | u64::from(second);
        let operand = match format {
            0 => Operand::Number(Extended80::from_i32(first as i32)),
            1 if first & 0x7F80_0000 == 0 && first << 1 != 0 => {
                denormal(first >> 31 != 0, u64::from(first & 0x7F_FFFF) << 40)
            }
            1 => Operand::Number(Extended80::from_f32_bits(first)),
            2 => Operand::Number(Extended80::from_parts(
                first >> 31 != 0,
                (first >> 16) as u16 & 0x7FFF,
                u64::from(second) << 32 | u64::from(third),
            )),
            3 => Operand::Packed(words),
            4 => Operand::Number(Extended80::from_i32((first as i16).into())),
            5 if double >> 52 & 0x7FF == 0 && double << 1 != 0 => {
                denormal(double >> 63 != 0, (double & 0xF_FFFF_FFFF_FFFF) << 11)
            }
            5 => Operand::Number(Extended80::from_f64_bits(double)),
            6 => Operand::Number(Extended80::from_i32((first as i8).into())),
            _ => return Err(ExecError::Illegal),
        };
        Ok((operand, address))
    }

    /// `FMOVE` to memory or a data register. Its exceptions are taken at once.
    fn store_040(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
        command: u16,
    ) -> Result<(), ExecError> {
        let format = command >> 10 & 7;
        let register = usize::from(command >> 7 & 7);
        let value = self.fpu.fp[register];
        let source = Operand::Number(value);
        let mut frame = StateFrame::new(command, self.instruction_pc, source, None);
        *frame.word(field::FLAGS) = E1 | T;

        if matches!(format, 3 | 7) || source.is_unsupported() {
            let address = self.destination_040(bus, opcode, format)?;
            return Err(self.store_trap_040(UNSUPPORTED, address, frame));
        }
        let address = self.execute_fmove_to_memory(bus, opcode, format, register, 0)?;
        let stores_integer = matches!(format, 0 | 4 | 6);
        let enabled = self.enabled_040(stores_integer);
        let Some(vector) = self.fpu.trap_vector_among(enabled) else {
            return Ok(());
        };
        if value.is_signaling_nan() {
            let quiet = value.mantissa | 1 << 62;
            let value = Extended80::from_parts(value.sign, value.exponent, quiet);
            frame.set_value(field::SOURCE, value);
        }
        if stores_integer {
            if let Some(integer) = self.integer_040(value) {
                frame.set_value(field::RESULT, integer);
                frame.set_value(field::DESTINATION, integer);
            }
        } else if matches!(vector, 49 | 51 | 53) {
            let precision = match format {
                1 => Precision::Single,
                5 => Precision::Double,
                _ => Precision::Extended,
            };
            let result = self.exceptional_result(vector, Some(precision));
            frame.set_value(field::DESTINATION, extended(result));
        }
        Err(self.store_trap_040(vector, address, frame))
    }

    fn store_trap_040(&mut self, vector: u8, address: u32, frame: StateFrame) -> ExecError {
        self.post_040(vector, frame);
        ExecError::Exception(Exception::FpuStoreTrap { vector, address })
    }

    /// The rounded integer that a handler looks at to see whether the operand
    /// error is one: 64 bits of two's complement, with an exponent of $4000
    /// (M68040UM, table 9-16, and the comments of Motorola's `x_operr.S`).
    fn integer_040(&self, value: Extended80) -> Option<Extended80> {
        let whole = arith::integer(value, Precision::Extended, self.fpu.rounding_mode());
        if whole.exponent >= 16383 + 63 {
            return None;
        }
        let magnitude = whole.to_u64(RoundingMode::Zero);
        let bits = if whole.sign {
            magnitude.wrapping_neg()
        } else {
            magnitude
        };
        Some(Extended80::from_parts(whole.sign, 0x4000, bits))
    }

    /// Work out where a store goes that software has to make, and step the
    /// address register for it. Nothing is written.
    fn destination_040(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
        format: u16,
    ) -> Result<u32, ExecError> {
        let ea = Ea::decode((opcode >> 3 & 7) as u8, (opcode & 7) as u8);
        match ea.ok_or(ExecError::Illegal)? {
            Ea::PcDisp16 | Ea::PcIndex => Err(ExecError::Illegal),
            Ea::Dn(_) if matches!(format, 2 | 3 | 5 | 7) => Err(ExecError::Illegal),
            Ea::Dn(_) => Ok(0),
            ea => {
                let bytes = operand_bytes(format)?;
                let (address, postincrement) = self.operand_ea(bus, ea, bytes)?;
                if let Some(register) = postincrement {
                    let pointer = &mut self.registers.a[usize::from(register)];
                    *pointer = pointer.wrapping_add(pointer_step(register, bytes));
                }
                Ok(address)
            }
        }
    }

    /// `FSAVE` to a place that is allowed, in supervisor mode.
    pub(super) fn save_040(&mut self, bus: &mut impl Bus, ea: Ea) -> Result<(), ExecError> {
        self.synchronize();
        let frame = self.state_frame;
        let size = frame.map_or(0, |frame| frame.size);
        let format = if self.fpu_used {
            VERSION << 24 | size << 16
        } else {
            0
        };
        let (address, _) = self.operand_ea(bus, ea, 4 + size)?;
        let fc = self.data_fc();
        self.write32(bus, fc, address, format)?;
        if let Some(frame) = &frame {
            for (word, offset) in frame.saved().iter().zip((4..).step_by(4)) {
                self.write32(bus, fc, address.wrapping_add(offset), *word)?;
            }
        }
        self.state_frame = None;
        self.pending_fpu_trap = None;
        Ok(())
    }

    /// `FRESTORE` of the frame at `address`, whose size is returned.
    ///
    /// An exception that the frame still has is due again. Motorola's software
    /// package also has the FPU go on with an instruction from a BUSY frame that
    /// it has changed. What that takes is not in the manual (9.6.2 says so), and
    /// is not done here.
    pub(super) fn restore_040(
        &mut self,
        bus: &mut impl Bus,
        address: u32,
    ) -> Result<u32, ExecError> {
        self.synchronize();
        let fc = self.operand_fc();
        let format = self.read32(bus, fc, address)?;
        let size = format >> 16 & 0xFF;
        if format >> 24 == 0 {
            self.reset_fpu();
            return Ok(4);
        }
        if format >> 24 != VERSION || !matches!(size, 0 | UNIMPLEMENTED_SIZE | BUSY_SIZE) {
            return Err(ExecError::Exception(Exception::FormatError));
        }
        let mut frame = StateFrame {
            size,
            ..StateFrame::EMPTY
        };
        let start = frame.words.len() - size as usize / 4;
        for (word, offset) in frame.words[start..].iter_mut().zip((4..).step_by(4)) {
            *word = self.read32(bus, fc, address.wrapping_add(offset))?;
        }
        self.fpu_used = true;
        self.pending_fpu_trap = None;
        self.state_frame = None;
        if *frame.word(field::FLAGS) & (E1 | E3) != 0 {
            self.pending_fpu_trap = match *frame.word(field::NMCEXC) >> 16 & 0x1F {
                0 => self.fpu.trap_vector_among(self.enabled_040(false)),
                due if due & 0x10 != 0 => Some(UNSUPPORTED),
                due if due & 0x08 != 0 => Some(54),
                due if due & 0x04 != 0 => Some(52),
                due if due & 0x02 != 0 => Some(53),
                _ => Some(51),
            };
        }
        if self.pending_fpu_trap.is_some() || size == UNIMPLEMENTED_SIZE {
            self.state_frame = Some(frame);
        }
        Ok(4 + size)
    }

    /// An enabled BSUN is taken before its instruction, and again unless the
    /// handler does an `FSAVE`, whose frame says nothing more (M68040UM 9.7.1.1).
    pub(super) fn post_unordered_040(&mut self) {
        self.state_frame = Some(StateFrame::EMPTY);
        if let Some(frame) = &mut self.state_frame {
            *frame.word(field::FLAGS) = E1;
        }
    }

    /// A floating-point instruction for a 68LC040, which has no FPU but knows
    /// them: it works out the operand's address and where the next instruction is
    /// (M68040UM A.5.1).
    ///
    /// The address register of `(An)+` and `-(An)` is left as it was. The manual
    /// does not say, and a handler has the instruction's own address to decode it
    /// by.
    #[inline(never)]
    pub(super) fn execute_without_fpu(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        let address = match self.missing_fpu_operand(bus, opcode) {
            Err(ExecError::Illegal) => return Err(ExecError::Exception(Exception::LineF)),
            address => address?,
        };
        let exception = Exception::UnimplementedLineF { address };
        Err(ExecError::Exception(exception))
    }

    /// Fetch the rest of a floating-point instruction, and return the address of
    /// its operand or 0.
    fn missing_fpu_operand(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<u32, ExecError> {
        let words = match opcode & 0x01C0 {
            0x0000 => return self.missing_fpu_general(bus, opcode),
            0x0040 => {
                self.fetch_word(bus)?;
                match opcode & 0x3F {
                    // FDBcc and FTRAPcc, and then FScc
                    0x08..=0x0F | 0x3A => 1,
                    0x3B => 2,
                    0x3C => 0,
                    _ => return self.missing_fpu_address(bus, opcode, 1),
                }
            }
            0x0080 => 1,
            0x00C0 => 2,
            0x0100 | 0x0140 => return self.missing_fpu_address(bus, opcode, 4),
            _ => return Err(ExecError::Illegal),
        };
        for _ in 0..words {
            self.fetch_word(bus)?;
        }
        Ok(0)
    }

    fn missing_fpu_general(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<u32, ExecError> {
        let command = self.fetch_word(bus)?;
        let format = command >> 10 & 7;
        let bytes = match command >> 13 {
            0 => return Ok(0),
            2 if format == 7 => return Ok(0),
            2 | 3 => operand_bytes(format)?,
            4 | 5 => 4 * format.count_ones().max(1),
            6 | 7 => {
                let list = if command & 0x0800 != 0 {
                    self.registers.d[usize::from(command >> 4 & 7)] & 0xFF
                } else {
                    u32::from(command & 0xFF)
                };
                12 * list.count_ones()
            }
            _ => return Err(ExecError::Illegal),
        };
        self.missing_fpu_address(bus, opcode, bytes)
    }

    fn missing_fpu_address(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
        bytes: u32,
    ) -> Result<u32, ExecError> {
        let ea = Ea::decode((opcode >> 3 & 7) as u8, (opcode & 7) as u8);
        match ea.ok_or(ExecError::Illegal)? {
            Ea::Dn(_) | Ea::An(_) => Ok(0),
            Ea::Imm => {
                for _ in 0..bytes.div_ceil(2) {
                    self.fetch_word(bus)?;
                }
                Ok(0)
            }
            ea @ (Ea::PostInc(register) | Ea::PreDec(register)) => {
                let before = self.registers.a[usize::from(register)];
                let (address, _) = self.operand_ea(bus, ea, bytes)?;
                self.registers.a[usize::from(register)] = before;
                Ok(address)
            }
            ea => Ok(self.operand_ea(bus, ea, bytes)?.0),
        }
    }
}

/// `result` as a frame has it: its exponent has only 15 bits there.
fn extended(result: Intermediate) -> Extended80 {
    let exponent = (result.exponent & 0x7FFF) as u16;
    Extended80::from_parts(result.sign, exponent, result.mantissa)
}

#[cfg(test)]
mod tests;
