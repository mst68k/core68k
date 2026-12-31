//! F-line coprocessor dispatch.
//!
//! `$F200-$F3FF` is coprocessor ID 1, the MC68881/MC68882. Other coprocessor
//! IDs on the F-line are not present on this core and raise the F-line
//! exception.

mod mc68040;

use crate::bus::Bus;

pub(super) use self::mc68040::StateFrame;

use super::ea::{Ea, EaTarget};
use super::exceptions::Exception;
use super::{Cpu, CpuVariant, ExecError, FpuVariant, Model, Size};
use crate::fpu::arith::{self, Rounded};
use crate::fpu::extended::Extended80;
use crate::fpu::registers::{condition, exception};
use crate::fpu::round::round_mantissa;
use crate::fpu::transcendental::Monadic;
use crate::fpu::{Precision, RoundingMode};

/// One entry of the FPCP constant ROM.
#[derive(Clone, Copy)]
struct RomConstant {
    exponent: u16,
    mantissa: u64,
    /// Adjustment for round-to-zero / round-down.
    down: i8,
    /// Adjustment for round-up.
    up: i8,
    inexact: bool,
}

const fn rom(offset: u8) -> Option<RomConstant> {
    let entry = match offset {
        0x00 => RomConstant {
            exponent: 0x4000,
            mantissa: 0xC90F_DAA2_2168_C235,
            down: -1,
            up: 0,
            inexact: true,
        },
        0x01 => RomConstant {
            exponent: 0x4001,
            mantissa: 0xFE00_0682_0000_0000,
            down: 0,
            up: 0,
            inexact: false,
        },
        0x02 => RomConstant {
            exponent: 0x4001,
            mantissa: 0xFFC0_0503_8000_0000,
            down: 0,
            up: 0,
            inexact: false,
        },
        0x03 => RomConstant {
            exponent: 0x2000,
            mantissa: 0x7FFF_FFFF_0000_0000,
            down: 0,
            up: 0,
            inexact: false,
        },
        0x04 => RomConstant {
            exponent: 0x0000,
            mantissa: 0xFFFF_FFFF_FFFF_FFFF,
            down: 0,
            up: 0,
            inexact: false,
        },
        0x05 => RomConstant {
            exponent: 0x3C00,
            mantissa: 0xFFFF_FFFF_FFFF_F800,
            down: 0,
            up: 0,
            inexact: false,
        },
        0x06 => RomConstant {
            exponent: 0x3F80,
            mantissa: 0xFFFF_FF00_0000_0000,
            down: 0,
            up: 0,
            inexact: false,
        },
        0x07 => RomConstant {
            exponent: 0x0001,
            mantissa: 0xF65D_8D9C_0000_0000,
            down: 0,
            up: 0,
            inexact: false,
        },
        0x08 => RomConstant {
            exponent: 0x7FFF,
            mantissa: 0x401E_0000_0000_0000,
            down: 0,
            up: 0,
            inexact: false,
        },
        0x09 => RomConstant {
            exponent: 0x43F3,
            mantissa: 0xE000_0000_0000_0000,
            down: 0,
            up: 0,
            inexact: false,
        },
        0x0A => RomConstant {
            exponent: 0x4072,
            mantissa: 0xC000_0000_0000_0000,
            down: 0,
            up: 0,
            inexact: false,
        },
        0x0B => RomConstant {
            exponent: 0x3FFD,
            mantissa: 0x9A20_9A84_FBCF_F798,
            down: 0,
            up: 1,
            inexact: true,
        },
        0x0C => RomConstant {
            exponent: 0x4000,
            mantissa: 0xADF8_5458_A2BB_4A9A,
            down: 0,
            up: 1,
            inexact: true,
        },
        0x0D => RomConstant {
            exponent: 0x3FFF,
            mantissa: 0xB8AA_3B29_5C17_F0BC,
            down: -1,
            up: 0,
            inexact: true,
        },
        0x0E => RomConstant {
            exponent: 0x3FFD,
            mantissa: 0xDE5B_D8A9_3728_7195,
            down: 0,
            up: 0,
            inexact: false,
        },
        0x0F => RomConstant {
            exponent: 0,
            mantissa: 0,
            down: 0,
            up: 0,
            inexact: false,
        },
        0x30 => RomConstant {
            exponent: 0x3FFE,
            mantissa: 0xB172_17F7_D1CF_79AC,
            down: -1,
            up: 0,
            inexact: true,
        },
        0x31 => RomConstant {
            exponent: 0x4000,
            mantissa: 0x935D_8DDD_AAA8_AC17,
            down: -1,
            up: 0,
            inexact: true,
        },
        0x32 => RomConstant {
            exponent: 0x3FFF,
            mantissa: 0x8000_0000_0000_0000,
            down: 0,
            up: 0,
            inexact: false,
        },
        0x33 => RomConstant {
            exponent: 0x4002,
            mantissa: 0xA000_0000_0000_0000,
            down: 0,
            up: 0,
            inexact: false,
        },
        0x34 => RomConstant {
            exponent: 0x4005,
            mantissa: 0xC800_0000_0000_0000,
            down: 0,
            up: 0,
            inexact: false,
        },
        0x35 => RomConstant {
            exponent: 0x400C,
            mantissa: 0x9C40_0000_0000_0000,
            down: 0,
            up: 0,
            inexact: false,
        },
        0x36 => RomConstant {
            exponent: 0x4019,
            mantissa: 0xBEBC_2000_0000_0000,
            down: 0,
            up: 0,
            inexact: false,
        },
        0x37 => RomConstant {
            exponent: 0x4034,
            mantissa: 0x8E1B_C9BF_0400_0000,
            down: 0,
            up: 0,
            inexact: false,
        },
        0x38 => RomConstant {
            exponent: 0x4069,
            mantissa: 0x9DC5_ADA8_2B70_B59E,
            down: -1,
            up: 0,
            inexact: true,
        },
        0x39 => RomConstant {
            exponent: 0x40D3,
            mantissa: 0xC278_1F49_FFCF_A6D5,
            down: 0,
            up: 1,
            inexact: true,
        },
        0x3A => RomConstant {
            exponent: 0x41A8,
            mantissa: 0x93BA_47C9_80E9_8CE0,
            down: -1,
            up: 0,
            inexact: true,
        },
        0x3B => RomConstant {
            exponent: 0x4351,
            mantissa: 0xAA7E_EBFB_9DF9_DE8E,
            down: -1,
            up: 0,
            inexact: true,
        },
        0x3C => RomConstant {
            exponent: 0x46A3,
            mantissa: 0xE319_A0AE_A60E_91C7,
            down: -1,
            up: 0,
            inexact: true,
        },
        0x3D => RomConstant {
            exponent: 0x4D48,
            mantissa: 0xC976_7586_8175_0C17,
            down: 0,
            up: 1,
            inexact: true,
        },
        0x3E => RomConstant {
            exponent: 0x5A92,
            mantissa: 0x9E8B_3B5D_C53D_5DE5,
            down: -1,
            up: 0,
            inexact: true,
        },
        0x3F => RomConstant {
            exponent: 0x7525,
            mantissa: 0xC460_5202_8A20_979B,
            down: -1,
            up: 0,
            inexact: true,
        },
        _ => return None,
    };
    Some(entry)
}

/// Coprocessor ID of the floating-point unit.
const FPU_COPROCESSOR_ID: u16 = 1;

/// The flag (bit 27) that is clear while an exception is pending. Handlers set
/// it before FRESTORE so as not to take the same trap again (Apple technical
/// note HW 22).
const NO_PENDING_EXCEPTION: u32 = 1 << 27;

/// The other flags of an IDLE frame when no transfer is due (MC68881/MC68882
/// User's Manual, figure 6-6 and table 6-4). The low word is undefined and
/// written as ones.
const IDLE_FLAGS: u32 = 0x7400_FFFF;

/// What an arithmetic command word asks for. A precision of `None` is the one
/// in FPCR.
#[derive(Clone, Copy)]
enum FpOperation {
    Move(Option<Precision>),
    Integer(RoundingMode),
    Unary(
        Option<Precision>,
        fn(Extended80, Precision, RoundingMode) -> Rounded,
    ),
    Function(Monadic),
    Binary(
        Option<Precision>,
        fn(Extended80, Extended80, Precision, RoundingMode) -> Rounded,
    ),
    SingleMultiply,
    /// FREM if `nearest`, or FMOD.
    Remainder {
        nearest: bool,
    },
    SineCosine,
    Compare,
    Test,
}

impl<M: Model> Cpu<M> {
    /// Execute an `$F`-line instruction.
    #[inline(never)]
    pub(super) fn execute_f_line(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        match self.variant() {
            CpuVariant::Mc68030 if opcode & 0x0E00 == 0 => {
                return self.execute_mmu_030(bus, opcode);
            }
            CpuVariant::Mc68040 | CpuVariant::Mc68EC040 if matches!(opcode, 0xF400..=0xF6FF) => {
                return self.execute_supervisor_040(bus, opcode);
            }
            _ => {}
        }
        if (opcode >> 9) & 7 != FPU_COPROCESSOR_ID {
            return Err(ExecError::Exception(Exception::LineF));
        }
        if matches!(self.config.fpu, FpuVariant::None) {
            if self.is_68040() {
                return self.execute_without_fpu(bus, opcode);
            }
            return Err(ExecError::Exception(Exception::LineF));
        }

        // A conditional instruction takes a pending exception first. So does one
        // with a command word, once that shows what it is. FSAVE saves the
        // exception instead, and FRESTORE replaces it.
        let is_conditional = matches!(opcode & 0xFFC0, 0xF240 | 0xF280 | 0xF2C0);
        if self.has_040_fpu() {
            if opcode & 0xFF80 != 0xF300 {
                self.begin_040()?;
            }
        } else if is_conditional {
            self.take_pending_fpu_trap()?;
        }

        let result = match opcode & 0xFFC0 {
            0xF200 if self.has_040_fpu() => self.execute_fp_general_040(bus, opcode),
            0xF200 => self.execute_fp_general(bus, opcode),
            0xF240 => match opcode {
                0xF248..=0xF24F => self.execute_fdbcc(bus, opcode),
                // The other mode 7 words are FScc to an absolute address.
                0xF27A..=0xF27C => self.execute_ftrapcc(bus, opcode),
                _ => self.execute_fscc(bus, opcode),
            },
            0xF280 => self.execute_fbcc(bus, opcode, false),
            0xF2C0 if self.is_32_bit() => self.execute_fbcc(bus, opcode, true),
            0xF300 => self.execute_fsave(bus, opcode),
            0xF340 => self.execute_frestore(bus, opcode),
            _ => Err(ExecError::Illegal),
        };
        match result {
            // An operation word or an addressing mode the coprocessor interface
            // refuses is an F-line exception (MC68881 User's Manual, 6.2.2).
            Err(ExecError::Illegal) => Err(ExecError::Exception(Exception::LineF)),
            result => {
                // A conditional instruction does not count as use of a 68040's
                // FPU (M68040UM 9.8).
                if opcode & 0xFF80 != 0xF300 && !(is_conditional && self.has_040_fpu()) {
                    self.fpu_used = true;
                }
                result
            }
        }
    }

    /// The instructions with a command word: moves and arithmetic.
    #[inline(never)]
    fn execute_fp_general(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<(), ExecError> {
        let specification = self.fetch_word(bus)?;
        let cod = (specification >> 13) & 7;
        let format = (specification >> 10) & 7;
        let register = ((specification >> 7) & 7) as usize;
        if cod < 4 {
            self.take_pending_fpu_trap()?;
        }
        match cod {
            4 | 5 => return self.execute_fmovem_control(bus, opcode, specification),
            6 | 7 => return self.execute_fmovem_data(bus, opcode, specification, cod == 6),
            // With no operand outside the FPU, the address field is not looked at:
            // the processor passes on the command word only.
            0 | 2 | 3 => {}
            _ => return Err(ExecError::Illegal),
        }
        self.record_fp_instruction();
        // The exception-status byte is cleared at the start of arithmetic and
        // format operations; the accrued byte is sticky.
        self.fpu.fpsr &= 0xFFFF_00FF;
        if cod == 3 {
            let k = self.k_factor(specification, format);
            let address = self.execute_fmove_to_memory(bus, opcode, format, register, k)?;
            if let Some(vector) = self.fpu.trap_vector() {
                self.acknowledge_fpu_trap(vector);
                let trap = Exception::FpuStoreTrap { vector, address };
                return Err(ExecError::Exception(trap));
            }
        } else if cod == 2 && format == 7 {
            self.execute_fmovecr(specification)?;
        } else {
            let command = specification & 0x7F;
            let operation = self.fp_operation(command).ok_or(ExecError::Illegal)?;
            let source = if cod == 2 {
                let ea = Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8)
                    .ok_or(ExecError::Illegal)?;
                self.read_source(bus, ea, format)?.canonical()
            } else {
                self.fpu.fp[format as usize]
            };
            self.execute_fp_operation(operation, specification, source);
        }
        // An exception this arithmetic instruction set, and which is enabled, is
        // for the next one to take.
        self.pending_fpu_trap = self.fpu.trap_vector();
        Ok(())
    }

    /// The operation a command word's low seven bits select.
    ///
    /// The 68881 and 68882 have nothing at `$40` and up, which the 68040 uses
    /// for operations with a precision of their own. A few of the codes below
    /// that repeat their neighbours on the 68881 (User's Manual, table 4-13,
    /// note 3). The manual does not say which, and reserves them, so they are
    /// F-line exceptions here.
    fn fp_operation(&self, command: u16) -> Option<FpOperation> {
        use FpOperation::{Binary, Compare, Function, Integer, Move, Remainder, SineCosine};
        use FpOperation::{SingleMultiply, Test, Unary};
        const SINGLE: Option<Precision> = Some(Precision::Single);
        const DOUBLE: Option<Precision> = Some(Precision::Double);
        if command >= 0x40 && !matches!(self.config.fpu, FpuVariant::Mc68040) {
            return None;
        }
        Some(match command {
            0x00 => Move(None),
            0x01 => Integer(self.fpu.rounding_mode()),
            0x03 => Integer(RoundingMode::Zero),
            0x04 => Unary(None, arith::sqrt_rounded),
            0x18 => Unary(None, arith::abs_rounded),
            0x1A => Unary(None, arith::neg_rounded),
            0x02 | 0x06..=0x1F => Function(Monadic::of_command(command)?),
            0x20 => Binary(None, arith::div_rounded),
            0x21 => Remainder { nearest: false },
            0x22 => Binary(None, arith::add_rounded),
            0x23 => Binary(None, arith::mul_rounded),
            0x24 => Binary(Some(Precision::SingleMantissa), arith::div_rounded),
            0x25 => Remainder { nearest: true },
            0x26 => Binary(None, arith::scal_rounded),
            0x27 => SingleMultiply,
            0x28 => Binary(None, arith::sub_rounded),
            0x30..=0x37 => SineCosine,
            0x38 => Compare,
            0x3A => Test,
            0x40 => Move(SINGLE),
            0x41 => Unary(SINGLE, arith::sqrt_rounded),
            0x44 => Move(DOUBLE),
            0x45 => Unary(DOUBLE, arith::sqrt_rounded),
            0x58 => Unary(SINGLE, arith::abs_rounded),
            0x5A => Unary(SINGLE, arith::neg_rounded),
            0x5C => Unary(DOUBLE, arith::abs_rounded),
            0x5E => Unary(DOUBLE, arith::neg_rounded),
            0x60 => Binary(SINGLE, arith::div_rounded),
            0x62 => Binary(SINGLE, arith::add_rounded),
            0x63 => Binary(SINGLE, arith::mul_rounded),
            0x64 => Binary(DOUBLE, arith::div_rounded),
            0x66 => Binary(DOUBLE, arith::add_rounded),
            0x67 => Binary(DOUBLE, arith::mul_rounded),
            0x68 => Binary(SINGLE, arith::sub_rounded),
            0x6C => Binary(DOUBLE, arith::sub_rounded),
            _ => return None,
        })
    }

    /// Run `operation` on `source` and the register the command word names.
    #[inline(never)]
    fn execute_fp_operation(
        &mut self,
        operation: FpOperation,
        specification: u16,
        source: Extended80,
    ) {
        let register = ((specification >> 7) & 7) as usize;
        match operation {
            FpOperation::Move(precision) => self.move_to_fp_register(register, source, precision),
            FpOperation::Integer(mode) => self.execute_fint(register, source, mode),
            FpOperation::Unary(precision, function) => {
                let precision = precision.unwrap_or(self.fpu.precision());
                let result = function(source, precision, self.fpu.rounding_mode());
                self.record_fp_exception(result, &[source]);
                self.store_fp_result(register, result.value);
            }
            FpOperation::Function(function) => {
                let (precision, mode) = (self.fpu.precision(), self.fpu.rounding_mode());
                let result = function.apply(source, precision, mode);
                self.record_fp_exception(result, &[source]);
                self.store_fp_result(register, result.value);
            }
            FpOperation::Binary(precision, function) => {
                self.execute_binary(register, source, precision, function);
            }
            FpOperation::SingleMultiply => self.execute_fsglmul(register, source),
            FpOperation::Remainder { nearest } => {
                self.execute_remainder(register, source, nearest);
            }
            FpOperation::SineCosine => {
                self.execute_fsincos(register, (specification & 7) as usize, source);
            }
            FpOperation::Compare => self.execute_fcmp(register, source),
            FpOperation::Test => {
                self.record_operand_exceptions(&[source]);
                self.update_fp_condition_codes(source);
            }
        }
    }

    /// Note this instruction, one that can raise an arithmetic exception, in
    /// FPIAR. The 68881 does so only when one is enabled (MC68881/MC68882
    /// User's Manual, 2.4).
    fn record_fp_instruction(&mut self) {
        if self.fpu.exception_enable() & !exception::BSUN != 0 {
            self.fpu.fpiar = self.instruction_pc;
        }
    }

    /// Whether a 68040 leaves the command to the F-line handler (M68040UM, table
    /// 9-10).
    fn fp_command_unimplemented(&self, command: u16) -> bool {
        matches!(
            command,
            0x01 | 0x02
                | 0x03
                | 0x06
                | 0x08
                | 0x09
                | 0x0A
                | 0x0C
                | 0x0D
                | 0x0E
                | 0x0F
                | 0x10
                | 0x11
                | 0x12
                | 0x14
                | 0x15
                | 0x16
                | 0x19
                | 0x1C
                | 0x1D
                | 0x1E
                | 0x1F
                | 0x21
                | 0x25
                | 0x26
                | 0x30..=0x37
        )
    }

    /// Take an exception that an earlier instruction left pending. The moves of
    /// control registers and of several registers do not, so that a handler can
    /// use them (MC68881/MC68882 User's Manual, 6.4.2.2).
    fn take_pending_fpu_trap(&mut self) -> Result<(), ExecError> {
        match self.pending_fpu_trap {
            Some(vector) => {
                self.acknowledge_fpu_trap(vector);
                Err(ExecError::Exception(Exception::FpuTrap { vector }))
            }
            None => Ok(()),
        }
    }

    /// The processor takes an exception. That clears it in the 68881, but the
    /// 68882 leaves it to the handler, which has to FSAVE, set the flag in the
    /// frame and FRESTORE (User's Manual, 5.2.2 and 6.4.2.2). An FSAVE is enough
    /// for the 68040.
    fn acknowledge_fpu_trap(&mut self, vector: u8) {
        self.pending_fpu_trap = match self.config.fpu {
            FpuVariant::Mc68882 | FpuVariant::Mc68040 => Some(vector),
            _ => None,
        };
    }

    /// FMOVEM between memory and a list of FP data registers.
    #[inline(never)]
    fn execute_fmovem_data(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
        specification: u16,
        load: bool,
    ) -> Result<(), ExecError> {
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        // Memory to registers takes (An)+, registers to memory -(An).
        let wrong_way = if load {
            matches!(ea, Ea::PreDec(_))
        } else {
            matches!(ea, Ea::PostInc(_) | Ea::PcDisp16 | Ea::PcIndex)
        };
        if wrong_way || matches!(ea, Ea::Dn(_) | Ea::An(_) | Ea::Imm) {
            return Err(ExecError::Illegal);
        }
        let mode = (specification >> 11) & 3;
        let dynamic = mode & 1 != 0;
        let list = if dynamic {
            self.registers.d[((specification >> 4) & 7) as usize] & 0xFF
        } else {
            u32::from(specification & 0xFF)
        };

        if let Ea::PreDec(register) = ea {
            for index in (0..8).rev() {
                if list & (1 << index) == 0 {
                    continue;
                }
                let address = self.registers.a[register as usize].wrapping_sub(12);
                self.registers.a[register as usize] = address;
                self.write_extended(bus, address, self.fpu.fp[index])?;
            }
            return Ok(());
        }

        let (mut address, postincrement) = self.operand_ea(bus, ea, 12)?;
        for index in 0..8 {
            if list & (0x80 >> index) == 0 {
                continue;
            }
            if load {
                self.fpu.fp[index] = self.read_extended(bus, address)?;
            } else {
                self.write_extended(bus, address, self.fpu.fp[index])?;
            }
            address = address.wrapping_add(12);
            if let Some(register) = postincrement {
                let pointer = &mut self.registers.a[register as usize];
                *pointer = pointer.wrapping_add(12);
            }
        }
        Ok(())
    }

    /// FMOVE from an FP register to memory or a data register, in any format.
    /// Returns the address of the operand, or 0 for a data register.
    #[inline(never)]
    fn execute_fmove_to_memory(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
        format: u16,
        register: usize,
        k: i32,
    ) -> Result<u32, ExecError> {
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        if matches!(ea, Ea::PcDisp16 | Ea::PcIndex) {
            // The destination must be alterable.
            return Err(ExecError::Illegal);
        }
        if let Ea::Dn(base) = ea {
            self.fmove_to_data_register(base as usize, format, register)?;
            return Ok(0);
        }
        let bytes = operand_bytes(format)?;
        let (address, postincrement) = self.operand_ea(bus, ea, bytes)?;
        let value = self.fpu.fp[register];
        if format == 3 || format == 7 {
            let mode = self.fpu.rounding_mode();
            let (words, exceptions) = crate::fpu::packed::to_packed(value, k, mode);
            if value.is_nan() {
                self.record_operand_exceptions(&[value]);
            }
            self.raise_operand_exception(exceptions, value);
            for (word, offset) in words.into_iter().zip([0, 4, 8]) {
                self.write32(bus, self.data_fc(), address.wrapping_add(offset), word)?;
            }
        } else {
            self.write_format(bus, address, format, value)?;
        }
        if let Some(register) = postincrement {
            let pointer = &mut self.registers.a[register as usize];
            *pointer = pointer.wrapping_add(pointer_step(register, bytes));
        }
        Ok(address)
    }

    /// Read a source operand in `format` from any data addressing mode.
    ///
    /// A data register holds only the byte, word, long and single formats
    /// (M68000PRM, the `<ea>` table of every floating-point instruction).
    fn read_source(
        &mut self,
        bus: &mut impl Bus,
        ea: Ea,
        format: u16,
    ) -> Result<Extended80, ExecError> {
        match ea {
            Ea::Dn(register) => {
                let raw = self.registers.d[register as usize];
                match format {
                    0 => Ok(Extended80::from_i32(raw as i32)),
                    1 => Ok(Extended80::from_f32_bits(raw)),
                    4 => Ok(Extended80::from_i32(raw as u16 as i16 as i32)),
                    6 => Ok(Extended80::from_i32(raw as u8 as i8 as i32)),
                    _ => Err(ExecError::Exception(Exception::LineF)),
                }
            }
            Ea::Imm => self.read_immediate(bus, format),
            _ => {
                let bytes = operand_bytes(format)?;
                let (address, postincrement) = self.operand_ea(bus, ea, bytes)?;
                let value = self.read_format(bus, address, format)?;
                if let Some(register) = postincrement {
                    let pointer = &mut self.registers.a[register as usize];
                    *pointer = pointer.wrapping_add(pointer_step(register, bytes));
                }
                Ok(value)
            }
        }
    }

    /// Read an immediate operand from the extension words (M68000PRM table
    /// 2-3). A byte takes a whole word and is its low half.
    fn read_immediate(&mut self, bus: &mut impl Bus, format: u16) -> Result<Extended80, ExecError> {
        match format {
            0 => Ok(Extended80::from_i32(self.fetch_long(bus)? as i32)),
            1 => Ok(Extended80::from_f32_bits(self.fetch_long(bus)?)),
            4 => Ok(Extended80::from_i32(self.fetch_word(bus)? as i16 as i32)),
            5 => {
                let high = self.fetch_long(bus)?;
                let low = self.fetch_long(bus)?;
                Ok(Extended80::from_f64_bits(
                    u64::from(high) << 32 | u64::from(low),
                ))
            }
            6 => Ok(Extended80::from_i32(
                self.fetch_word(bus)? as u8 as i8 as i32
            )),
            _ => {
                let mut words = [0u32; 3];
                for word in &mut words {
                    *word = self.fetch_long(bus)?;
                }
                if format == 2 {
                    let mut bytes = [0u8; 12];
                    for (chunk, word) in bytes.chunks_exact_mut(4).zip(words) {
                        chunk.copy_from_slice(&word.to_be_bytes());
                    }
                    Ok(Extended80::from_memory(bytes))
                } else {
                    Ok(self.packed_value(words))
                }
            }
        }
    }

    /// Convert a packed-decimal operand, noting an inexact conversion.
    fn packed_value(&mut self, words: [u32; 3]) -> Extended80 {
        // The instruction rounds the operand, or its result, to the FPCR's
        // precision.
        let (value, inexact) = crate::fpu::packed::from_packed_with_flags(
            words,
            Precision::Extended,
            self.fpu.rounding_mode(),
        );
        if inexact {
            self.fpu.raise_exception(exception::INEXACT_DECIMAL);
        }
        value
    }

    fn k_factor(&self, specification: u16, format: u16) -> i32 {
        let command = i32::from(specification & 0x7F);
        let raw = match format {
            3 => command,
            7 => i32::from((self.registers.d[((command as u16 >> 4) & 7) as usize] & 0x7F) as u8),
            _ => return 0,
        };
        ((raw & 0x7F) ^ 0x40) - 0x40
    }

    /// FMOVE to a data register, which takes the same formats as a source.
    fn fmove_to_data_register(
        &mut self,
        base: usize,
        format: u16,
        register: usize,
    ) -> Result<(), ExecError> {
        let value = self.fpu.fp[register];
        let old = self.registers.d[base];
        self.registers.d[base] = match format {
            0 => self.integer_to_store(value, 32),
            1 => self.single_to_store(value),
            4 => (old & 0xFFFF_0000) | (self.integer_to_store(value, 16) & 0xFFFF),
            6 => (old & 0xFFFF_FF00) | (self.integer_to_store(value, 8) & 0xFF),
            _ => return Err(ExecError::Exception(Exception::LineF)),
        };
        Ok(())
    }

    /// Convert to a signed integer of `bits` bits for a store.
    ///
    /// A value that does not fit is an operand error and stores the nearest
    /// one that does; a NaN stores the top of its mantissa.
    fn integer_to_store(&mut self, value: Extended80, bits: u32) -> u32 {
        if value.is_nan() {
            // Two exceptions that do not go together (MC68881 User's Manual, 2.2.1)
            let exception = if value.is_signaling_nan() {
                exception::SNAN
            } else {
                exception::OPERR
            };
            self.raise_operand_exception(exception, value);
            return ((value.mantissa | 0x4000_0000_0000_0000) >> (64 - bits)) as u32;
        }
        let mode = self.fpu.rounding_mode();
        let whole = arith::integer(value, Precision::Extended, mode);
        let (low, high) = (i32::MIN >> (32 - bits), i32::MAX >> (32 - bits));
        let converted = whole.to_i32(RoundingMode::Zero).clamp(low, high);
        // The 68040 takes the lowest integer for one that does not fit (M68040UM
        // 9.7.3.2).
        if compare_extended(Extended80::from_i32(converted), whole).is_ne()
            || converted == low && self.has_040_fpu()
        {
            self.raise_operand_exception(exception::OPERR, value);
        } else if compare_extended(whole, value).is_ne() {
            self.fpu.raise_exception(exception::INEXACT);
        }
        converted as u32
    }

    fn single_to_store(&mut self, value: Extended80) -> u32 {
        let (bits, stored) = value.to_f32_rounded(self.fpu.rounding_mode());
        self.record_real_store(value, stored, Precision::Single);
        bits
    }

    /// Note what storing `value` as `stored` did to it.
    ///
    /// After an overflow or an underflow the handler is given the value with
    /// the destination's mantissa and its own exponent (MC68881/MC68882 User's
    /// Manual, 6.1.4 and 6.1.5).
    fn record_real_store(&mut self, value: Extended80, stored: Rounded, precision: Precision) {
        if value.is_nan() {
            self.record_operand_exceptions(&[value]);
            return;
        }
        self.fpu.raise_exception(stored.exceptions());
        self.intermediate = stored.intermediate;
        if stored.overflow || stored.underflow {
            let mode = self.fpu.rounding_mode();
            self.exceptional_operand = arith::round_mantissa_only(value, precision, mode);
        }
    }

    fn operand_ea(
        &mut self,
        bus: &mut impl Bus,
        ea: Ea,
        bytes: u32,
    ) -> Result<(u32, Option<u8>), ExecError> {
        match ea {
            Ea::PostInc(register) => Ok((self.registers.a[register as usize], Some(register))),
            Ea::PreDec(register) => {
                let address =
                    self.registers.a[register as usize].wrapping_sub(pointer_step(register, bytes));
                self.registers.a[register as usize] = address;
                Ok((address, None))
            }
            Ea::An(_) | Ea::Imm => Err(ExecError::Illegal),
            _ => match self.ea_begin(bus, ea, Size::Long)? {
                EaTarget::Memory { address, .. } => Ok((address, None)),
                _ => Err(ExecError::Illegal),
            },
        }
    }

    fn read_format(
        &mut self,
        bus: &mut impl Bus,
        address: u32,
        format: u16,
    ) -> Result<Extended80, ExecError> {
        let fc = self.operand_fc();
        match format {
            0 => Ok(Extended80::from_i32(self.read32(bus, fc, address)? as i32)),
            1 => Ok(Extended80::from_f32_bits(self.read32(bus, fc, address)?)),
            2 => self.read_extended(bus, address),
            3 | 7 => {
                let mut words = [0u32; 3];
                for (word, offset) in words.iter_mut().zip([0, 4, 8]) {
                    *word = self.read32(bus, fc, address.wrapping_add(offset))?;
                }
                Ok(self.packed_value(words))
            }
            4 => Ok(Extended80::from_i32(
                self.read16(bus, fc, address)? as i16 as i32
            )),
            5 => {
                let high = self.read32(bus, fc, address)?;
                let low = self.read32(bus, fc, address.wrapping_add(4))?;
                Ok(Extended80::from_f64_bits(
                    u64::from(high) << 32 | u64::from(low),
                ))
            }
            6 => Ok(Extended80::from_i32(
                self.read8(bus, fc, address)? as i8 as i32
            )),
            _ => Err(ExecError::Exception(Exception::LineF)),
        }
    }

    fn write_format(
        &mut self,
        bus: &mut impl Bus,
        address: u32,
        format: u16,
        value: Extended80,
    ) -> Result<(), ExecError> {
        let fc = self.operand_fc();
        match format {
            0 => {
                let word = self.integer_to_store(value, 32);
                self.write32(bus, fc, address, word)?;
            }
            1 => {
                let word = self.single_to_store(value);
                self.write32(bus, fc, address, word)?;
            }
            2 => {
                let mode = self.fpu.rounding_mode();
                let stored = arith::round_rounded(value, Precision::Extended, mode);
                self.record_real_store(value, stored, Precision::Extended);
                self.write_extended(bus, address, stored.value)?;
            }
            4 => {
                let word = self.integer_to_store(value, 16) as u16;
                self.write16(bus, fc, address, word)?;
            }
            5 => {
                let (bits, stored) = value.to_f64_rounded(self.fpu.rounding_mode());
                self.record_real_store(value, stored, Precision::Double);
                self.write32(bus, fc, address, (bits >> 32) as u32)?;
                self.write32(bus, fc, address.wrapping_add(4), bits as u32)?;
            }
            6 => {
                let byte = self.integer_to_store(value, 8) as u8;
                self.write8(bus, fc, address, byte)?;
            }
            _ => return Err(ExecError::Exception(Exception::LineF)),
        }
        Ok(())
    }

    fn read_extended(&mut self, bus: &mut impl Bus, address: u32) -> Result<Extended80, ExecError> {
        let fc = self.operand_fc();
        let mut bytes = [0u8; 12];
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte = self.read8(bus, fc, address.wrapping_add(index as u32))?;
        }
        Ok(Extended80::from_memory(bytes))
    }

    fn write_extended(
        &mut self,
        bus: &mut impl Bus,
        address: u32,
        value: Extended80,
    ) -> Result<(), ExecError> {
        let fc = self.data_fc();
        for (index, byte) in value.to_memory().into_iter().enumerate() {
            self.write8(bus, fc, address.wrapping_add(index as u32), byte)?;
        }
        Ok(())
    }

    #[inline(never)]
    fn execute_fmovecr(&mut self, specification: u16) -> Result<(), ExecError> {
        let destination = ((specification >> 7) & 7) as usize;
        let offset = (specification & 0x7F) as u8;
        let entry = match rom(offset) {
            Some(entry) => entry,
            None => return Err(ExecError::Exception(Exception::LineF)),
        };
        let mut mantissa = entry.mantissa;
        match self.fpu.rounding_mode() {
            RoundingMode::Zero | RoundingMode::MinusInfinity => {
                mantissa = mantissa.wrapping_add(entry.down as u64)
            }
            RoundingMode::PlusInfinity => mantissa = mantissa.wrapping_add(entry.up as u64),
            RoundingMode::Nearest => {}
        }
        if entry.inexact {
            self.fpu.raise_exception(exception::INEXACT);
        }
        // Only the mantissa is rounded: no constant overflows, whatever the
        // precision (M68000PRM, the FMOVECR exception byte).
        let (precision, mode) = (self.fpu.precision(), self.fpu.rounding_mode());
        let (mantissa, carry, inexact) = round_mantissa(mantissa, false, precision, mode);
        if inexact {
            self.fpu.raise_exception(exception::INEXACT);
        }
        let exponent = entry.exponent + carry as u16;
        let mantissa = mantissa << (64 - precision.bits());
        let value = Extended80::from_parts(false, exponent, mantissa);
        self.store_fp_result(destination, value);
        Ok(())
    }

    /// FMOVE and FMOVEM of the control registers that bits 12-10 select: FPCR,
    /// FPSR and FPIAR.
    #[inline(never)]
    fn execute_fmovem_control(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
        specification: u16,
    ) -> Result<(), ExecError> {
        // No register selected means FPIAR (User's Manual, table 4-17).
        let selection = match (specification >> 10) & 7 {
            0 => 1,
            selection => selection,
        };
        let load = (specification >> 13) & 7 == 4;
        let selected = [selection & 4 != 0, selection & 2 != 0, selection & 1 != 0];
        let count = selected.iter().filter(|selected| **selected).count() as u32;
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;

        match ea {
            // One register at a time, and only FPIAR goes with An.
            Ea::Dn(_) if count > 1 => Err(ExecError::Illegal),
            Ea::An(_) if selection != 1 => Err(ExecError::Illegal),
            Ea::PcDisp16 | Ea::PcIndex if !load => Err(ExecError::Illegal),
            Ea::Dn(register) | Ea::An(register) => {
                let index = selected.iter().position(|selected| *selected).unwrap_or(2);
                let general = match ea {
                    Ea::Dn(_) => &mut self.registers.d[register as usize],
                    _ => &mut self.registers.a[register as usize],
                };
                if load {
                    let value = *general;
                    self.set_fp_control(index, value);
                } else {
                    *general = match index {
                        0 => self.fpu.fpcr,
                        1 => self.fpu.fpsr,
                        _ => self.fpu.fpiar,
                    };
                }
                Ok(())
            }
            Ea::Imm if load => {
                for (index, selected) in selected.iter().enumerate() {
                    if *selected {
                        let value = self.fetch_long(bus)?;
                        self.set_fp_control(index, value);
                    }
                }
                Ok(())
            }
            Ea::Imm => Err(ExecError::Illegal),
            _ => {
                let bytes = 4 * count;
                let (mut address, postincrement) = self.operand_ea(bus, ea, bytes)?;
                for (index, selected) in selected.iter().enumerate() {
                    if !*selected {
                        continue;
                    }
                    let fc = self.operand_fc();
                    if load {
                        let value = self.read32(bus, fc, address)?;
                        self.set_fp_control(index, value);
                    } else {
                        let value = self.get_fp_control(index);
                        self.write32(bus, fc, address, value)?;
                    }
                    address = address.wrapping_add(4);
                }
                if let Some(register) = postincrement {
                    let pointer = &mut self.registers.a[register as usize];
                    *pointer = pointer.wrapping_add(bytes);
                }
                Ok(())
            }
        }
    }

    fn get_fp_control(&self, index: usize) -> u32 {
        match index {
            0 => self.fpu.fpcr,
            1 => self.fpu.fpsr,
            _ => self.fpu.fpiar,
        }
    }

    fn set_fp_control(&mut self, index: usize, value: u32) {
        match index {
            // Unimplemented bits are ignored and read as zero.
            0 => self.fpu.fpcr = value & 0xFFF0,
            1 => self.fpu.fpsr = value & 0x0FFF_FFF8,
            _ => self.fpu.fpiar = value,
        }
    }

    /// The version and size bytes of an IDLE frame and of a BUSY one. The 68882
    /// adds 32 bytes of its conversion unit's state to each (User's Manual,
    /// table 6-6).
    const fn fpu_frame_formats(&self) -> (u32, u32) {
        match self.config.fpu {
            FpuVariant::Mc68882 => (0x1F38, 0x1FD4),
            _ => (0x1F18, 0x1FB4),
        }
    }

    /// `FSAVE <ea>`: save a NULL or IDLE state frame.
    ///
    /// A BUSY frame says that the FPU was in the middle of an instruction, which
    /// it never is here: each one is over before the next starts. What such a
    /// frame holds is not documented, so `FRESTORE` takes one and finds nothing.
    #[inline(never)]
    fn execute_fsave(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<(), ExecError> {
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        if matches!(
            ea,
            Ea::Dn(_) | Ea::An(_) | Ea::PostInc(_) | Ea::Imm | Ea::PcDisp16 | Ea::PcIndex
        ) {
            return Err(ExecError::Illegal);
        }
        if !self.registers.sr.supervisor() {
            return Err(ExecError::Privilege);
        }
        if self.has_040_fpu() {
            return self.save_040(bus, ea);
        }
        let (idle, _) = self.fpu_frame_formats();
        // Format word: version in the top byte, size of the rest in the next.
        let (format, size) = if self.fpu_used {
            (idle << 16, idle & 0xFF)
        } else {
            (0, 0)
        };
        let (address, _) = self.operand_ea(bus, ea, 4 + size)?;
        let fc = self.data_fc();
        self.write32(bus, fc, address, format)?;
        let operand = self.exceptional_operand.to_memory();
        for offset in (4..=size).step_by(4) {
            // A command word, of use only while that instruction is due, and a
            // reserved one; more of the same in a 68882; and the last 20 bytes.
            let left = size - offset;
            let word = match left {
                8..=16 => {
                    let at = 16 - left as usize;
                    let bytes = [0, 1, 2, 3].map(|index| operand[at + index]);
                    u32::from_be_bytes(bytes)
                }
                0 if self.pending_fpu_trap.is_some() => IDLE_FLAGS,
                0 => IDLE_FLAGS | NO_PENDING_EXCEPTION,
                _ if offset == 4 => 0xFFFF,
                _ => 0,
            };
            self.write32(bus, fc, address.wrapping_add(offset), word)?;
        }
        self.pending_fpu_trap = None;
        Ok(())
    }

    /// `FRESTORE <ea>`: consume a state frame.
    #[inline(never)]
    fn execute_frestore(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<(), ExecError> {
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        if matches!(ea, Ea::Dn(_) | Ea::An(_) | Ea::PreDec(_) | Ea::Imm) {
            return Err(ExecError::Illegal);
        }
        if !self.registers.sr.supervisor() {
            return Err(ExecError::Privilege);
        }
        let (address, postincrement) = self.operand_ea(bus, ea, 4)?;
        if self.has_040_fpu() {
            let size = self.restore_040(bus, address)?;
            if let Some(register) = postincrement {
                let pointer = &mut self.registers.a[register as usize];
                *pointer = pointer.wrapping_add(size);
            }
            return Ok(());
        }
        let fc = self.operand_fc();
        let format = self.read32(bus, fc, address)? >> 16;
        let (idle, busy) = self.fpu_frame_formats();
        let size = if format >> 8 == 0 {
            // Version 0 is a NULL frame, whatever the size byte says.
            0
        } else if format == idle || format == busy {
            format & 0xFF
        } else {
            return Err(ExecError::Exception(Exception::FormatError));
        };
        let mut last = [0; 5];
        for offset in (4..=size).step_by(4) {
            last.rotate_left(1);
            last[4] = self.read32(bus, fc, address.wrapping_add(offset))?;
        }
        if size == 0 {
            self.reset_fpu();
        } else {
            self.fpu_used = true;
            if format == idle {
                let mut operand = [0; 12];
                for (chunk, word) in operand.chunks_exact_mut(4).zip(last) {
                    chunk.copy_from_slice(&word.to_be_bytes());
                }
                self.exceptional_operand = Extended80::from_memory(operand);
            }
            // The frame says that a trap is due; FPSR and FPCR, which are
            // restored first, say which. A BUSY frame says nothing.
            self.pending_fpu_trap = if format == idle && last[4] & NO_PENDING_EXCEPTION == 0 {
                self.fpu.trap_vector()
            } else {
                None
            };
        }
        if let Some(register) = postincrement {
            let pointer = &mut self.registers.a[register as usize];
            *pointer = pointer.wrapping_add(4 + size);
        }
        Ok(())
    }

    /// The state after a hardware reset or a NULL `FRESTORE`.
    pub(super) fn reset_fpu(&mut self) {
        self.fpu.reset();
        self.fpu_used = false;
        self.pending_fpu_trap = None;
        self.state_frame = None;
        self.exceptional_operand = Extended80::ZERO;
    }

    #[inline(never)]
    fn execute_ftrapcc(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<(), ExecError> {
        let extension = self.fetch_word(bus)?;
        self.check_unordered((extension & 0x3F) as u8)?;
        match opcode & 7 {
            2 => {
                let _ = self.fetch_word(bus)?;
            }
            3 => {
                let _ = self.fetch_long(bus)?;
            }
            _ => {}
        }
        if fp_condition((extension & 0x3F) as u8, self.fpu.condition_codes()) {
            return Err(ExecError::Exception(Exception::Trapv));
        }
        Ok(())
    }

    /// Set (and optionally trap on) BSUN for a signaling condition.
    fn check_unordered(&mut self, condition_code: u8) -> Result<(), ExecError> {
        let signaling = condition_code & 0x10 != 0;
        if signaling && self.fpu.condition_codes() & condition::NAN != 0 {
            let bit = exception::BSUN;
            self.fpu.raise_exception(bit);
            if self.fpu.exception_enable() & bit != 0 {
                // Only this puts a conditional instruction in FPIAR. A 68040
                // leaves even that to its software package (MC68040 User's
                // Manual, 9.7.1.1).
                if self.has_040_fpu() {
                    self.post_unordered_040();
                } else {
                    self.fpu.fpiar = self.instruction_pc;
                }
                self.acknowledge_fpu_trap(48);
                return Err(ExecError::Exception(Exception::FpuTrap { vector: 48 }));
            }
        }
        Ok(())
    }

    #[inline(never)]
    fn execute_fbcc(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
        long: bool,
    ) -> Result<(), ExecError> {
        self.check_unordered((opcode & 0x1F) as u8)?;
        let extension = self.fetch_word(bus)?;
        if opcode == 0xF280 && extension == 0 {
            return Ok(()); // FNOP
        }
        let displacement = if long {
            u32::from(extension) << 16 | u32::from(self.fetch_word(bus)?)
        } else {
            extension as i16 as i32 as u32
        };
        let taken = fp_condition((opcode & 0x1F) as u8, self.fpu.condition_codes());
        if taken {
            let base = self.instruction_pc.wrapping_add(2);
            let target = base.wrapping_add(displacement);
            self.check_target(target)?;
            self.registers.pc = target;
            self.restart_prefetch_discard(bus, 2)?;
        } else {
            self.idle(bus, 4);
        }
        Ok(())
    }

    #[inline(never)]
    fn execute_fscc(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<(), ExecError> {
        // The condition predicate is in the extension word.
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        if matches!(ea, Ea::An(_) | Ea::PcDisp16 | Ea::PcIndex | Ea::Imm) {
            return Err(ExecError::Illegal);
        }
        let extension = self.fetch_word(bus)?;
        self.check_unordered((extension & 0x3F) as u8)?;
        let value = if fp_condition((extension & 0x3F) as u8, self.fpu.condition_codes()) {
            0xFF
        } else {
            0x00
        };
        self.ea_write(bus, ea, Size::Byte, value)?;
        Ok(())
    }

    #[inline(never)]
    fn execute_fdbcc(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<(), ExecError> {
        self.synchronize();
        let condition_word = self.fetch_word(bus)?;
        self.check_unordered((condition_word & 0x3F) as u8)?;
        let displacement = self.fetch_word(bus)? as i16 as i32 as u32;
        if fp_condition((condition_word & 0x3F) as u8, self.fpu.condition_codes()) {
            self.idle(bus, 4);
            return Ok(());
        }
        self.note_counted();
        let register = (opcode & 7) as usize;
        let counter = (self.registers.d[register] as u16).wrapping_sub(1);
        // The base is the displacement word, after the condition word.
        let target = self
            .instruction_pc
            .wrapping_add(4)
            .wrapping_add(displacement);
        if counter != 0xFFFF {
            self.check_target(target)?;
        }
        self.registers.d[register] =
            (self.registers.d[register] & 0xFFFF_0000) | u32::from(counter);
        if counter != 0xFFFF {
            self.registers.pc = target;
            self.restart_prefetch_discard(bus, 2)?;
        } else {
            self.idle(bus, 4);
        }
        Ok(())
    }

    /// FINT and FINTRZ.
    #[inline(never)]
    fn execute_fint(&mut self, destination: usize, source: Extended80, mode: RoundingMode) {
        let value = arith::integer(source, self.fpu.precision(), mode);
        self.record_operand_exceptions(&[source]);
        if !source.is_nan() && compare_extended(value, source).is_ne() {
            self.fpu.raise_exception(exception::INEXACT);
        }
        self.store_fp_result(destination, value);
    }

    /// An operation on the destination and the source, rounded to `precision`
    /// or to the FPCR's.
    #[inline(never)]
    fn execute_binary(
        &mut self,
        destination: usize,
        source: Extended80,
        precision: Option<Precision>,
        operation: fn(Extended80, Extended80, Precision, RoundingMode) -> Rounded,
    ) {
        let left = self.fpu.fp[destination];
        let precision = precision.unwrap_or(self.fpu.precision());
        let result = operation(left, source, precision, self.fpu.rounding_mode());
        self.record_fp_exception(result, &[left, source]);
        self.store_fp_result(destination, result.value);
    }

    /// FSGLMUL: both mantissas are cut to 24 bits before the multiplication
    /// (M68000PRM, FSGLMUL note).
    #[inline(never)]
    fn execute_fsglmul(&mut self, destination: usize, source: Extended80) {
        fn single_mantissa(value: Extended80) -> Extended80 {
            if value.is_nan() {
                return value;
            }
            let mantissa = value.mantissa & 0xFFFF_FF00_0000_0000;
            Extended80::from_parts(value.sign, value.exponent, mantissa)
        }
        self.execute_binary(
            destination,
            source,
            Some(Precision::SingleMantissa),
            |a, b, precision, mode| {
                arith::mul_rounded(single_mantissa(a), single_mantissa(b), precision, mode)
            },
        );
    }

    #[inline(never)]
    fn execute_fsincos(
        &mut self,
        sine_destination: usize,
        cosine_destination: usize,
        source: Extended80,
    ) {
        let (precision, mode) = (self.fpu.precision(), self.fpu.rounding_mode());
        let cosine = Monadic::COSINE.apply(source, precision, mode);
        let sine = Monadic::SINE.apply(source, precision, mode);
        self.record_fp_exception(sine, &[source]);
        // The cosine is stored first; if both share a register the sine wins.
        self.write_fp_register(cosine_destination, cosine.value);
        self.store_fp_result(sine_destination, sine.value);
    }

    /// FMOD, or FREM if the quotient is the `nearest` integer.
    #[inline(never)]
    fn execute_remainder(&mut self, destination: usize, source: Extended80, nearest: bool) {
        let left = self.fpu.fp[destination];
        let (precision, mode) = (self.fpu.precision(), self.fpu.rounding_mode());
        let (result, quotient) = arith::remainder_rounded(left, source, nearest, precision, mode);
        self.fpu.set_quotient(quotient);
        self.record_fp_exception(result, &[left, source]);
        self.store_fp_result(destination, result.value);
    }

    /// Report signaling-NaN operands, of which the last is the source.
    fn record_operand_exceptions(&mut self, operands: &[Extended80]) {
        if operands.iter().any(|operand| operand.is_signaling_nan()) {
            self.raise_operand_exception(exception::SNAN, operands[operands.len() - 1]);
        }
    }

    /// Set exception-status bits that the operands are to blame for. Their
    /// handler is given the source (MC68881/MC68882 User's Manual, 6.1.2, 6.1.3
    /// and 6.1.6).
    fn raise_operand_exception(&mut self, bits: u8, source: Extended80) {
        self.fpu.raise_exception(bits);
        self.exceptional_operand = source;
    }

    /// Set the exception-status bits of a result with no other exception.
    fn record_rounding(&mut self, result: Rounded) {
        self.fpu.raise_exception(result.exceptions());
        self.intermediate = result.intermediate;
        if result.overflow || result.underflow {
            self.exceptional_operand = result.exceptional;
        }
    }

    /// Store an arithmetic result and set the condition codes from it.
    fn store_fp_result(&mut self, register: usize, value: Extended80) {
        self.write_fp_register(register, value);
        self.update_fp_condition_codes(value);
    }

    /// Store a result whose exceptions are recorded.
    ///
    /// With their traps enabled, these three exceptions leave the result to the
    /// handler (MC68881 User's Manual, 6.1.2, 6.1.3 and 6.1.6). So do an overflow
    /// and an underflow on a 68040, which always trap (M68040UM 9.7.4.2 and
    /// 9.7.5.2).
    fn write_fp_register(&mut self, register: usize, value: Extended80) {
        const LEAVES_REGISTER: u8 = exception::SNAN | exception::OPERR | exception::DIVIDE_BY_ZERO;
        const OUT_OF_RANGE: u8 = exception::OVERFLOW | exception::UNDERFLOW;
        let status = self.fpu.exception_status();
        let trapped = status & self.fpu.exception_enable() & LEAVES_REGISTER != 0
            || self.has_040_fpu() && status & OUT_OF_RANGE != 0;
        if !trapped {
            self.fpu.fp[register] = value;
        }
    }

    /// FMOVE to an FP register, which rounds to `precision` or to the FPCR's.
    fn move_to_fp_register(
        &mut self,
        register: usize,
        value: Extended80,
        precision: Option<Precision>,
    ) {
        let precision = precision.unwrap_or(self.fpu.precision());
        let result = arith::round_rounded(value, precision, self.fpu.rounding_mode());
        self.record_operand_exceptions(&[value]);
        self.record_rounding(result);
        self.store_fp_result(register, result.value);
    }

    /// Set the exception-status bits that the operands and the result call for.
    /// An infinity that did not overflow from finite operands is a division by
    /// zero.
    fn record_fp_exception(&mut self, result: Rounded, operands: &[Extended80]) {
        self.record_operand_exceptions(operands);
        if operands.iter().any(|operand| operand.is_nan()) {
            return;
        }
        let from_finite = operands.iter().all(|operand| operand.is_finite());
        let source = operands[operands.len() - 1];
        if result.value.is_nan() {
            self.raise_operand_exception(exception::OPERR, source);
        } else if result.value.is_infinite() && from_finite && !result.overflow {
            self.raise_operand_exception(exception::DIVIDE_BY_ZERO, source);
        } else {
            self.record_rounding(result);
        }
    }

    #[inline(never)]
    fn execute_fcmp(&mut self, destination: usize, b: Extended80) {
        let a = self.fpu.fp[destination];
        self.record_operand_exceptions(&[a, b]);
        let mut codes = 0;
        if a.is_nan() || b.is_nan() {
            codes |= condition::NAN;
        } else {
            let ordering = compare_extended(a, b);
            if ordering == core::cmp::Ordering::Less {
                codes |= condition::N;
            }
            if ordering == core::cmp::Ordering::Equal {
                codes |= condition::Z;
            }
            // Equal zeros and equal infinities keep the destination's sign, and
            // the infinity bit is never set (M68000PRM, FCMP operation table).
            if ordering == core::cmp::Ordering::Equal && a.sign && (a.is_zero() || a.is_infinite())
            {
                codes |= condition::N;
            }
        }
        self.fpu.set_condition_codes(codes);
    }

    fn update_fp_condition_codes(&mut self, value: Extended80) {
        let mut codes = 0;
        if value.is_nan() {
            codes |= condition::NAN;
        } else if value.is_infinite() {
            codes |= condition::I;
        } else if value.is_zero() {
            codes |= condition::Z;
        }
        if value.sign {
            codes |= condition::N;
        }
        self.fpu.set_condition_codes(codes);
    }
}

/// Number of bytes in a floating-point memory operand format.
fn operand_bytes(format: u16) -> Result<u32, ExecError> {
    match format {
        0 | 1 => Ok(4),      // long integer, single
        2 | 3 | 7 => Ok(12), // extended, packed
        4 => Ok(2),          // word integer
        5 => Ok(8),          // double
        6 => Ok(1),          // byte integer
        _ => Err(ExecError::Exception(Exception::LineF)),
    }
}

/// How far `(An)+` and `-(An)` move for an operand of `bytes`: A7 stays even.
fn pointer_step(register: u8, bytes: u32) -> u32 {
    if register == 7 && bytes == 1 {
        2
    } else {
        bytes
    }
}

/// Evaluate one of the 32 floating-point conditional predicates.
///
/// `codes` is the FPSR condition code byte.
pub fn fp_condition(code: u8, codes: u8) -> bool {
    let nan = codes & condition::NAN != 0;
    let n = codes & condition::N != 0;
    let z = codes & condition::Z != 0;
    // Bit 4 selects the signaling variant (which may raise BSUN); the
    // predicate itself is the low nibble for both groups.
    match code & 0x0F {
        0x0 => false,            // F
        0x1 => z,                // EQ
        0x2 => !(nan || z || n), // OGT
        0x3 => z || !(nan || n), // OGE
        0x4 => n && !(nan || z), // OLT
        0x5 => z || (n && !nan), // OLE
        0x6 => !(nan || z),      // OGL
        0x7 => !nan,             // OR
        0x8 => nan,              // UN
        0x9 => nan || z,         // UEQ
        0xA => nan || !(n || z), // UGT
        0xB => nan || z || !n,   // UGE
        0xC => nan || (n && !z), // ULT
        0xD => nan || z || n,    // ULE
        0xE => !z,               // NE
        _ => true,               // T
    }
}

/// Compare two non-NaN extended values arithmetically.
fn compare_extended(a: Extended80, b: Extended80) -> core::cmp::Ordering {
    /// The magnitude as a normalized exponent and mantissa.
    fn magnitude(value: Extended80) -> (i32, u64) {
        if value.is_infinite() {
            return (i32::MAX, 0); // whatever its integer bit
        }
        if value.is_zero() {
            return (i32::MIN, 0);
        }
        let shift = value.mantissa.leading_zeros();
        let exponent = i32::from(value.exponent) - shift as i32;
        (exponent, value.mantissa << shift)
    }
    let order = magnitude(a).cmp(&magnitude(b));
    match (a.sign, b.sign) {
        _ if a.is_zero() && b.is_zero() => core::cmp::Ordering::Equal,
        (false, true) => core::cmp::Ordering::Greater,
        (true, false) => core::cmp::Ordering::Less,
        (false, false) => order,
        (true, true) => order.reverse(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::Bus;
    use crate::cpu::{CpuConfig, CpuVariant, PrefetchModel};
    use crate::fpu::registers::condition;
    use crate::fpu::RoundingMode;

    use crate::fpu::Extended80;
    use crate::test_support::FlatBus;

    fn cpu_with(fpu: FpuVariant) -> Cpu {
        let mut cpu = Cpu::new(CpuConfig {
            variant: CpuVariant::Mc68000,
            fpu,
            prefetch_model: PrefetchModel::Fast,
        });
        cpu.registers_mut().pc = 0x100;
        cpu.registers_mut().a[7] = 0x800;
        cpu
    }

    #[test]
    fn absent_fpu_raises_line_f() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF280).unwrap();
        bus.write_u16(0x102, 0).unwrap();
        bus.write_u32(0x2C, 0x0000_3000).unwrap(); // vector 11
        let mut cpu = cpu_with(FpuVariant::None);
        let info = cpu.step(&mut bus).unwrap();
        assert_eq!(info.pc_after, 0x3000);
        assert_eq!(cpu.registers().a[7], 0x7FA);
    }

    /// Step the instruction at `$100` and return its stacked PC, checking that
    /// it went through vector 11.
    fn stacked_f_line_pc(mut cpu: Cpu, words: &[u16]) -> u32 {
        let mut bus = FlatBus::new();
        for (index, word) in words.iter().enumerate() {
            bus.write_u16(0x100 + 2 * index as u32, *word).unwrap();
        }
        bus.write_u32(0x2C, 0x0000_3000).unwrap(); // vector 11
        let info = cpu.step(&mut bus).unwrap();
        assert_eq!(info.pc_after, 0x3000, "{words:04X?}");
        bus.read_u32(cpu.registers().a[7] + 2).unwrap()
    }

    #[test]
    fn every_f_line_word_without_an_fpu_stacks_its_own_address() {
        for opcode in 0xF000..=0xFFFF {
            let cpu = cpu_with(FpuVariant::None);
            assert_eq!(stacked_f_line_pc(cpu, &[opcode, 0]), 0x100, "{opcode:04X}");
        }
    }

    #[test]
    fn encodings_the_68881_lacks_stack_the_instruction_address() {
        let cases: [&[u16]; 8] = [
            &[0xF000, 0x0000],         // coprocessor 0
            &[0xF200, 0x007F],         // no such command
            &[0xF200, 0x5C40],         // FMOVECR of an empty ROM offset
            &[0xF200, 0x6800, 0x4E71], // FMOVE.X FP0,D0
            &[0xF200, 0x4800, 0x4E71], // FMOVE.X D0,FP0
            &[0xF210, 0x407F],         // no such command, operand in memory
            &[0xF2C0, 0x0000],         // FBcc.L on a 68000
            &[0xF380, 0x0000],         // unassigned opcode type
        ];
        for words in cases {
            let cpu = cpu_with(FpuVariant::Mc68881);
            assert_eq!(stacked_f_line_pc(cpu, words), 0x100, "{words:04X?}");
        }
    }

    #[test]
    fn f_line_stacks_its_own_address_with_exact_prefetch() {
        let mut cpu = Cpu::new(CpuConfig {
            variant: CpuVariant::Mc68000,
            fpu: FpuVariant::None,
            prefetch_model: PrefetchModel::Exact,
        });
        cpu.registers_mut().pc = 0x100;
        cpu.registers_mut().a[7] = 0x800;
        cpu.set_prefetch(0xF200, 0x0022);
        assert_eq!(stacked_f_line_pc(cpu, &[0xF200, 0x0022]), 0x100);
    }

    #[test]
    fn f_line_on_the_68020_stacks_a_format0_frame() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        bus.write_u16(0x102, 0x007F).unwrap(); // no such command
        bus.write_u32(0x2C, 0x0000_3000).unwrap();
        let mut cpu = Cpu::new(CpuConfig {
            variant: CpuVariant::Mc68020,
            fpu: FpuVariant::Mc68881,
            prefetch_model: PrefetchModel::Fast,
        });
        cpu.registers_mut().pc = 0x100;
        cpu.registers_mut().a[7] = 0x800;
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().a[7], 0x7F8);
        assert_eq!(bus.read_u32(0x7FA).unwrap(), 0x100);
        assert_eq!(bus.read_u16(0x7FE).unwrap(), 0x002C); // format 0, vector 11
    }

    #[test]
    fn fnop_executes_with_fpu() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF280).unwrap();
        bus.write_u16(0x102, 0).unwrap();
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        let info = cpu.step(&mut bus).unwrap();
        assert_eq!(info.pc_after, 0x104);
    }

    #[test]
    fn fadd_adds_registers() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        // source FP1, destination FP2, FADD opcode.
        bus.write_u16(0x102, (1 << 10) | (2 << 7) | 0x22).unwrap();
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits(1.5f64.to_bits());
        cpu.fpu_mut().fp[2] = Extended80::from_f64_bits(2.25f64.to_bits());
        cpu.step(&mut bus).unwrap();
        assert_eq!(
            cpu.fpu().fp[2].to_f64_bits(RoundingMode::Nearest),
            3.75f64.to_bits()
        );
        assert_eq!(cpu.fpu().condition_codes(), 0);
    }

    #[test]
    fn fadd_sets_negative_condition() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        bus.write_u16(0x102, (1 << 10) | (2 << 7) | 0x22).unwrap();
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits((-1.0f64).to_bits());
        cpu.fpu_mut().fp[2] = Extended80::from_f64_bits((-2.0f64).to_bits());
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.fpu().condition_codes(), condition::N);
    }

    #[test]
    fn unimplemented_f_line_raises_exception() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        bus.write_u16(0x102, 0x007F).unwrap();
        bus.write_u32(0x2C, 0x0000_3000).unwrap();
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        let info = cpu.step(&mut bus).unwrap();
        assert_eq!(info.pc_after, 0x3000);
    }

    #[test]
    fn fsub_subtracts_registers() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        bus.write_u16(0x102, (1 << 10) | (2 << 7) | 0x28).unwrap();
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits(1.5f64.to_bits());
        cpu.fpu_mut().fp[2] = Extended80::from_f64_bits(2.25f64.to_bits());
        cpu.step(&mut bus).unwrap();
        assert_eq!(
            cpu.fpu().fp[2].to_f64_bits(RoundingMode::Nearest),
            0.75f64.to_bits()
        );
    }

    #[test]
    fn ftst_sets_condition_codes() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        bus.write_u16(0x102, (1 << 10) | 0x3A).unwrap();
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits((-2.0f64).to_bits());
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.fpu().condition_codes(), condition::N);

        bus.write_u16(0x104, 0xF200).unwrap();
        bus.write_u16(0x106, (1 << 10) | 0x3A).unwrap();
        cpu.fpu_mut().fp[1] = Extended80::ZERO;
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.fpu().condition_codes(), condition::Z);
    }

    #[test]
    fn fmul_multiplies_registers() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        bus.write_u16(0x102, (1 << 10) | (2 << 7) | 0x23).unwrap();
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits(1.5f64.to_bits());
        cpu.fpu_mut().fp[2] = Extended80::from_f64_bits(2.0f64.to_bits());
        cpu.step(&mut bus).unwrap();
        assert_eq!(
            cpu.fpu().fp[2].to_f64_bits(RoundingMode::Nearest),
            3.0f64.to_bits()
        );
    }

    #[test]
    fn fdiv_divides_registers() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        bus.write_u16(0x102, (1 << 10) | (2 << 7) | 0x20).unwrap();
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits(2.0f64.to_bits());
        cpu.fpu_mut().fp[2] = Extended80::from_f64_bits(5.0f64.to_bits());
        cpu.step(&mut bus).unwrap();
        assert_eq!(
            cpu.fpu().fp[2].to_f64_bits(RoundingMode::Nearest),
            2.5f64.to_bits()
        );
    }

    #[test]
    fn fcmp_sets_condition_codes() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        bus.write_u16(0x102, (1 << 10) | (2 << 7) | 0x38).unwrap();
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits(2.0f64.to_bits());
        cpu.fpu_mut().fp[2] = Extended80::from_f64_bits(1.0f64.to_bits());
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.fpu().condition_codes(), condition::N);

        bus.write_u16(0x104, 0xF200).unwrap();
        bus.write_u16(0x106, (1 << 10) | (2 << 7) | 0x38).unwrap();
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits(1.0f64.to_bits());
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.fpu().condition_codes(), condition::Z);
    }

    #[test]
    fn fsqrt_takes_square_root() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        bus.write_u16(0x102, (1 << 10) | (2 << 7) | 0x04).unwrap();
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits(4.0f64.to_bits());
        cpu.step(&mut bus).unwrap();
        assert_eq!(
            cpu.fpu().fp[2].to_f64_bits(RoundingMode::Nearest),
            2.0f64.to_bits()
        );

        bus.write_u16(0x104, 0xF200).unwrap();
        bus.write_u16(0x106, (1 << 10) | (2 << 7) | 0x04).unwrap();
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits(2.0f64.to_bits());
        cpu.step(&mut bus).unwrap();
        let root = f64::from_bits(cpu.fpu().fp[2].to_f64_bits(RoundingMode::Nearest));
        assert!((root - 2.0f64.sqrt()).abs() < 1e-15);
    }

    #[test]
    fn fscc_sets_byte_on_true() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF240).unwrap(); // FScc D0
        bus.write_u16(0x102, 1).unwrap(); // EQ
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.fpu_mut().set_condition_codes(condition::Z);
        cpu.registers_mut().d[0] = 0x1234_5600;
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().d[0], 0x1234_56FF);

        bus.write_u16(0x104, 0xF240).unwrap();
        bus.write_u16(0x106, 1).unwrap();
        cpu.fpu_mut().set_condition_codes(0);
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().d[0], 0x1234_5600);
    }

    #[test]
    fn fbcc_branches_when_taken() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF28F).unwrap(); // FBcc T
        bus.write_u16(0x102, 4).unwrap();
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().pc, 0x106);
    }

    #[test]
    fn fdbcc_decrements_and_branches() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF248).unwrap(); // FDBcc F,D0
        bus.write_u16(0x102, 0).unwrap(); // condition F
        bus.write_u16(0x104, 2).unwrap(); // displacement
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.registers_mut().d[0] = 2;
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().d[0] & 0xFFFF, 1);
        // Counted from the displacement word.
        assert_eq!(cpu.registers().pc, 0x106);
    }

    #[test]
    fn fmove_moves_between_fp_registers() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        bus.write_u16(0x102, (1 << 10) | (2 << 7)).unwrap(); // FMOVE FP1,FP2
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits(1.5f64.to_bits());
        cpu.step(&mut bus).unwrap();
        assert_eq!(
            cpu.fpu().fp[2].to_f64_bits(RoundingMode::Nearest),
            1.5f64.to_bits()
        );
    }

    #[test]
    fn fmovem_moves_control_registers() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        bus.write_u16(0x102, 0x9000).unwrap(); // FMOVE.L D0,FPCR
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.registers_mut().d[0] = 0xFFFF_FFFF;
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.fpu().fpcr, 0xFFF0);

        bus.write_u16(0x104, 0xF200).unwrap();
        bus.write_u16(0x106, 0xB000).unwrap(); // FMOVE.L FPCR,D0
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().d[0], 0xFFF0);
    }

    #[test]
    fn fmove_extended_from_memory() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF210).unwrap(); // FMOVE.X (A0),FP1
        bus.write_u16(0x102, 0x4880).unwrap();
        let value = Extended80::from_f64_bits(1.5f64.to_bits());
        for (index, byte) in value.to_memory().into_iter().enumerate() {
            bus.write_u8(0x200 + index as u32, byte).unwrap();
        }
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.registers_mut().a[0] = 0x200;
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.fpu().fp[1], value);
    }

    #[test]
    fn fmove_extended_to_memory() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF210).unwrap(); // FMOVE.X FP1,(A0)
        bus.write_u16(0x102, 0x6880).unwrap();
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.registers_mut().a[0] = 0x300;
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits(1.5f64.to_bits());
        cpu.step(&mut bus).unwrap();
        let mut bytes = [0u8; 12];
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte = bus.read_u8(0x300 + index as u32).unwrap();
        }
        assert_eq!(Extended80::from_memory(bytes), cpu.fpu().fp[1]);
    }

    #[test]
    fn fmove_long_from_memory() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF210).unwrap(); // FMOVE.L (A0),FP1
        bus.write_u16(0x102, 0x4080).unwrap();
        bus.write_u32(0x200, 0xFFFF_FFFE).unwrap();
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.registers_mut().a[0] = 0x200;
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.fpu().fp[1], Extended80::from_i32(-2));
    }

    #[test]
    fn fmove_word_to_memory_rounds() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF210).unwrap(); // FMOVE.W FP1,(A0)
        bus.write_u16(0x102, 0x7080).unwrap();
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.registers_mut().a[0] = 0x300;
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits(2.5f64.to_bits());
        cpu.step(&mut bus).unwrap();
        assert_eq!(bus.read_u16(0x300).unwrap(), 2); // ties to even
    }

    #[test]
    fn fmovem_stores_fp_list() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF210).unwrap(); // FMOVEM FP0,(A0)
        bus.write_u16(0x102, 0xF080).unwrap(); // static list, FP0
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.registers_mut().a[0] = 0x200;
        cpu.fpu_mut().fp[0] = Extended80::from_f64_bits(1.5f64.to_bits());
        cpu.step(&mut bus).unwrap();
        let mut bytes = [0u8; 12];
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte = bus.read_u8(0x200 + index as u32).unwrap();
        }
        assert_eq!(Extended80::from_memory(bytes), cpu.fpu().fp[0]);
    }

    #[test]
    fn fmovem_loads_fp_list_with_postincrement() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF218).unwrap(); // FMOVEM (A0)+,FP1
        bus.write_u16(0x102, 0xD040).unwrap(); // load, static list, FP1
        let value = Extended80::from_f64_bits(2.5f64.to_bits());
        for (index, byte) in value.to_memory().into_iter().enumerate() {
            bus.write_u8(0x300 + index as u32, byte).unwrap();
        }
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.registers_mut().a[0] = 0x300;
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.fpu().fp[1], value);
        assert_eq!(cpu.registers().a[0], 0x30C);
    }

    #[test]
    fn fsin_executes() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        bus.write_u16(0x102, (1 << 10) | (2 << 7) | 0x0E).unwrap();
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits(0.5f64.to_bits());
        cpu.step(&mut bus).unwrap();
        let result = f64::from_bits(cpu.fpu().fp[2].to_f64_bits(RoundingMode::Nearest));
        assert!((result - 0.5f64.sin()).abs() < 1e-15, "result = {result}");
    }

    #[test]
    fn fsincos_writes_both_registers() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        // source FP1, sine FP2, cosine FP3
        bus.write_u16(0x102, (1 << 10) | (2 << 7) | 0x30 | 3)
            .unwrap();
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits(0.5f64.to_bits());
        cpu.step(&mut bus).unwrap();
        let sine = f64::from_bits(cpu.fpu().fp[2].to_f64_bits(RoundingMode::Nearest));
        let cosine = f64::from_bits(cpu.fpu().fp[3].to_f64_bits(RoundingMode::Nearest));
        assert!((sine - 0.5f64.sin()).abs() < 1e-15);
        assert!((cosine - 0.5f64.cos()).abs() < 1e-15);
    }

    #[test]
    fn ftrapcc_traps_on_true() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF27C).unwrap(); // unsized FTRAPcc
        bus.write_u16(0x102, 0x0F).unwrap(); // condition T
        bus.write_u32(0x1C, 0x0000_4000).unwrap(); // vector 7
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        let info = cpu.step(&mut bus).unwrap();
        assert_eq!(info.pc_after, 0x4000);

        cpu.registers_mut().pc = 0x104;
        bus.write_u16(0x104, 0xF27C).unwrap();
        bus.write_u16(0x106, 0x00).unwrap(); // condition F
        let info = cpu.step(&mut bus).unwrap();
        assert_eq!(info.pc_after, 0x108);
    }

    #[test]
    fn fmove_packed_to_memory() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF210).unwrap(); // FMOVE.P FP1,(A0)
        bus.write_u16(0x102, 0x6C83).unwrap(); // source FP1, k = 3
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.registers_mut().a[0] = 0x200;
        cpu.fpu_mut().fp[1] = real(12345.678765);
        cpu.step(&mut bus).unwrap();
        let words = [
            bus.read_u32(0x200).unwrap(),
            bus.read_u32(0x204).unwrap(),
            bus.read_u32(0x208).unwrap(),
        ];
        assert_eq!(words, [0x0004_0001, 0x2300_0000, 0]);
        assert_eq!(cpu.fpu().exception_status(), exception::INEXACT);
    }

    #[test]
    fn fsave_and_frestore_null() {
        let mut bus = FlatBus::new();
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.registers_mut().a[0] = 0x200;
        cpu.fpu_mut().fp[0] = Extended80::from_f64_bits(1.5f64.to_bits());

        bus.write_u16(0x100, 0xF310).unwrap(); // FSAVE (A0)
        cpu.step(&mut bus).unwrap();
        assert_eq!(bus.read_u32(0x200).unwrap(), 0x1F18_0000); // idle frame

        bus.write_u16(0x102, 0xF350).unwrap(); // FRESTORE (A0)
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.fpu().fp[0], Extended80::from_f64_bits(1.5f64.to_bits()));

        // A NULL frame resets the programmer's model.
        bus.write_u16(0x300, 0x0000).unwrap();
        cpu.registers_mut().a[1] = 0x300;
        bus.write_u16(0x104, 0xF351).unwrap(); // FRESTORE (A1)
        cpu.step(&mut bus).unwrap();
        assert!(cpu.fpu().fp[0].is_nan());
        assert_eq!(cpu.fpu().fpcr, 0);
    }

    #[test]
    fn fmovecr_loads_constants() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        bus.write_u16(0x102, 0x5C80).unwrap(); // pi -> FP1
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.step(&mut bus).unwrap();
        let pi = f64::from_bits(cpu.fpu().fp[1].to_f64_bits(RoundingMode::Nearest));
        assert!((pi - std::f64::consts::PI).abs() < 1e-15);

        bus.write_u16(0x104, 0xF200).unwrap();
        bus.write_u16(0x106, 0x5CB2).unwrap(); // 10^0 = 1.0 -> FP1
        cpu.step(&mut bus).unwrap();
        assert_eq!(
            cpu.fpu().fp[1].to_f64_bits(RoundingMode::Nearest),
            1.0f64.to_bits()
        );
    }

    #[test]
    fn single_precision_mul_div() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        bus.write_u16(0x102, (1 << 10) | (2 << 7) | 0x27).unwrap(); // FSGLMUL
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits(1.5f64.to_bits());
        cpu.fpu_mut().fp[2] = Extended80::from_f64_bits(2.0f64.to_bits());
        cpu.step(&mut bus).unwrap();
        assert_eq!(
            cpu.fpu().fp[2].to_f64_bits(RoundingMode::Nearest),
            3.0f64.to_bits()
        );

        bus.write_u16(0x104, 0xF200).unwrap();
        bus.write_u16(0x106, (1 << 10) | (2 << 7) | 0x24).unwrap(); // FSGLDIV
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits(2.0f64.to_bits());
        cpu.fpu_mut().fp[2] = Extended80::from_f64_bits(5.0f64.to_bits());
        cpu.step(&mut bus).unwrap();
        assert_eq!(
            cpu.fpu().fp[2].to_f64_bits(RoundingMode::Nearest),
            2.5f64.to_bits()
        );
    }

    #[test]
    fn frestore_busy_frame_is_consumed() {
        let mut bus = FlatBus::new();
        bus.write_u32(0x300, 0x1FB4_0000).unwrap(); // busy frame format word
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.registers_mut().a[1] = 0x300;
        cpu.fpu_mut().fp[0] = Extended80::from_f64_bits(1.5f64.to_bits());
        bus.write_u16(0x100, 0xF351).unwrap(); // FRESTORE (A1)
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.fpu().fp[0], Extended80::from_f64_bits(1.5f64.to_bits()));
        assert_eq!(cpu.registers().a[1], 0x300);
    }

    #[test]
    fn fdiv_by_zero_records_exception() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        bus.write_u16(0x102, (1 << 10) | (2 << 7) | 0x20).unwrap();
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.fpu_mut().fp[1] = Extended80::ZERO;
        cpu.fpu_mut().fp[2] = Extended80::from_f64_bits(1.0f64.to_bits());
        cpu.step(&mut bus).unwrap();
        assert!(
            cpu.fpu().accrued_exception() & crate::fpu::registers::accrued::DIVIDE_BY_ZERO != 0
        );
    }

    #[test]
    fn fpiar_records_pc_when_exceptions_enabled() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        bus.write_u16(0x102, (1 << 10) | (2 << 7) | 0x22).unwrap();
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.fpu().fpiar, 0);

        bus.write_u16(0x104, 0xF200).unwrap();
        bus.write_u16(0x106, (1 << 10) | (2 << 7) | 0x22).unwrap();
        cpu.registers_mut().pc = 0x104;
        cpu.fpu_mut().fpcr = 0x0400; // divide-by-zero trap enabled
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.fpu().fpiar, 0x104);
    }

    #[test]
    fn fpu_exception_classes() {
        use crate::fpu::registers::{accrued, exception};
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        bus.write_u16(0x102, (1 << 7) | 0x22).unwrap(); // FADD FP0,FP1
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        let infinity = Extended80::from_parts(false, 0x7FFF, 0x8000_0000_0000_0000);
        let negative = Extended80::from_parts(true, 0x7FFF, 0x8000_0000_0000_0000);
        cpu.fpu_mut().fp[0] = infinity;
        cpu.fpu_mut().fp[1] = negative;
        cpu.step(&mut bus).unwrap();
        assert!(cpu.fpu().exception_status() & exception::OPERR != 0);
        assert!(cpu.fpu().accrued_exception() & accrued::INVALID != 0);

        bus.write_u16(0x104, 0xF200).unwrap();
        bus.write_u16(0x106, (1 << 7) | 0x23).unwrap(); // FMUL FP0,FP1
        cpu.registers_mut().pc = 0x104;
        let large = Extended80::from_parts(false, 0x7FFE, 0xFFFF_FFFF_FFFF_FFFF);
        cpu.fpu_mut().fp[0] = large;
        cpu.fpu_mut().fp[1] = large;
        cpu.step(&mut bus).unwrap();
        assert!(cpu.fpu().exception_status() & exception::OVERFLOW != 0);
        assert!(cpu.fpu().accrued_exception() & accrued::OVERFLOW != 0);
    }

    #[test]
    fn fmovem_control_memory_round_trip() {
        use crate::bus::Bus;
        let mut bus = FlatBus::new();
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.fpu_mut().fpcr = 0x10;
        cpu.fpu_mut().fpsr = 0x20;
        cpu.fpu_mut().fpiar = 0x33;
        cpu.registers_mut().a[0] = 0x300;
        bus.write_u16(0x100, 0xF210).unwrap();
        bus.write_u16(0x102, 0xBC00).unwrap(); // FMOVEM FPCR/FPSR/FPIAR,(A0)
        cpu.step(&mut bus).unwrap();
        assert_eq!(bus.read_u32(0x300).unwrap(), 0x10);
        assert_eq!(bus.read_u32(0x304).unwrap(), 0x20);
        assert_eq!(bus.read_u32(0x308).unwrap(), 0x33);

        cpu.fpu_mut().fpcr = 0;
        cpu.fpu_mut().fpsr = 0;
        cpu.fpu_mut().fpiar = 0;
        bus.write_u16(0x104, 0xF218).unwrap();
        bus.write_u16(0x106, 0x9C00).unwrap(); // FMOVEM (A0)+,FPCR/FPSR/FPIAR
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.fpu().fpcr, 0x10);
        assert_eq!(cpu.fpu().fpsr, 0x20);
        assert_eq!(cpu.fpu().fpiar, 0x33);
        assert_eq!(cpu.registers().a[0], 0x30C);
    }

    const FMOVE: u16 = 0x00;
    const FMUL: u16 = 0x23;
    const FADD: u16 = 0x22;

    /// The command word for `operation` from an external source to FP1.
    fn to_fp1(format: u16, operation: u16) -> u16 {
        0x4000 | format << 10 | 1 << 7 | operation
    }

    /// `operation` on a source of -2 with 5 in FP1.
    fn expected(operation: u16) -> f64 {
        match operation {
            FMOVE => -2.0,
            FADD => 3.0,
            _ => -10.0,
        }
    }

    #[test]
    fn immediate_sources_work_in_every_format() {
        // -2 in each format. The byte's upper half is not part of the operand.
        let cases: [(u16, &[u16]); 7] = [
            (0, &[0xFFFF, 0xFFFE]),
            (1, &[0xC000, 0x0000]),
            (2, &[0xC000, 0x0000, 0x8000, 0x0000, 0x0000, 0x0000]),
            (3, &[0x8000, 0x0002, 0x0000, 0x0000, 0x0000, 0x0000]),
            (4, &[0xFFFE]),
            (5, &[0xC000, 0x0000, 0x0000, 0x0000]),
            (6, &[0x55FE]),
        ];
        for model in [PrefetchModel::Fast, PrefetchModel::Exact] {
            for (format, operand) in cases {
                for operation in [FMOVE, FADD, FMUL] {
                    let command = to_fp1(format, operation);
                    let mut bus = FlatBus::new();
                    bus.write_u16(0x100, 0xF23C).unwrap();
                    bus.write_u16(0x102, command).unwrap();
                    for (index, word) in operand.iter().enumerate() {
                        bus.write_u16(0x104 + 2 * index as u32, *word).unwrap();
                    }
                    let mut cpu = Cpu::new(CpuConfig {
                        variant: CpuVariant::Mc68000,
                        fpu: FpuVariant::Mc68881,
                        prefetch_model: model,
                    });
                    cpu.registers_mut().pc = 0x100;
                    cpu.registers_mut().a[7] = 0x800;
                    if model == PrefetchModel::Exact {
                        cpu.set_prefetch(0xF23C, command);
                    }
                    cpu.fpu_mut().fp[1] = Extended80::from_f64_bits(5.0f64.to_bits());
                    let info = cpu.step(&mut bus).unwrap();
                    let context = (format, operation);
                    assert_eq!(
                        info.pc_after,
                        0x104 + 2 * operand.len() as u32,
                        "{context:?}"
                    );
                    assert_eq!(
                        cpu.fpu().fp[1].to_f64_bits(RoundingMode::Nearest),
                        expected(operation).to_bits(),
                        "{context:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn an_immediate_double_keeps_both_halves() {
        let mut bus = FlatBus::new();
        let value = 1.000_000_000_000_5f64;
        bus.write_u16(0x100, 0xF23C).unwrap();
        bus.write_u16(0x102, to_fp1(5, FMOVE)).unwrap();
        bus.write_u32(0x104, (value.to_bits() >> 32) as u32)
            .unwrap();
        bus.write_u32(0x108, value.to_bits() as u32).unwrap();
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.step(&mut bus).unwrap();
        assert_eq!(
            cpu.fpu().fp[1].to_f64_bits(RoundingMode::Nearest),
            value.to_bits()
        );
    }

    #[test]
    fn data_register_sources_work_in_the_four_formats_that_fit() {
        // -2 in each format, with upper bits the narrow ones must ignore.
        let cases = [
            (0, 0xFFFF_FFFE),
            (1, 0xC000_0000),
            (4, 0x1234_FFFE),
            (6, 0x1234_56FE),
        ];
        for (format, raw) in cases {
            for operation in [FMOVE, FADD, FMUL] {
                let mut bus = FlatBus::new();
                bus.write_u16(0x100, 0xF202).unwrap(); // source D2
                bus.write_u16(0x102, to_fp1(format, operation)).unwrap();
                let mut cpu = cpu_with(FpuVariant::Mc68881);
                cpu.registers_mut().d[2] = raw;
                cpu.fpu_mut().fp[1] = Extended80::from_f64_bits(5.0f64.to_bits());
                let info = cpu.step(&mut bus).unwrap();
                let context = (format, operation);
                assert_eq!(info.pc_after, 0x104, "{context:?}");
                assert_eq!(
                    cpu.fpu().fp[1].to_f64_bits(RoundingMode::Nearest),
                    expected(operation).to_bits(),
                    "{context:?}"
                );
                assert_eq!(cpu.registers().d[2], raw);
            }
        }
    }

    #[test]
    fn data_registers_refuse_the_formats_that_do_not_fit() {
        for format in [2, 3, 5] {
            for command in [
                to_fp1(format, FMOVE),
                to_fp1(format, FADD),
                0x6000 | format << 10 | 1 << 7, // FMOVE FP1,D0
            ] {
                let cpu = cpu_with(FpuVariant::Mc68881);
                let words = [0xF200, command];
                assert_eq!(stacked_f_line_pc(cpu, &words), 0x100, "{command:04X}");
            }
        }
    }

    #[test]
    fn enabled_exception_traps_with_fpu_frame() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        bus.write_u16(0x102, (1 << 7) | 0x22).unwrap(); // FADD FP0,FP1
        bus.write_u16(0x104, 0xF280).unwrap(); // FNOP takes the pending trap
        bus.write_u16(0x106, 0x0000).unwrap();
        bus.write_u32(0xD0, 0x0000_3000).unwrap(); // operand-error vector
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.fpu_mut().fpcr = 0x2000; // operand-error trap enabled
        let infinity = Extended80::from_parts(false, 0x7FFF, 0x8000_0000_0000_0000);
        let negative = Extended80::from_parts(true, 0x7FFF, 0x8000_0000_0000_0000);
        cpu.fpu_mut().fp[0] = infinity;
        cpu.fpu_mut().fp[1] = negative;
        let info = cpu.step(&mut bus).unwrap();
        assert_eq!(info.pc_after, 0x104);
        let info = cpu.step(&mut bus).unwrap();
        assert_eq!(info.pc_after, 0x3000);
        assert_eq!(bus.read_u32(0x7FC).unwrap(), 0x104);
    }

    #[test]
    fn disabled_exception_does_not_trap() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        bus.write_u16(0x102, (1 << 7) | 0x22).unwrap();
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        let infinity = Extended80::from_parts(false, 0x7FFF, 0x8000_0000_0000_0000);
        let negative = Extended80::from_parts(true, 0x7FFF, 0x8000_0000_0000_0000);
        cpu.fpu_mut().fp[0] = infinity;
        cpu.fpu_mut().fp[1] = negative;
        let info = cpu.step(&mut bus).unwrap();
        assert_eq!(info.pc_after, 0x104);
    }

    #[test]
    fn quotient_byte_and_operand_exceptions() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        bus.write_u16(0x102, (1 << 7) | 0x21).unwrap(); // FMOD FP0,FP1
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.fpu_mut().fp[0] = Extended80::from_f64_bits(2.0f64.to_bits());
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits(5.5f64.to_bits());
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.fpu().quotient(), 2);
        assert_eq!(
            cpu.fpu().fp[1].to_f64_bits(RoundingMode::Nearest),
            1.5f64.to_bits()
        );

        bus.write_u16(0x104, 0xF200).unwrap();
        bus.write_u16(0x106, (1 << 7) | 0x25).unwrap(); // FREM FP0,FP1
        cpu.registers_mut().pc = 0x104;
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits(5.5f64.to_bits());
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.fpu().quotient(), 3);
        assert_eq!(
            cpu.fpu().fp[1].to_f64_bits(RoundingMode::Nearest),
            (-0.5f64).to_bits()
        );

        // A signaling NaN operand raises an exception.
        bus.write_u16(0x108, 0xF200).unwrap();
        bus.write_u16(0x10A, (1 << 7) | 0x22).unwrap();
        cpu.registers_mut().pc = 0x108;
        cpu.fpu_mut().fp[0] = Extended80::from_parts(false, 0x7FFF, 0x8000_0000_0000_0001);
        cpu.step(&mut bus).unwrap();
        assert!(cpu.fpu().exception_status() & exception::SNAN != 0);
    }

    #[test]
    fn memory_store_conversion_exceptions() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF210).unwrap();
        bus.write_u16(0x102, 0x7080).unwrap(); // FMOVE.W FP1,(A0)
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.registers_mut().a[0] = 0x200;
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits(2.5f64.to_bits());
        cpu.step(&mut bus).unwrap();
        assert_eq!(bus.read_u16(0x200).unwrap(), 2);
        assert!(cpu.fpu().exception_status() & exception::INEXACT != 0);

        cpu.fpu_mut().fpsr = 0;
        bus.write_u16(0x104, 0xF210).unwrap();
        bus.write_u16(0x106, 0x7880).unwrap(); // FMOVE.B FP1,(A0)
        cpu.registers_mut().pc = 0x104;
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits(1000.0f64.to_bits());
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.fpu().exception_status(), exception::OPERR);
        assert_eq!(bus.read_u8(0x200).unwrap(), 127);

        cpu.fpu_mut().fpsr = 0;
        bus.write_u16(0x108, 0xF210).unwrap();
        bus.write_u16(0x10A, 0x6480).unwrap(); // FMOVE.S FP1,(A0)
        cpu.registers_mut().pc = 0x108;
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits(2f64.powi(-150).to_bits());
        cpu.step(&mut bus).unwrap();
        assert!(cpu.fpu().exception_status() & exception::UNDERFLOW != 0);
    }

    #[test]
    fn precision_forced_variants() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        bus.write_u16(0x102, (1 << 10) | (2 << 7) | 0x62).unwrap(); // FSADD
        let mut cpu = cpu_with(FpuVariant::Mc68040);
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits(1.5f64.to_bits());
        cpu.fpu_mut().fp[2] = Extended80::from_f64_bits(2.0f64.to_bits());
        cpu.step(&mut bus).unwrap();
        assert_eq!(
            cpu.fpu().fp[2].to_f64_bits(RoundingMode::Nearest),
            3.5f64.to_bits()
        );

        bus.write_u16(0x104, 0xF200).unwrap();
        bus.write_u16(0x106, (1 << 10) | (2 << 7) | 0x41).unwrap(); // FSSQRT
        cpu.registers_mut().pc = 0x104;
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits(4.0f64.to_bits());
        cpu.step(&mut bus).unwrap();
        assert_eq!(
            cpu.fpu().fp[2].to_f64_bits(RoundingMode::Nearest),
            2.0f64.to_bits()
        );

        bus.write_u16(0x108, 0xF200).unwrap();
        bus.write_u16(0x10A, (1 << 10) | (2 << 7) | 0x58).unwrap(); // FSABS
        cpu.registers_mut().pc = 0x108;
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits((-2.0f64).to_bits());
        cpu.step(&mut bus).unwrap();
        assert!(!cpu.fpu().fp[2].sign);
    }

    #[test]
    fn bsun_is_set_and_can_trap() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF240).unwrap(); // FScc D0
        bus.write_u16(0x102, 0x10).unwrap(); // SF: signaling false
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.fpu_mut().set_condition_codes(condition::NAN);
        cpu.step(&mut bus).unwrap();
        assert!(cpu.fpu().exception_status() & exception::BSUN != 0);

        bus.write_u16(0x104, 0xF240).unwrap();
        bus.write_u16(0x106, 0x10).unwrap();
        bus.write_u32(0xC0, 0x0000_3000).unwrap();
        cpu.registers_mut().pc = 0x104;
        cpu.fpu_mut().fpcr = 0x8000; // BSUN trap enabled
        assert_eq!(cpu.fpu().fpiar, 0);
        let info = cpu.step(&mut bus).unwrap();
        assert_eq!(info.pc_after, 0x3000);
        assert_eq!(cpu.fpu().fpiar, 0x104);
    }

    #[test]
    fn a_conditional_instruction_is_not_recorded_unless_it_traps() {
        for words in [[0xF280u16, 0x0010], [0xF240, 0x0001], [0xF27C, 0x0000]] {
            let (cpu, _) = step_fpu(&words, |cpu, _| {
                cpu.fpu_mut().fpcr = 0xFF00;
                cpu.fpu_mut().fpiar = 0xABCD;
            });
            assert_eq!(cpu.fpu().fpiar, 0xABCD, "{words:04X?}");
        }
    }

    #[test]
    fn exception_status_clears_between_instructions() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        bus.write_u16(0x102, (1 << 7) | 0x22).unwrap();
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        let infinity = Extended80::from_parts(false, 0x7FFF, 0x8000_0000_0000_0000);
        let negative = Extended80::from_parts(true, 0x7FFF, 0x8000_0000_0000_0000);
        cpu.fpu_mut().fp[0] = infinity;
        cpu.fpu_mut().fp[1] = negative;
        cpu.step(&mut bus).unwrap();
        assert_ne!(cpu.fpu().exception_status(), 0);
        assert_ne!(cpu.fpu().accrued_exception(), 0);

        bus.write_u16(0x104, 0xF200).unwrap();
        bus.write_u16(0x106, (1 << 7) | 0x22).unwrap();
        cpu.registers_mut().pc = 0x104;
        cpu.fpu_mut().fp[0] = Extended80::from_f64_bits(1.0f64.to_bits());
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits(2.0f64.to_bits());
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.fpu().exception_status(), 0);
        assert_ne!(cpu.fpu().accrued_exception(), 0);
    }

    #[test]
    fn fpu_trap_uses_format_zero_on_68020() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        bus.write_u16(0x102, (1 << 7) | 0x22).unwrap();
        bus.write_u16(0x104, 0xF280).unwrap(); // FNOP takes the pending trap
        bus.write_u16(0x106, 0x0000).unwrap();
        bus.write_u32(0xD0, 0x0000_3000).unwrap();
        let mut cpu = Cpu::new(CpuConfig {
            variant: CpuVariant::Mc68020,
            fpu: FpuVariant::Mc68881,
            prefetch_model: PrefetchModel::Fast,
        });
        cpu.registers_mut().pc = 0x100;
        cpu.registers_mut().a[7] = 0x800;
        cpu.fpu_mut().fpcr = 0x2000; // operand-error trap enabled
        cpu.fpu_mut().fp[0] = Extended80::from_parts(false, 0x7FFF, 0x8000_0000_0000_0000);
        cpu.fpu_mut().fp[1] = Extended80::from_parts(true, 0x7FFF, 0x8000_0000_0000_0000);
        let info = cpu.step(&mut bus).unwrap();
        assert_eq!(info.pc_after, 0x104);
        let info = cpu.step(&mut bus).unwrap();
        assert_eq!(info.pc_after, 0x3000);
        assert_eq!(cpu.registers().a[7], 0x7F8);
        assert_eq!(bus.read_u16(0x7FE).unwrap(), 0x00D0); // format 0, vector 52
        assert_eq!(bus.read_u32(0x7FA).unwrap(), 0x104);
    }

    #[test]
    fn fcmp_orders_signed_infinities() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        bus.write_u16(0x102, (1 << 10) | (2 << 7) | 0x38).unwrap(); // FCMP FP1,FP2
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        let infinity = Extended80::from_parts(false, 0x7FFF, 0x8000_0000_0000_0000);
        let negative = Extended80::from_parts(true, 0x7FFF, 0x8000_0000_0000_0000);
        let one = Extended80::from_f64_bits(1.0f64.to_bits());

        cpu.fpu_mut().fp[1] = one;
        cpu.fpu_mut().fp[2] = negative;
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.fpu().condition_codes(), condition::N);

        bus.write_u16(0x104, 0xF200).unwrap();
        bus.write_u16(0x106, (1 << 10) | (2 << 7) | 0x38).unwrap();
        cpu.registers_mut().pc = 0x104;
        cpu.fpu_mut().fp[1] = one;
        cpu.fpu_mut().fp[2] = infinity;
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.fpu().condition_codes(), 0);

        bus.write_u16(0x108, 0xF200).unwrap();
        bus.write_u16(0x10A, (1 << 10) | (2 << 7) | 0x38).unwrap();
        cpu.registers_mut().pc = 0x108;
        cpu.fpu_mut().fp[1] = negative;
        cpu.fpu_mut().fp[2] = negative;
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.fpu().condition_codes(), condition::N | condition::Z);
    }

    #[test]
    fn monadic_domain_error_sets_operr() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        bus.write_u16(0x102, (1 << 10) | (2 << 7) | 0x14).unwrap(); // FLOGN FP1,FP2
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits((-1.0f64).to_bits());
        cpu.step(&mut bus).unwrap();
        assert!(cpu.fpu().exception_status() & exception::OPERR != 0);
    }

    #[test]
    fn fmove_register_rounds_to_precision() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        bus.write_u16(0x102, (1 << 10) | (2 << 7)).unwrap(); // FMOVE FP1,FP2
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.fpu_mut().fpcr = 0x0040; // single precision
        let value = Extended80::from_f64_bits((1.0f64 + 2f64.powi(-30)).to_bits());
        cpu.fpu_mut().fp[1] = value;
        cpu.step(&mut bus).unwrap();
        assert_eq!(
            cpu.fpu().fp[2].to_f32_bits(RoundingMode::Nearest),
            value.to_f32_bits(RoundingMode::Nearest)
        );
        assert!(cpu.fpu().exception_status() & exception::INEXACT != 0);
    }

    #[test]
    fn denormal_operand_is_supported() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        bus.write_u16(0x102, (1 << 7) | 0x22).unwrap();
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.fpu_mut().fp[0] = Extended80::from_parts(false, 0, 1);
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits(1.0f64.to_bits());
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.fpu().exception_status() & exception::OPERR, 0);
    }

    #[test]
    fn fmove_rejects_pc_relative_destination() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF23A).unwrap(); // FMOVE.X FP1,(d16,PC)
        bus.write_u16(0x102, 0x6880).unwrap();
        bus.write_u32(0x2C, 0x0000_3000).unwrap(); // F-line vector
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        let info = cpu.step(&mut bus).unwrap();
        assert_eq!(info.pc_after, 0x3000);
    }

    fn read_extended(bus: &mut FlatBus, address: u32) -> Extended80 {
        let mut bytes = [0u8; 12];
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte = bus.read_u8(address + index as u32).unwrap();
        }
        Extended80::from_memory(bytes)
    }

    #[test]
    fn fmovem_predecrement_reverses_order() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF220).unwrap(); // FMOVEM FP0/FP1,-(A0)
        bus.write_u16(0x102, 0xE003).unwrap(); // static list, FP0|FP1
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.registers_mut().a[0] = 0x400;
        cpu.fpu_mut().fp[0] = Extended80::from_f64_bits(1.0f64.to_bits());
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits(2.0f64.to_bits());
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().a[0], 0x400 - 24);
        assert_eq!(read_extended(&mut bus, 0x400 - 12), cpu.fpu().fp[1]);
        assert_eq!(read_extended(&mut bus, 0x400 - 24), cpu.fpu().fp[0]);
    }

    #[test]
    fn fmovem_dynamic_list() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF210).unwrap(); // FMOVEM FP-list,(A0)
        bus.write_u16(0x102, 0xF810).unwrap(); // dynamic list from D1, non-predec
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.registers_mut().a[0] = 0x500;
        cpu.registers_mut().d[1] = 0x80; // FP0 only
        cpu.fpu_mut().fp[0] = Extended80::from_f64_bits(3.5f64.to_bits());
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().a[0], 0x500);
        assert_eq!(read_extended(&mut bus, 0x500), cpu.fpu().fp[0]);
    }

    #[test]
    fn rounding_raises_inexact() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        bus.write_u16(0x102, (1 << 10) | (2 << 7) | 0x22).unwrap(); // FADD FP1,FP2
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.fpu_mut().fpcr = 0x0040; // single precision
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits(2f64.powi(-30).to_bits());
        cpu.fpu_mut().fp[2] = Extended80::from_f64_bits(1.0f64.to_bits());
        cpu.step(&mut bus).unwrap();
        assert!(cpu.fpu().exception_status() & exception::INEXACT != 0);
    }

    #[test]
    fn monadic_rounding_raises_inexact() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        bus.write_u16(0x102, (1 << 10) | (2 << 7) | 0x14).unwrap(); // FLOGN FP1,FP2
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.fpu_mut().fpcr = 0x0040; // single precision
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits(2.0f64.to_bits());
        cpu.step(&mut bus).unwrap();
        assert!(cpu.fpu().exception_status() & exception::INEXACT != 0);
    }

    #[test]
    fn fadd_memory_source() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF210).unwrap(); // FADD.X (A0),FP1
        bus.write_u16(0x102, 0x48A2).unwrap();
        let operand = Extended80::from_f64_bits(2.0f64.to_bits());
        for (index, byte) in operand.to_memory().into_iter().enumerate() {
            bus.write_u8(0x200 + index as u32, byte).unwrap();
        }
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.registers_mut().a[0] = 0x200;
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits(1.0f64.to_bits());
        cpu.step(&mut bus).unwrap();
        assert_eq!(
            cpu.fpu().fp[1].to_f64_bits(RoundingMode::Nearest),
            3.0f64.to_bits()
        );
    }

    #[test]
    fn flogn_memory_source() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF210).unwrap(); // FLOGN.X (A0),FP1
        bus.write_u16(0x102, 0x4894).unwrap();
        let operand = Extended80::from_f64_bits(2.0f64.to_bits());
        for (index, byte) in operand.to_memory().into_iter().enumerate() {
            bus.write_u8(0x200 + index as u32, byte).unwrap();
        }
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.registers_mut().a[0] = 0x200;
        cpu.step(&mut bus).unwrap();
        let value = f64::from_bits(cpu.fpu().fp[1].to_f64_bits(RoundingMode::Nearest));
        assert!((value - 2.0f64.ln()).abs() < 1e-14, "value = {value}");
    }

    #[test]
    fn fsincos_memory_source() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF210).unwrap(); // FSINCOS.X (A0),FP1:FP2
        bus.write_u16(0x102, 0x48B2).unwrap();
        let operand = Extended80::from_f64_bits(0.5f64.to_bits());
        for (index, byte) in operand.to_memory().into_iter().enumerate() {
            bus.write_u8(0x200 + index as u32, byte).unwrap();
        }
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.registers_mut().a[0] = 0x200;
        cpu.step(&mut bus).unwrap();
        let sine = f64::from_bits(cpu.fpu().fp[1].to_f64_bits(RoundingMode::Nearest));
        let cosine = f64::from_bits(cpu.fpu().fp[2].to_f64_bits(RoundingMode::Nearest));
        assert!((sine - 0.5f64.sin()).abs() < 1e-15);
        assert!((cosine - 0.5f64.cos()).abs() < 1e-15);
    }

    #[test]
    fn fmod_memory_source() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF210).unwrap(); // FMOD.X (A0),FP1
        bus.write_u16(0x102, 0x48A1).unwrap();
        let operand = Extended80::from_f64_bits(2.0f64.to_bits());
        for (index, byte) in operand.to_memory().into_iter().enumerate() {
            bus.write_u8(0x200 + index as u32, byte).unwrap();
        }
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.registers_mut().a[0] = 0x200;
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits(5.5f64.to_bits());
        cpu.step(&mut bus).unwrap();
        assert_eq!(
            cpu.fpu().fp[1].to_f64_bits(RoundingMode::Nearest),
            1.5f64.to_bits()
        );
        assert_eq!(cpu.fpu().quotient(), 2);
    }

    #[test]
    fn fsadd_memory_source() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF210).unwrap(); // FSADD.X (A0),FP1
        bus.write_u16(0x102, 0x48E2).unwrap();
        let operand = Extended80::from_f64_bits(2.0f64.to_bits());
        for (index, byte) in operand.to_memory().into_iter().enumerate() {
            bus.write_u8(0x200 + index as u32, byte).unwrap();
        }
        let mut cpu = cpu_with(FpuVariant::Mc68040);
        cpu.registers_mut().a[0] = 0x200;
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits(1.0f64.to_bits());
        cpu.step(&mut bus).unwrap();
        assert_eq!(
            cpu.fpu().fp[1].to_f64_bits(RoundingMode::Nearest),
            3.0f64.to_bits()
        );
    }

    #[test]
    fn fmovecr_rom_table_and_rounding() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        bus.write_u16(0x102, 0x5CBF).unwrap(); // 10^4096 -> FP1
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.fpu().fp[1].exponent, 0x7525);

        cpu.fpu_mut().fpcr = 0x0010; // round toward zero
        bus.write_u16(0x104, 0xF200).unwrap();
        bus.write_u16(0x106, 0x5C80).unwrap(); // pi -> FP1
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.fpu().fp[1].mantissa, 0xC90F_DAA2_2168_C234);
        assert!(cpu.fpu().exception_status() & exception::INEXACT != 0);
    }

    #[test]
    fn unnormalized_operands_are_normalized_silently() {
        // 0.5 with its leading one a place too low, and a zero with an exponent.
        let half = Extended80::from_parts(false, 16383, 0x4000_0000_0000_0000);
        let zero = Extended80::from_parts(true, 16383, 0);
        for (command, expected) in [(0x00, 0.5), (0x22, 1.5), (0x38, 1.0)] {
            let (cpu, _) = step_fpu(&[0xF200, 1 << 7 | command], |cpu, _| {
                cpu.fpu_mut().fp[0] = half;
                cpu.fpu_mut().fp[1] = real(1.0);
            });
            assert_eq!(cpu.fpu().exception_status(), 0, "{command:02X}");
            assert_eq!(cpu.fpu().fp[1], real(expected), "{command:02X}");
        }
        // FMOVE.X (A0),FP1
        for (value, expected) in [(half, real(0.5)), (zero, real(-0.0))] {
            let (cpu, _) = step_fpu(&[0xF210, 0x4880], |cpu, bus| {
                cpu.registers_mut().a[0] = 0x300;
                for (index, byte) in value.to_memory().into_iter().enumerate() {
                    bus.write_u8(0x300 + index as u32, byte).unwrap();
                }
            });
            assert_eq!(cpu.fpu().fp[1], expected);
        }
    }

    #[test]
    fn fmove_to_register_rounds_to_precision() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF210).unwrap(); // FMOVE.X (A0),FP1
        bus.write_u16(0x102, 0x4880).unwrap();
        let operand = Extended80::from_f64_bits((1.0f64 + 2f64.powi(-30)).to_bits());
        for (index, byte) in operand.to_memory().into_iter().enumerate() {
            bus.write_u8(0x200 + index as u32, byte).unwrap();
        }
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.fpu_mut().fpcr = 0x0040; // single precision
        cpu.registers_mut().a[0] = 0x200;
        cpu.step(&mut bus).unwrap();
        assert_eq!(
            cpu.fpu().fp[1].to_f32_bits(RoundingMode::Nearest),
            operand.to_f32_bits(RoundingMode::Nearest)
        );
        assert!(cpu.fpu().exception_status() & exception::INEXACT != 0);
    }

    #[test]
    fn fmovecr_undocumented_constants_load() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        bus.write_u16(0x102, 0x5C81).unwrap(); // constant $01 -> FP1
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.fpu().fp[1].exponent, 0x4001);
    }

    #[test]
    fn memory_source_exception_traps() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF210).unwrap();
        bus.write_u16(0x102, 0x4894).unwrap(); // FLOGN.X (A0),FP1
        bus.write_u16(0x104, 0xF280).unwrap(); // FNOP takes the pending trap
        bus.write_u16(0x106, 0x0000).unwrap();
        let operand = Extended80::from_f64_bits((-1.0f64).to_bits());
        for (index, byte) in operand.to_memory().into_iter().enumerate() {
            bus.write_u8(0x200 + index as u32, byte).unwrap();
        }
        bus.write_u32(0xD0, 0x0000_3000).unwrap();
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.registers_mut().a[0] = 0x200;
        cpu.fpu_mut().fpcr = 0x2000; // operand-error trap enabled
        let info = cpu.step(&mut bus).unwrap();
        assert_eq!(info.pc_after, 0x104);
        let info = cpu.step(&mut bus).unwrap();
        assert_eq!(info.pc_after, 0x3000);
    }

    #[test]
    fn fpu_68040_leaves_transcendentals_to_the_handler() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        bus.write_u16(0x102, (1 << 10) | (2 << 7) | 0x0E).unwrap(); // FSIN
        bus.write_u32(0x2C, 0x0000_3000).unwrap();
        let mut cpu = Cpu::new(CpuConfig {
            variant: CpuVariant::Mc68000,
            fpu: FpuVariant::Mc68040,
            prefetch_model: PrefetchModel::Fast,
        });
        cpu.registers_mut().pc = 0x100;
        cpu.registers_mut().a[7] = 0x800;
        let info = cpu.step(&mut bus).unwrap();
        assert_eq!(info.pc_after, 0x3000);
        // Software resumes at the next instruction and finds this one in FPIAR.
        assert_eq!(bus.read_u32(0x7FC).unwrap(), 0x104);
        assert_eq!(cpu.fpu().fpiar, 0x100);
    }

    #[test]
    fn enabling_an_exception_already_recorded_does_not_trap() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        bus.write_u16(0x102, (1 << 7) | 0x22).unwrap(); // FADD FP0,FP1
        bus.write_u16(0x104, 0x203C).unwrap(); // MOVE.L #$2000,D0
        bus.write_u16(0x106, 0x0000).unwrap();
        bus.write_u16(0x108, 0x2000).unwrap();
        bus.write_u16(0x10A, 0xF200).unwrap();
        bus.write_u16(0x10C, 0x9000).unwrap(); // FMOVE.L D0,FPCR
        bus.write_u16(0x10E, 0xF280).unwrap(); // FNOP
        bus.write_u16(0x110, 0x0000).unwrap();
        bus.write_u32(0x2C, 0x0000_3000).unwrap();
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        let infinity = Extended80::from_parts(false, 0x7FFF, 0x8000_0000_0000_0000);
        let negative = Extended80::from_parts(true, 0x7FFF, 0x8000_0000_0000_0000);
        cpu.fpu_mut().fp[0] = infinity;
        cpu.fpu_mut().fp[1] = negative;

        let info = cpu.step(&mut bus).unwrap(); // FADD, trap disabled
        assert_eq!(info.pc_after, 0x104);
        let info = cpu.step(&mut bus).unwrap(); // MOVE.L
        assert_eq!(info.pc_after, 0x10A);
        // FMOVE to FPCR cannot raise an exception (M68000PRM 1.2.4).
        let info = cpu.step(&mut bus).unwrap();
        assert_eq!(info.pc_after, 0x10E);
        let info = cpu.step(&mut bus).unwrap(); // FNOP
        assert_eq!(info.pc_after, 0x112);
    }

    #[test]
    fn frestore_unknown_format_is_format_error() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF350).unwrap(); // FRESTORE (A0)
        bus.write_u32(0x300, 0x1234_0000).unwrap();
        bus.write_u32(0x38, 0x0000_3000).unwrap(); // format-error vector
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.registers_mut().a[0] = 0x300;
        let info = cpu.step(&mut bus).unwrap();
        assert_eq!(info.pc_after, 0x3000);
    }

    #[test]
    fn fsincos_same_destination_keeps_sine() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF200).unwrap();
        // source FP1, sine FP2, cosine FP2
        bus.write_u16(0x102, (1 << 10) | (2 << 7) | 0x30 | 2)
            .unwrap();
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.fpu_mut().fp[1] = Extended80::from_f64_bits(0.5f64.to_bits());
        cpu.step(&mut bus).unwrap();
        let value = f64::from_bits(cpu.fpu().fp[2].to_f64_bits(RoundingMode::Nearest));
        assert!((value - 0.5f64.sin()).abs() < 1e-15);
    }

    #[test]
    fn fsave_adjusts_the_pointer() {
        let mut bus = FlatBus::new();
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.fpu_mut().fp[0] = Extended80::from_f64_bits(1.5f64.to_bits());
        cpu.registers_mut().a[0] = 0x400;
        bus.write_u16(0x100, 0xF320).unwrap(); // FSAVE -(A0)
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().a[0], 0x400 - 28);
        assert_eq!(bus.read_u32(0x400 - 28).unwrap(), 0x1F18_0000);

        bus.write_u16(0x102, 0xF358).unwrap(); // FRESTORE (A0)+
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().a[0], 0x400);
    }

    #[test]
    fn frestore_advances_postincrement() {
        let mut bus = FlatBus::new();
        bus.write_u32(0x500, 0x1F18_0000).unwrap(); // idle frame
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.registers_mut().a[0] = 0x500;
        bus.write_u16(0x100, 0xF358).unwrap(); // FRESTORE (A0)+
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().a[0], 0x500 + 28);
    }

    #[test]
    fn fbcc_long_is_68020_only() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF2CF).unwrap(); // FBcc.L T
        bus.write_u32(0x102, 4).unwrap();
        bus.write_u32(0x2C, 0x0000_3000).unwrap();
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        let info = cpu.step(&mut bus).unwrap();
        assert_eq!(info.pc_after, 0x3000); // F-line exception on the 68000
    }

    #[test]
    fn fmovem_control_predecrement_order() {
        use crate::bus::Bus;
        let mut bus = FlatBus::new();
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        cpu.fpu_mut().fpcr = 0x11;
        cpu.fpu_mut().fpsr = 0x22;
        cpu.fpu_mut().fpiar = 0x33;
        cpu.registers_mut().a[0] = 0x400;
        bus.write_u16(0x100, 0xF220).unwrap(); // FMOVEM CR,-(A0)
        bus.write_u16(0x102, 0xBC00).unwrap();
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().a[0], 0x400 - 12);
        assert_eq!(bus.read_u32(0x400 - 12).unwrap(), 0x11);
        assert_eq!(bus.read_u32(0x400 - 8).unwrap(), 0x22);
        assert_eq!(bus.read_u32(0x400 - 4).unwrap(), 0x33);
    }

    #[test]
    fn a_null_frame_is_known_by_its_version() {
        let (cpu, _) = step_fpu(&[0xF358], |cpu, bus| {
            cpu.fpu_mut().fpcr = 0x10;
            cpu.registers_mut().a[0] = 0x300;
            bus.write_u32(0x300, 0x0018_0001).unwrap(); // FRESTORE (A0)+
        });
        assert_eq!(cpu.fpu().fpcr, 0);
        assert_eq!(cpu.registers().a[0], 0x304);
    }

    #[test]
    fn fsave_goes_down_and_frestore_up() {
        // FSAVE (A0)+ and FRESTORE -(A0) are not instructions.
        for opcode in [0xF318, 0xF360] {
            let (cpu, _) = step_fpu(&[opcode], |cpu, bus| {
                cpu.registers_mut().a[0] = 0x400;
                bus.write_u32(0x2C, 0x3000).unwrap(); // F-line
            });
            assert_eq!(cpu.registers().pc, 0x3000, "{opcode:04X}");
            assert_eq!(cpu.registers().a[0], 0x400, "{opcode:04X}");
        }
    }

    /// A CPU whose FADD at $100 has left an operand error pending, with SP at
    /// $800, vector 52 at $3000 and `words` from $104.
    fn pending_operand_error(words: &[u16]) -> (Cpu, FlatBus) {
        let (mut cpu, mut bus) = step_fpu(&[0xF200, 0x00A2], |cpu, bus| {
            cpu.fpu_mut().fpcr = 0x2000;
            (cpu.fpu_mut().fp[0], cpu.fpu_mut().fp[1]) = (INFINITY, NEGATIVE_INFINITY);
            bus.write_u32(4 * 52, 0x3000).unwrap();
        });
        for (address, word) in (0x104..).step_by(2).zip(words) {
            bus.write_u16(address, *word).unwrap();
        }
        cpu.registers_mut().a[7] = 0x800;
        (cpu, bus)
    }

    #[test]
    fn fsave_and_frestore_carry_a_pending_exception() {
        // FSAVE -(SP); FNOP; FRESTORE (SP)+; FNOP
        let (mut cpu, mut bus) = pending_operand_error(&[0xF327, 0xF280, 0, 0xF35F, 0xF280, 0]);
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().pc, 0x106, "FSAVE runs rather than trapping");
        assert_eq!(bus.read_u32(0x7E4).unwrap(), 0x1F18_0000);
        assert_eq!(bus.read_u32(0x7FC).unwrap() & 1 << 27, 0, "pending");
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().pc, 0x10A, "the FPU is idle after FSAVE");
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().pc, 0x10C);
        assert_eq!(cpu.registers().a[7], 0x800);
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().pc, 0x3000, "the trap comes back");
    }

    #[test]
    fn a_handler_that_sets_bit_27_is_not_entered_again() {
        // The handler in Apple technical note HW 22
        let (mut cpu, mut bus) = pending_operand_error(&[0xF280, 0, 0xF280, 0]);
        for (address, word) in (0x3000u32..).step_by(2).zip([
            0xF327u16, // FSAVE -(SP)
            0x1017, 0x670C, // MOVE.B (SP),D0; BEQ Null
            0x4280, 0x102F, 1, // CLR.L D0; MOVE.B 1(SP),D0
            0x08F7, 3, 0x0000, // BSET #3,(SP,D0.W)
            0xF35F, 0x4E73, // Null FRESTORE (SP)+; RTE
        ]) {
            bus.write_u16(address, word).unwrap();
        }
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().pc, 0x3000);
        for _ in 0..8 {
            cpu.step(&mut bus).unwrap();
        }
        assert_eq!(cpu.registers().pc, 0x104, "back at the FNOP");
        cpu.step(&mut bus).unwrap();
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().pc, 0x10C, "no second trap");
    }

    #[test]
    fn clearing_bit_27_raises_the_exceptions_in_fpsr() {
        // SANE raises exceptions this way: FSAVE -(SP), set FPSR, clear the
        // bit, FRESTORE (SP)+; the next instruction traps.
        let (mut cpu, mut bus) = step_fpu(&[0xF327, 0xF35F, 0xF280, 0], |cpu, bus| {
            cpu.registers_mut().a[7] = 0x800;
            cpu.fpu_mut().fp[0] = real(1.0);
            cpu.fpu_mut().fpcr = 0x0400;
            bus.write_u32(4 * 50, 0x3000).unwrap();
        });
        let flags = bus.read_u32(0x7FC).unwrap();
        assert_eq!(flags & 1 << 27, 1 << 27, "nothing pending");
        bus.write_u32(0x7FC, flags & !(1 << 27)).unwrap();
        cpu.fpu_mut().fpsr = 0x0400;
        cpu.step(&mut bus).unwrap();
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().pc, 0x3000);
    }

    #[test]
    fn frestore_replaces_a_pending_exception() {
        // FRESTORE (A0) of a NULL, a clean IDLE and a BUSY frame; FNOP
        for (format, flags) in [(0, 0), (0x1F18_0000, 1 << 27), (0x1FB4_0000, 0)] {
            let (mut cpu, mut bus) = pending_operand_error(&[0xF350, 0xF280, 0]);
            cpu.registers_mut().a[0] = 0x300;
            bus.write_u32(0x300, format).unwrap();
            bus.write_u32(0x318, flags).unwrap();
            cpu.step(&mut bus).unwrap();
            cpu.step(&mut bus).unwrap();
            assert_eq!(cpu.registers().pc, 0x10A, "{format:08X}");
        }
    }

    #[test]
    fn a_failed_fsave_keeps_the_pending_exception() {
        let (mut cpu, mut bus) = pending_operand_error(&[0xF300]); // FSAVE D0
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.pending_fpu_trap, Some(52));
    }

    #[test]
    fn conditional_predicates() {
        use crate::fpu::registers::condition;
        assert!(fp_condition(0x08, condition::NAN));
        assert!(fp_condition(0x18, condition::NAN));
        assert!(!fp_condition(0x07, condition::NAN));
        assert!(!fp_condition(0x17, condition::NAN));
        assert!(fp_condition(0x01, condition::Z));
        assert!(fp_condition(0x11, condition::Z));
        assert!(fp_condition(0x02, 0));
        assert!(!fp_condition(0x02, condition::N));
        assert!(!fp_condition(0x02, condition::Z));
    }

    /// Step `words` at $100 on a 68000 with a 68881, after `setup`.
    fn step_fpu(words: &[u16], setup: impl FnOnce(&mut Cpu, &mut FlatBus)) -> (Cpu, FlatBus) {
        let mut bus = FlatBus::new();
        for (word, address) in words.iter().zip((0x100u32..).step_by(2)) {
            bus.write_u16(address, *word).unwrap();
        }
        let mut cpu = cpu_with(FpuVariant::Mc68881);
        setup(&mut cpu, &mut bus);
        cpu.step(&mut bus).unwrap();
        (cpu, bus)
    }

    fn real(value: f64) -> Extended80 {
        Extended80::from_f64_bits(value.to_bits())
    }

    #[test]
    fn the_select_field_names_one_control_register_each() {
        for (select, stored) in [(0x1000, 0x11), (0x0800, 0x22), (0x0400, 0x33)] {
            // FMOVE.L FPcr,D1
            let (cpu, _) = step_fpu(&[0xF201, 0xA000 | select], |cpu, _| {
                cpu.fpu_mut().fpcr = 0x11;
                cpu.fpu_mut().fpsr = 0x22;
                cpu.fpu_mut().fpiar = 0x33;
            });
            assert_eq!(cpu.registers().d[1], stored, "{select:04X}");
            // FMOVE.L #$40,FPcr
            let (cpu, _) = step_fpu(&[0xF23C, 0x8000 | select, 0, 0x40], |_, _| {});
            let registers = [cpu.fpu().fpcr, cpu.fpu().fpsr, cpu.fpu().fpiar];
            let expected = [0x1000, 0x0800, 0x0400].map(|bit| if bit == select { 0x40 } else { 0 });
            assert_eq!(registers, expected, "{select:04X}");
            assert_eq!(cpu.registers().pc, 0x108);
        }
    }

    #[test]
    fn fbcc_word_displacements_are_signed() {
        // FBT.W *-14
        let (cpu, _) = step_fpu(&[0xF28F, 0xFFF0], |_, _| {});
        assert_eq!(cpu.registers().pc, 0xF2);
    }

    #[test]
    fn fscc_reaches_absolute_addresses() {
        // FST $0300.W
        let (cpu, mut bus) = step_fpu(&[0xF278, 0x000F, 0x0300], |_, _| {});
        assert_eq!(bus.read_u16(0x300).unwrap(), 0xFF00);
        assert_eq!(cpu.registers().pc, 0x106);
        // FST $00000300.L
        let (cpu, mut bus) = step_fpu(&[0xF279, 0x000F, 0, 0x0300], |_, _| {});
        assert_eq!(bus.read_u16(0x300).unwrap(), 0xFF00);
        assert_eq!(cpu.registers().pc, 0x108);
    }

    #[test]
    fn fmovem_loads_from_pc_relative_addresses_but_never_stores_there() {
        let image = |_: &mut Cpu, bus: &mut FlatBus| {
            for (index, byte) in real(1.5).to_memory().into_iter().enumerate() {
                bus.write_u8(0x202 + index as u32, byte).unwrap();
            }
            bus.write_u32(0x2C, 0x3000).unwrap(); // F-line
        };
        // FMOVEM.X ($00FE,PC),FP0, counted from the displacement at $104
        let (cpu, _) = step_fpu(&[0xF23A, 0xD080, 0x00FE], image);
        assert_eq!(cpu.fpu().fp[0], real(1.5));
        // FMOVEM.X ($7E,PC,D1.L),FP0
        let (cpu, _) = step_fpu(&[0xF23B, 0xD080, 0x187E], |cpu, bus| {
            image(cpu, bus);
            cpu.registers_mut().d[1] = 0x80;
        });
        assert_eq!(cpu.fpu().fp[0], real(1.5));
        // FMOVEM.X FP0,($00FE,PC)
        let (cpu, _) = step_fpu(&[0xF23A, 0xF080, 0x00FE], image);
        assert_eq!(cpu.registers().pc, 0x3000);
    }

    #[test]
    fn byte_operands_move_a7_by_two_and_other_registers_by_one() {
        for (register, step) in [(7u16, 2), (3, 1)] {
            let setup = |cpu: &mut Cpu, bus: &mut FlatBus| {
                cpu.registers_mut().a[register as usize] = 0x700;
                cpu.fpu_mut().fp[0] = real(5.0);
                bus.write_u8(0x700, 9).unwrap();
                bus.write_u8(0x700 - step, 7).unwrap();
            };
            let pointer = |cpu: &Cpu| cpu.registers().a[register as usize];
            // FMOVE.B FP0,-(An)
            let (cpu, mut bus) = step_fpu(&[0xF220 | register, 0x7800], setup);
            assert_eq!(pointer(&cpu), 0x700 - step);
            assert_eq!(bus.read_u8(0x700 - step).unwrap(), 5);
            // FMOVE.B FP0,(An)+
            let (cpu, mut bus) = step_fpu(&[0xF218 | register, 0x7800], setup);
            assert_eq!(pointer(&cpu), 0x700 + step);
            assert_eq!(bus.read_u8(0x700).unwrap(), 5);
            // FMOVE.B -(An),FP0
            let (cpu, _) = step_fpu(&[0xF220 | register, 0x5800], setup);
            assert_eq!(pointer(&cpu), 0x700 - step);
            assert_eq!(cpu.fpu().fp[0], real(7.0));
            // FMOVE.B (An)+,FP0
            let (cpu, _) = step_fpu(&[0xF218 | register, 0x5800], setup);
            assert_eq!(pointer(&cpu), 0x700 + step);
            assert_eq!(cpu.fpu().fp[0], real(9.0));
        }
    }

    #[test]
    fn packed_operands_are_read_from_three_longs() {
        // FMOVE.P (A0),FP0 of +1.25E+2
        let (cpu, _) = step_fpu(&[0xF210, 0x4C00], |cpu, bus| {
            cpu.registers_mut().a[0] = 0x300;
            bus.write_u32(0x300, 0x0002_0001).unwrap();
            bus.write_u32(0x304, 0x2500_0000).unwrap();
        });
        assert_eq!(cpu.fpu().fp[0], real(125.0));
    }

    #[test]
    fn scale_and_single_operations_take_external_sources() {
        for (command, result) in [(0x26, 48.0), (0x27, 18.0), (0x24, 2.0)] {
            // FSCALE.L, FSGLMUL.L and FSGLDIV.L #3,FP1, then from D0 and (A0)
            for words in [
                [0xF23C, 0x4080 | command, 0, 3],
                [0xF200, 0x4080 | command, 0, 0],
                [0xF210, 0x4080 | command, 0, 0],
            ] {
                let (cpu, _) = step_fpu(&words, |cpu, bus| {
                    cpu.fpu_mut().fp[1] = real(6.0);
                    cpu.registers_mut().d[0] = 3;
                    cpu.registers_mut().a[0] = 0x300;
                    bus.write_u32(0x300, 3).unwrap();
                });
                assert_eq!(cpu.fpu().fp[1], real(result), "{words:04X?}");
            }
        }
    }

    const INFINITY: Extended80 = Extended80::infinity(false);
    const NEGATIVE_INFINITY: Extended80 = Extended80::infinity(true);
    const NEGATIVE_ZERO: Extended80 = Extended80::from_parts(true, 0, 0);

    #[test]
    fn enabled_exceptions_take_their_own_vectors() {
        let signaling = Extended80::from_parts(false, 0x7FFF, 1);
        let large = Extended80::from_parts(false, 0x7FFE, 0x8000_0000_0000_0000);
        let small = Extended80::from_parts(false, 1, 0x8000_0000_0000_0000);
        // FADD, FMUL or FDIV of FP0 into FP1 with every trap enabled
        for (command, source, destination, vector) in [
            (0x22, signaling, real(1.0), 54),
            (0x22, INFINITY, NEGATIVE_INFINITY, 52),
            (0x23, large, large, 53),
            (0x23, small, small, 51),
            (0x20, Extended80::ZERO, real(1.0), 50),
        ] {
            let (mut cpu, mut bus) =
                step_fpu(&[0xF200, 0x0080 | command, 0xF280, 0], |cpu, bus| {
                    cpu.fpu_mut().fpcr = 0xFF00;
                    cpu.fpu_mut().fp[0] = source;
                    cpu.fpu_mut().fp[1] = destination;
                    bus.write_u32(4 * vector, 0x3000).unwrap();
                });
            assert_eq!(cpu.registers().pc, 0x104);
            cpu.step(&mut bus).unwrap(); // FNOP
            assert_eq!(cpu.registers().pc, 0x3000, "vector {vector}");
        }
    }

    #[test]
    fn moves_that_raise_nothing_leave_fpiar_and_do_not_trap() {
        // FMOVE.L FPSR,D0; FMOVEM.X FP0,(A0); FSAVE (A0)
        for words in [[0xF200, 0xA800], [0xF210, 0xF080], [0xF310, 0]] {
            let (cpu, _) = step_fpu(&words, |cpu, _| {
                cpu.registers_mut().a[0] = 0x300;
                cpu.fpu_mut().fpcr = 0xFF00;
                cpu.fpu_mut().fpsr = 0x2080;
                cpu.fpu_mut().fpiar = 0xABCD;
            });
            assert_eq!(cpu.fpu().fpiar, 0xABCD, "{words:04X?}");
            assert_eq!(cpu.pending_fpu_trap, None, "{words:04X?}");
        }
        // FBF, with an operand error left over from an earlier instruction
        let (cpu, _) = step_fpu(&[0xF280, 0x0010], |cpu, _| {
            cpu.fpu_mut().fpcr = 0xFF00;
            cpu.fpu_mut().fpsr = 0x2080;
        });
        assert_eq!(cpu.pending_fpu_trap, None);
    }

    #[test]
    fn condition_codes_follow_the_data_type_of_the_result() {
        // M68000PRM table 3-22: N, Z, I, NAN
        let quiet = 0xC000_0000_0000_0000;
        for (value, codes) in [
            (real(1.0), 0x0),
            (real(-1.0), 0x8),
            (Extended80::ZERO, 0x4),
            (NEGATIVE_ZERO, 0xC),
            (INFINITY, 0x2),
            (NEGATIVE_INFINITY, 0xA),
            (Extended80::from_parts(false, 0x7FFF, 0), 0x2),
            (Extended80::from_parts(false, 0x7FFF, quiet), 0x1),
            (Extended80::from_parts(true, 0x7FFF, quiet), 0x9),
        ] {
            // FTST FP0 and FMOVE FP0,FP1
            for command in [0x003A, 0x0080] {
                let (cpu, _) = step_fpu(&[0xF200, command], |cpu, _| cpu.fpu_mut().fp[0] = value);
                assert_eq!(cpu.fpu().fpsr, codes << 24, "{command:04X} {value:?}");
            }
        }
    }

    #[test]
    fn fcmp_sets_the_codes_in_its_operation_table() {
        const N: u32 = 8;
        const Z: u32 = 4;
        const NZ: u32 = 12;
        let sources = [
            real(1.0),
            real(-1.0),
            Extended80::ZERO,
            NEGATIVE_ZERO,
            INFINITY,
            NEGATIVE_INFINITY,
        ];
        for (destination, row) in [
            (real(2.0), [0, 0, 0, 0, N, 0]),
            (real(1.0), [Z, 0, 0, 0, N, 0]),
            (real(-1.0), [N, Z, N, N, N, 0]),
            (real(-2.0), [N, N, N, N, N, 0]),
            (Extended80::ZERO, [N, 0, Z, Z, N, 0]),
            (NEGATIVE_ZERO, [N, 0, NZ, NZ, N, 0]),
            (INFINITY, [0, 0, 0, 0, Z, 0]),
            (NEGATIVE_INFINITY, [N, N, N, N, N, NZ]),
            (Extended80::from_parts(false, 0x7FFF, 0), [0, 0, 0, 0, Z, 0]),
        ] {
            for (source, codes) in sources.into_iter().zip(row) {
                // FCMP FP0,FP1
                let (cpu, _) = step_fpu(&[0xF200, 0x00B8], |cpu, _| {
                    cpu.fpu_mut().fp[0] = source;
                    cpu.fpu_mut().fp[1] = destination;
                });
                assert_eq!(cpu.fpu().fpsr, codes << 24, "{destination:?} {source:?}");
            }
        }
    }

    /// The EXC byte after `command` on FP0 and FP1, and FP1's new value.
    fn arithmetic(command: u16, source: Extended80, destination: Extended80) -> (u8, Extended80) {
        let (cpu, _) = step_fpu(&[0xF200, 0x0080 | command], |cpu, _| {
            cpu.fpu_mut().fp[0] = source;
            cpu.fpu_mut().fp[1] = destination;
        });
        (cpu.fpu().exception_status(), cpu.fpu().fp[1])
    }

    #[test]
    fn inexact_results_are_reported_at_extended_precision() {
        let odd = Extended80::from_parts(false, 16383, 0x8000_0000_0000_0001);
        for (command, source, destination, status) in [
            (0x22, real(2f64.powi(-100)), real(1.0), 0x02), // FADD
            (0x28, real(2f64.powi(-100)), real(1.0), 0x02), // FSUB
            (0x23, odd, odd, 0x02),                         // FMUL
            (0x20, real(3.0), real(1.0), 0x02),             // FDIV
            (0x24, real(3.0), real(1.0), 0x02),             // FSGLDIV
            (0x04, real(2.0), real(0.0), 0x02),             // FSQRT
            (0x01, real(1.5), real(0.0), 0x02),             // FINT
            (0x03, real(0.25), real(0.0), 0x02),            // FINTRZ
            (0x0E, real(1.0), real(0.0), 0x02),             // FSIN
            (0x32, real(1.0), real(0.0), 0x02),             // FSINCOS
            (0x22, real(2.0), real(1.0), 0),
            (0x23, real(2.0), real(1.5), 0),
            (0x20, real(2.0), real(1.0), 0),
            (0x20, INFINITY, real(1.0), 0), // an exact zero
            (0x22, INFINITY, real(1.0), 0), // an infinity that is no pole
            (0x04, INFINITY, real(1.0), 0),
            (0x04, real(4.0), real(0.0), 0),
            (0x01, real(3.0), real(0.0), 0),
            (0x18, real(-3.0), real(0.0), 0), // FABS
        ] {
            let (reported, _) = arithmetic(command, source, destination);
            assert_eq!(reported, status, "{command:02X} {source:?}");
        }
    }

    #[test]
    fn poles_divide_by_zero_and_domain_errors_are_operand_errors() {
        for (command, source, destination, status, result) in [
            (0x20, real(0.0), real(-1.0), 0x04, NEGATIVE_INFINITY), // FDIV
            (0x24, real(0.0), real(1.0), 0x04, INFINITY),           // FSGLDIV
            (0x14, real(0.0), real(0.0), 0x04, NEGATIVE_INFINITY),  // FLOGN
            (0x15, real(0.0), real(0.0), 0x04, NEGATIVE_INFINITY),  // FLOG10
            (0x16, real(0.0), real(0.0), 0x04, NEGATIVE_INFINITY),  // FLOG2
            (0x06, real(-1.0), real(0.0), 0x04, NEGATIVE_INFINITY), // FLOGNP1
            (0x0D, real(1.0), real(0.0), 0x04, INFINITY),           // FATANH
            (0x10, real(1e9), real(0.0), 0x12, INFINITY),           // FETOX
            (0x11, real(20000.0), real(0.0), 0x10, INFINITY),       // FTWOTOX
            (0x10, real(-1e9), real(0.0), 0x0A, Extended80::ZERO),
            (0x11, real(-20000.0), real(0.0), 0x0A, Extended80::ZERO),
            (0x26, real(20000.0), real(1.0), 0x10, INFINITY), // FSCALE
            (0x26, real(-20000.0), real(1.0), 0x0A, Extended80::ZERO),
            (0x01, real(0.25), real(0.0), 0x02, Extended80::ZERO), // FINT
        ] {
            let (reported, value) = arithmetic(command, source, destination);
            assert_eq!(reported, status, "{command:02X} {source:?}");
            assert_eq!(value, result, "{command:02X} {source:?}");
        }
        for (command, source, destination) in [
            (0x20, real(0.0), real(0.0)),
            (0x20, INFINITY, INFINITY),
            (0x14, real(-1.0), real(0.0)),
            (0x04, real(-1.0), real(0.0)),
            (0x26, INFINITY, real(1.0)),
            (0x26, INFINITY, INFINITY),
        ] {
            let (reported, value) = arithmetic(command, source, destination);
            assert_eq!(reported, 0x20, "{command:02X} {source:?}");
            assert_eq!(value, Extended80::from_parts(false, 0x7FFF, u64::MAX));
        }
    }

    #[test]
    fn the_address_field_is_ignored_without_an_outside_operand() {
        // FMOVE.X FP1,FP0 and FMOVECR #$32,FP0, with -(A3) in the address field
        for (command, expected) in [(0x0400, real(2.5)), (0x5C32, real(1.0))] {
            let setup = |cpu: &mut Cpu, _: &mut FlatBus| cpu.fpu_mut().fp[1] = real(2.5);
            let (cpu, _) = step_fpu(&[0xF223, command], setup);
            assert_eq!(cpu.fpu().fp[0], expected, "{command:04X}");
            assert_eq!(cpu.registers().a[3], 0);
        }
    }

    #[test]
    fn a_signaling_nan_becomes_quiet_wherever_it_goes() {
        let signaling = Extended80::from_parts(true, 0x7FFF, 0x9A68_09CC_D025_604F);
        let quiet = 0xDA68_09CC_D025_604F;
        // FMOVE, FINT, FINTRZ, FABS, FNEG
        for command in [0x00, 0x01, 0x03, 0x18, 0x1A] {
            let (status, value) = arithmetic(command, signaling, real(1.0));
            assert_eq!((status, value.mantissa), (0x40, quiet), "{command:02X}");
        }
        // FMOVE.X and FMOVE.L to memory
        for (command, stored) in [(0x6800, 0x304), (0x6000, 0x300)] {
            let (cpu, mut bus) = step_fpu(&[0xF210, command], |cpu, _| {
                cpu.registers_mut().a[0] = 0x300;
                cpu.fpu_mut().fp[0] = signaling;
            });
            assert_eq!(cpu.fpu().exception_status(), 0x40, "{command:04X}");
            assert_eq!(bus.read_u32(stored).unwrap(), 0xDA68_09CC);
        }
    }

    #[test]
    fn storing_a_denormal_reports_underflow() {
        let denormal = Extended80::from_parts(false, 0, 0x0123_4567_89AB_CDEF);
        let (cpu, mut bus) = step_fpu(&[0xF210, 0x6800], |cpu, _| {
            cpu.registers_mut().a[0] = 0x300;
            cpu.fpu_mut().fp[0] = denormal;
        });
        assert_eq!(bus.read_u32(0x304).unwrap(), 0x0123_4567);
        assert_eq!(cpu.fpu().exception_status(), 0x08);
    }

    #[test]
    fn an_enabled_exception_leaves_the_result_to_the_handler() {
        let signaling = Extended80::from_parts(false, 0x7FFF, 0x8000_0000_0000_0001);
        for (command, source, enabled, kept) in [
            (0x20, real(0.0), 0x0400, true),  // FDIV by zero, DZ
            (0x20, real(0.0), 0x2000, false), // with another one enabled
            (0x04, real(-1.0), 0x2000, true), // FSQRT, OPERR
            (0x22, signaling, 0x4000, true),  // FADD, SNAN
            (0x22, real(0.1), 0x0200, false), // FADD, INEX2
            (0x30, INFINITY, 0x2000, true),   // FSINCOS, OPERR
        ] {
            let (cpu, _) = step_fpu(&[0xF200, 0x0080 | command], |cpu, _| {
                cpu.fpu_mut().fpcr = enabled;
                cpu.fpu_mut().fp[0] = source;
                cpu.fpu_mut().fp[1] = real(3.5);
            });
            let name = (command, enabled);
            assert_eq!(cpu.fpu().fp[1] == real(3.5), kept, "{name:04X?}");
            assert!(command != 0x30 || cpu.fpu().fp[0] == source);
        }
    }

    #[test]
    fn an_enabled_exception_in_a_store_is_taken_at_once() {
        // FMOVE.L FP0,(A0)+ and FMOVE.L FP0,D1 of infinity
        for (opcode, operand) in [(0xF218, 0x300), (0xF201, 0)] {
            let (cpu, mut bus) = step_fpu(&[opcode, 0x6000], |cpu, bus| {
                bus.write_u32(0xD0, 0x3000).unwrap();
                cpu.config.variant = CpuVariant::Mc68020;
                cpu.registers_mut().a[0] = 0x300;
                cpu.fpu_mut().fpcr = 0x2000;
                cpu.fpu_mut().fp[0] = INFINITY;
            });
            assert_eq!(cpu.registers().pc, 0x3000);
            assert_eq!(cpu.pending_fpu_trap, None);
            let stored = [bus.read_u32(0x300).unwrap(), cpu.registers().d[1]];
            assert_eq!(stored[usize::from(operand == 0)], 0x7FFF_FFFF);
            assert_eq!(cpu.registers().a[0], 0x300 + operand / 0xC0);
            let sp = cpu.registers().a[7];
            let frame: [u32; 5] = std::array::from_fn(|i| bus.read_u32(sp + 4 * i as u32).unwrap());
            assert_eq!(frame[0] & 0xFFFF, 0);
            assert_eq!(frame[1..], [0x0104_90D0, 0x100, 0, operand]);
        }
    }

    #[test]
    fn a_remainder_that_is_a_nan_has_no_quotient() {
        let nan = Extended80::from_parts(true, 0x7FFF, u64::MAX);
        for (source, destination) in [
            (real(-0.0), real(5.0)),
            (real(-2.0), INFINITY),
            (nan, real(5.0)),
        ] {
            let (cpu, _) = step_fpu(&[0xF200, 0x00A1], |cpu, _| {
                cpu.fpu_mut().fpsr = 0x00FF_0000;
                (cpu.fpu_mut().fp[0], cpu.fpu_mut().fp[1]) = (source, destination);
            });
            assert_eq!(cpu.fpu().fpsr & 0x00FF_0000, 0);
        }
    }

    #[test]
    fn an_illegal_address_comes_before_privilege_and_the_predicate() {
        for words in [[0xF303, 0], [0xF343, 0]] {
            // FSAVE and FRESTORE of D3, as a user
            let (cpu, _) = step_fpu(&words, |cpu, bus| {
                cpu.registers_mut().sr = crate::cpu::sr::StatusRegister::from_bits(0);
                bus.write_u32(0x2C, 0x3000).unwrap();
            });
            assert_eq!(cpu.registers().pc, 0x3000, "{words:04X?}");
        }
        let (cpu, _) = step_fpu(&[0xF27D, 0x001D], |cpu, _| {
            cpu.fpu_mut().fpsr = 0x0100_0000;
        });
        assert_eq!(cpu.fpu().fpsr, 0x0100_0000);
    }

    #[test]
    fn a_made_infinity_has_a_clear_integer_bit() {
        let infinity = Extended80::from_parts(true, 0x7FFF, 0);
        assert_eq!(arithmetic(0x20, real(0.0), real(-1.0)).1, infinity); // FDIV
        assert_eq!(arithmetic(0x14, real(0.0), real(0.0)).1, infinity); // FLOGN
    }

    #[test]
    fn fsglmul_cuts_its_operands_to_single_first() {
        // (1 + 2^-23 + 2^-24) * 2, rounding up
        let long = Extended80::from_parts(false, 16383, 0x8000_0180_0000_0000);
        for pair in [(real(2.0), long), (long, real(2.0))] {
            let (cpu, _) = step_fpu(&[0xF200, 0x00A7], |cpu, _| {
                cpu.fpu_mut().fpcr = 0x30;
                (cpu.fpu_mut().fp[0], cpu.fpu_mut().fp[1]) = pair;
            });
            let expected = Extended80::from_parts(false, 16384, 0x8000_0100_0000_0000);
            assert_eq!(cpu.fpu().fp[1], expected);
            assert_eq!(cpu.fpu().exception_status(), 0);
        }
        let large = Extended80::from_parts(false, 0x7FFE, 0x8000_0000_0000_0000);
        assert_eq!(arithmetic(0x27, large, large), (0x10, INFINITY));
    }

    #[test]
    fn integer_stores_report_what_does_not_fit() {
        let quiet = Extended80::from_parts(false, 0x7FFF, 0xD234_5678_9ABC_DEF0);
        // Value, then the byte, word and long stored and the EXC byte of each
        let cases: [(Extended80, [(u32, u8); 3]); 13] = [
            (real(5.0), [(5, 0), (5, 0), (5, 0)]),
            (real(2.5), [(2, 2), (2, 2), (2, 2)]),
            (real(-0.25), [(0, 2), (0, 2), (0, 2)]),
            (NEGATIVE_ZERO, [(0, 0), (0, 0), (0, 0)]),
            (real(127.5), [(0x7F, 0x20), (128, 2), (128, 2)]),
            (real(-128.5), [(0x80, 2), (0xFF80, 2), (0xFFFF_FF80, 2)]),
            (real(-129.0), [(0x80, 0x20), (0xFF7F, 0), (0xFFFF_FF7F, 0)]),
            (real(40000.0), [(0x7F, 0x20), (0x7FFF, 0x20), (40000, 0)]),
            (
                real(2147483647.0),
                [(0x7F, 0x20), (0x7FFF, 0x20), (0x7FFF_FFFF, 0)],
            ),
            (
                real(2147483648.0),
                [(0x7F, 0x20), (0x7FFF, 0x20), (0x7FFF_FFFF, 0x20)],
            ),
            (
                real(-2147483648.0),
                [(0x80, 0x20), (0x8000, 0x20), (0x8000_0000, 0)],
            ),
            (
                NEGATIVE_INFINITY,
                [(0x80, 0x20), (0x8000, 0x20), (0x8000_0000, 0x20)],
            ),
            (quiet, [(0xD2, 0x20), (0xD234, 0x20), (0xD234_5678, 0x20)]),
        ];
        for (value, stores) in cases {
            for ((format, bits), (stored, status)) in
                [(6, 8), (4, 16), (0, 32)].into_iter().zip(stores)
            {
                let setup = |cpu: &mut Cpu, _: &mut FlatBus| {
                    cpu.registers_mut().a[0] = 0x300;
                    cpu.registers_mut().d[0] = 0xAAAA_AAAA;
                    cpu.fpu_mut().fp[0] = value;
                };
                // FMOVE FP0,D0 keeps the rest of the register
                let (cpu, _) = step_fpu(&[0xF200, 0x6000 | format << 10], setup);
                let rest = if bits == 32 {
                    0
                } else {
                    0xAAAA_AAAA >> bits << bits
                };
                assert_eq!(cpu.registers().d[0], rest | stored, "{value:?} {bits}");
                assert_eq!(cpu.fpu().exception_status(), status, "{value:?} {bits}");
                // FMOVE FP0,(A0)
                let (cpu, mut bus) = step_fpu(&[0xF210, 0x6000 | format << 10], setup);
                assert_eq!(bus.read_u32(0x300).unwrap() >> (32 - bits), stored);
                assert_eq!(cpu.fpu().exception_status(), status, "{value:?} {bits}");
            }
        }
    }

    #[test]
    fn real_stores_report_the_same_from_registers_and_memory() {
        let nan = |mantissa| Extended80::from_parts(false, 0x7FFF, mantissa);
        let signaling = nan(0x8000_0000_0000_0001);
        for (value, stored, status) in [
            (real(1.5), 0x3FC0_0000, 0),
            (real(0.1), 0x3DCC_CCCD, 0x02),
            (real(1e300), 0x7F80_0000, 0x12),
            (real(1e-300), 0, 0x0A),
            (real(1e-40), 0x0001_16C2, 0x0A),
            (real(-f64::from(f32::from_bits(3))), 0x8000_0003, 0x08), // exact
            (real(f64::from(f32::MIN_POSITIVE)), 0x0080_0000, 0),
            (NEGATIVE_ZERO, 0x8000_0000, 0),
            (INFINITY, 0x7F80_0000, 0),
            (signaling, 0x7FC0_0000, 0x40),
            (nan(0xE5E7_A6A9_8DEB_B7A5), 0x7FE5_E7A6, 0),
            (nan(0x85E7_A6A9_8DEB_B7A5), 0x7FC5_E7A6, 0x40),
        ] {
            let setup = |cpu: &mut Cpu, _: &mut FlatBus| {
                cpu.registers_mut().a[0] = 0x300;
                cpu.fpu_mut().fp[0] = value;
            };
            let (cpu, _) = step_fpu(&[0xF200, 0x6400], setup); // FMOVE.S FP0,D0
            assert_eq!(cpu.registers().d[0], stored, "{value:?}");
            assert_eq!(cpu.fpu().exception_status(), status, "{value:?}");
            let (cpu, mut bus) = step_fpu(&[0xF210, 0x6400], setup); // ,(A0)
            assert_eq!(bus.read_u32(0x300).unwrap(), stored, "{value:?}");
            assert_eq!(cpu.fpu().exception_status(), status, "{value:?}");
        }
    }

    #[test]
    fn packed_stores_take_the_k_factor_from_the_word_or_a_register() {
        let setup = |cpu: &mut Cpu, _: &mut FlatBus| {
            cpu.registers_mut().a[0] = 0x300;
            cpu.registers_mut().d[2] = 0xFFFF_FF7D; // the low seven bits are -3
            cpu.fpu_mut().fp[0] = real(12345.678765);
        };
        // FMOVE.P FP0,(A0){#-3} and {D2}
        for command in [0x6C7D, 0x7C20] {
            let (_, mut bus) = step_fpu(&[0xF210, command], setup);
            assert_eq!(bus.read_u32(0x300).unwrap(), 0x0004_0001, "{command:04X}");
            assert_eq!(bus.read_u32(0x304).unwrap(), 0x2345_6790, "{command:04X}");
            assert_eq!(bus.read_u32(0x308).unwrap(), 0, "{command:04X}");
        }
    }

    #[test]
    fn real_stores_overflow_by_rounding_mode() {
        // RN, RZ, RM and RP of 1e3000 and its negative
        let large = Extended80::from_parts(false, 16383 + 9965, 0x8000_0000_0000_0001);
        let (infinity, most) = (0x7F80_0000, 0x7F7F_FFFF);
        let (infinity64, most64) = (0x7FF0_0000, 0x7FEF_FFFF);
        for (mode, positive, negative) in [
            (0, true, true),
            (1, false, false),
            (2, false, true),
            (3, true, false),
        ] {
            for (sign, infinite) in [(0, positive), (1 << 31, negative)] {
                let setup = |cpu: &mut Cpu, _: &mut FlatBus| {
                    cpu.registers_mut().a[0] = 0x300;
                    cpu.fpu_mut().fpcr = mode << 4;
                    cpu.fpu_mut().fp[0] =
                        Extended80::from_parts(sign != 0, large.exponent, large.mantissa);
                };
                let (cpu, mut bus) = step_fpu(&[0xF210, 0x6400], setup); // FMOVE.S FP0,(A0)
                let stored = if infinite { infinity } else { most };
                assert_eq!(bus.read_u32(0x300).unwrap(), sign | stored, "mode {mode}");
                assert_eq!(cpu.fpu().exception_status(), 0x12);
                let (cpu, mut bus) = step_fpu(&[0xF210, 0x7400], setup); // FMOVE.D FP0,(A0)
                let stored = if infinite {
                    (infinity64, 0)
                } else {
                    (most64, u32::MAX)
                };
                let words = (bus.read_u32(0x300).unwrap(), bus.read_u32(0x304).unwrap());
                assert_eq!(words, (sign | stored.0, stored.1), "mode {mode}");
                assert_eq!(cpu.fpu().exception_status(), 0x12);
            }
        }
    }

    #[test]
    fn moving_a_denormal_keeps_it_and_reports_underflow() {
        // The PRM's UNFL entries for FMOVE, FABS and FNEG
        let denormal = Extended80::from_parts(false, 0, 0x1234);
        for command in [0x00, 0x18, 0x1A] {
            let (status, value) = arithmetic(command, denormal, real(0.0));
            assert_eq!(
                (status, magnitude_of(value)),
                (0x08, denormal),
                "{command:02X}"
            );
        }
        let (cpu, _) = step_fpu(&[0xF200, 0x0080], |cpu, _| cpu.fpu_mut().fp[0] = denormal);
        assert_eq!(cpu.fpu().fpsr, 0x0800, "an exact underflow does not accrue");
        // With exponent 0 and the integer bit set the operand is normal.
        let normal = Extended80::from_parts(false, 0, 1 << 63);
        assert_eq!(arithmetic(0x00, normal, real(0.0)), (0, normal));
        // FCMP: exponent 0 is below exponent 1
        let next = Extended80::from_parts(false, 1, 1 << 63);
        let (cpu, _) = step_fpu(&[0xF200, 0x00B8], |cpu, _| {
            (cpu.fpu_mut().fp[0], cpu.fpu_mut().fp[1]) = (next, normal);
        });
        assert_eq!(cpu.fpu().fpsr, 8 << 24);
    }

    fn magnitude_of(value: Extended80) -> Extended80 {
        Extended80::from_parts(false, value.exponent, value.mantissa)
    }

    #[test]
    fn the_precision_in_fpcr_limits_the_range_of_results() {
        // FP0 moved, added to zero and scaled by 2^0 into FP1
        for (fpcr, value, status, result) in [
            (0x40, real(1e300), 0x12, INFINITY),
            (0x50, real(1e300), 0x12, real(f64::from(f32::MAX))),
            (0x40, real(2f64.powi(200)), 0x10, INFINITY),
            (0x40, real(1e-40), 0x0A, real(f64::from(1e-40f32))),
            (0x40, real(2f64.powi(-149)), 0x08, real(2f64.powi(-149))),
            (0x80, real(1e300), 0, real(1e300)),
            (0x80, real(f64::from_bits(1)), 0x08, real(f64::from_bits(1))),
        ] {
            let (cpu, _) = step_fpu(&[0xF200, 0x0080], |cpu, _| {
                cpu.fpu_mut().fpcr = fpcr;
                cpu.fpu_mut().fp[0] = value;
            });
            assert_eq!(cpu.fpu().fp[1], result, "{fpcr:02X} {value:?}");
            assert_eq!(cpu.fpu().exception_status(), status, "{fpcr:02X} {value:?}");
        }
        // FMOVE.P #1E300,FP1 rounds the same way.
        let (cpu, _) = step_fpu(&[0xF23C, 0x4C80, 0x0300, 0x0001, 0, 0, 0, 0], |cpu, _| {
            cpu.fpu_mut().fpcr = 0x40;
        });
        assert_eq!(cpu.fpu().fp[1], INFINITY);
        assert_eq!(cpu.fpu().exception_status(), 0x13);
    }

    #[test]
    fn single_multiply_and_divide_keep_the_extended_range() {
        let large = real(1e30);
        for (command, source, destination, expected) in [
            (0x27, large, large, 1e60),        // FSGLMUL
            (0x24, large, real(1e-30), 1e-60), // FSGLDIV
        ] {
            let (status, value) = arithmetic(command, source, destination);
            assert_eq!(status, 0x02, "{command:02X}");
            let value = f64::from_bits(value.to_f64_bits(RoundingMode::Nearest));
            assert!(
                (value / expected - 1.0).abs() < 1e-6,
                "{command:02X} {value:e}"
            );
        }
    }

    #[test]
    fn rom_constants_round_without_overflowing() {
        // FMOVECR #$3F,FP1 (10^4096) at each precision
        for (fpcr, mantissa) in [
            (0x00, 0xC460_5202_8A20_979B),
            (0x40, 0xC460_5200_0000_0000),
            (0x80, 0xC460_5202_8A20_9800),
        ] {
            let (cpu, _) = step_fpu(&[0xF200, 0x5CBF], |cpu, _| cpu.fpu_mut().fpcr = fpcr);
            let expected = Extended80::from_parts(false, 0x7525, mantissa);
            assert_eq!(cpu.fpu().fp[1], expected, "{fpcr:02X}");
            assert_eq!(cpu.fpu().exception_status(), 0x02, "{fpcr:02X}");
        }
    }

    #[test]
    fn single_division_from_memory_keeps_the_extended_range() {
        // FSGLDIV.S (A0),FP1 of 1E-30 by 1E30
        let (cpu, _) = step_fpu(&[0xF210, 0x44A4], |cpu, bus| {
            cpu.registers_mut().a[0] = 0x300;
            bus.write_u32(0x300, 1e30f32.to_bits()).unwrap();
            cpu.fpu_mut().fp[1] = real(1e-30);
        });
        let value = f64::from_bits(cpu.fpu().fp[1].to_f64_bits(RoundingMode::Nearest));
        assert!((value / 1e-60 - 1.0).abs() < 1e-6, "{value:e}");
        assert_eq!(cpu.fpu().exception_status(), 0x02);
    }

    #[test]
    fn remainders_round_to_the_precision_in_fpcr() {
        // FMOD and FREM of 1 + 2^-40 by 4
        for command in [0x21, 0x25] {
            for (fpcr, value, status) in [(0, 1.0 + 2f64.powi(-40), 0), (0x40, 1.0, 0x02)] {
                let (cpu, _) = step_fpu(&[0xF200, 0x0080 | command], |cpu, _| {
                    cpu.fpu_mut().fpcr = fpcr;
                    cpu.fpu_mut().fp[0] = real(4.0);
                    cpu.fpu_mut().fp[1] = real(1.0 + 2f64.powi(-40));
                });
                assert_eq!(cpu.fpu().fp[1], real(value), "{command:02X} {fpcr:02X}");
                assert_eq!(cpu.fpu().exception_status(), status, "{command:02X}");
            }
        }
    }

    #[test]
    fn the_68881_has_no_operations_above_3f() {
        for fpu in [FpuVariant::Mc68881, FpuVariant::Mc68882] {
            for command in 0x40..0x80u16 {
                for words in [[0xF200, 1 << 7 | command], [0xF210, 0x4880 | command]] {
                    let mut bus = FlatBus::new();
                    bus.write_u16(0x100, words[0]).unwrap();
                    bus.write_u16(0x102, words[1]).unwrap();
                    bus.write_u32(0x2C, 0x3000).unwrap();
                    let mut cpu = cpu_with(fpu);
                    cpu.registers_mut().a[0] = 0x400;
                    cpu.step(&mut bus).unwrap();
                    assert_eq!(cpu.registers().pc, 0x3000, "{words:04X?}");
                }
            }
        }
    }

    #[test]
    fn addressing_modes_the_coprocessor_refuses_are_f_line_exceptions() {
        for words in [
            [0xF220, 0xD080], // FMOVEM.X -(A0),FP0
            [0xF218, 0xF080], // FMOVEM.X FP0,(A0)+
            [0xF208, 0xB000], // FMOVE.L FPCR,A0
            [0xF208, 0x8800], // FMOVE.L A0,FPSR
            [0xF200, 0xB800], // FMOVEM.L FPCR/FPSR,D0
            [0xF200, 0x8C00], // FMOVEM.L D0,FPSR/FPIAR
            [0xF23A, 0xB000], // FMOVE.L FPCR,(d16,PC)
            [0xF200, 0x5480], // FMOVE.D D0,FP1
            [0xF248, 0x4000], // FDBcc, as a check that it runs
        ] {
            let (cpu, _) = step_fpu(&words, |cpu, bus| {
                cpu.registers_mut().a[0] = 0x400;
                bus.write_u32(0x2C, 0x3000).unwrap();
            });
            let refused = words[0] != 0xF248;
            assert_eq!(cpu.registers().pc == 0x3000, refused, "{words:04X?}");
            assert_eq!(cpu.registers().a[0], 0x400, "{words:04X?}");
        }
    }

    #[test]
    fn fpiar_goes_with_an_address_register_and_no_selection_means_fpiar() {
        for command in [0x8400, 0x8000] {
            let (cpu, _) = step_fpu(&[0xF208, command], |cpu, _| {
                cpu.registers_mut().a[0] = 0x1234_5679;
            });
            assert_eq!(cpu.fpu().fpiar, 0x1234_5679);
        }
    }

    #[test]
    fn control_registers_keep_only_their_implemented_bits() {
        // FMOVEM.L (A0),FPCR/FPSR/FPIAR
        let (cpu, _) = step_fpu(&[0xF210, 0x9C00], |cpu, bus| {
            cpu.registers_mut().a[0] = 0x400;
            for offset in [0, 4, 8] {
                bus.write_u32(0x400 + offset, 0xFFFF_FFFF).unwrap();
            }
        });
        let fpu = cpu.fpu();
        assert_eq!(
            (fpu.fpcr, fpu.fpsr, fpu.fpiar),
            (0xFFF0, 0x0FFF_FFF8, 0xFFFF_FFFF)
        );
    }

    #[test]
    fn state_frames_need_the_supervisor_state() {
        for opcode in [0xF310, 0xF350] {
            let (cpu, bus) = step_fpu(&[opcode], |cpu, bus| {
                cpu.registers_mut().isp = 0x800;
                cpu.registers_mut().leave_supervisor();
                cpu.registers_mut().a[0] = 0x400;
                bus.write_u32(0x400, 0x1234_5678).unwrap();
                bus.write_u32(0x20, 0x3000).unwrap(); // privilege violation
            });
            assert_eq!(cpu.registers().pc, 0x3000);
            assert_eq!(bus.peek_u16(0x400), 0x1234);
        }
    }

    #[test]
    fn a_68882_frame_is_32_bytes_longer() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0xF320).unwrap(); // FSAVE -(A0)
        bus.write_u16(0x102, 0xF358).unwrap(); // FRESTORE (A0)+
        bus.write_u16(0x104, 0xF350).unwrap(); // FRESTORE (A0)
        bus.write_u32(0x38, 0x3000).unwrap(); // format error
        let mut cpu = cpu_with(FpuVariant::Mc68882);
        cpu.fpu_mut().fp[0] = real(1.5);
        cpu.registers_mut().a[0] = 0x400;
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().a[0], 0x400 - 60);
        assert_eq!(bus.read_u32(0x400 - 60).unwrap(), 0x1F38_0000);
        assert_eq!(bus.read_u32(0x400 - 4).unwrap(), 0x7C00_FFFF);
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().a[0], 0x400);
        assert_eq!(cpu.fpu().fp[0], real(1.5));
        // It does not take a 68881's.
        bus.write_u32(0x400, 0x1F18_0000).unwrap();
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().pc, 0x3000);
    }

    /// Run `command` with everything enabled, the source in FP0 and the
    /// destination in FP1, or a store of FP0, then FSAVE. The exceptional
    /// operand in the frame and its flags.
    fn exceptional_operand(
        fpu: FpuVariant,
        words: [u16; 2],
        (source, destination): (Extended80, Extended80),
        fpcr: u32,
    ) -> (Extended80, u32) {
        let mut bus = FlatBus::new();
        for (address, word) in (0x100..).step_by(2).zip(words) {
            bus.write_u16(address, word).unwrap();
        }
        bus.write_u16(0x104, 0xF310).unwrap(); // FSAVE (A0)
        let mut cpu = cpu_with(fpu);
        cpu.registers_mut().a = [0x400; 8];
        cpu.fpu_mut().fpcr = fpcr;
        (cpu.fpu_mut().fp[0], cpu.fpu_mut().fp[1]) = (source, destination);
        for vector in 48..55 {
            bus.write_u32(4 * vector, 0x104).unwrap();
        }
        cpu.step(&mut bus).unwrap();
        cpu.step(&mut bus).unwrap();
        let last = 0x400 + (bus.read_u32(0x400).unwrap() >> 16 & 0xFF);
        let mut operand = [0; 12];
        for (index, byte) in operand.iter_mut().enumerate() {
            *byte = bus.read_u8(last - 16 + index as u32).unwrap();
        }
        (
            Extended80::from_memory(operand),
            bus.read_u32(last).unwrap(),
        )
    }

    #[test]
    fn fsave_gives_a_handler_the_operand_to_blame() {
        // MC68881/MC68882 User's Manual, 6.1.2, 6.1.3 and 6.1.6: the source
        let signaling = Extended80::from_parts(true, 0x7FFF, 0x8000_0000_0000_0123);
        for fpu in [FpuVariant::Mc68881, FpuVariant::Mc68882] {
            for (words, source, destination) in [
                ([0xF200, 0x00A2], signaling, real(1.0)), // FADD
                ([0xF200, 0x0080], signaling, real(1.0)), // FMOVE
                ([0xF200, 0x00A2], real(2.0), signaling), // the other is
                ([0xF200, 0x00A2], INFINITY, NEGATIVE_INFINITY),
                ([0xF200, 0x0084], real(-3.0), real(1.0)), // FSQRT
                ([0xF200, 0x00A0], real(-0.0), real(1.0)), // FDIV
                ([0xF200, 0x6000], INFINITY, real(1.0)),   // FMOVE.L FP0,D0
                ([0xF200, 0x6000], signaling, real(1.0)),
                // FMOVE.P FP0,(A0){#0} with four digits of exponent
                (
                    [0xF210, 0x6C00],
                    Extended80::from_parts(false, 0x7000, 1 << 63),
                    real(1.0),
                ),
            ] {
                let (operand, flags) =
                    exceptional_operand(fpu, words, (source, destination), 0xFF00);
                assert_eq!(operand, source, "{words:04X?}");
                let taken = words[1] >= 0x6000 && fpu == FpuVariant::Mc68881;
                let pending = if taken { 0x7C00_FFFF } else { 0x7400_FFFF };
                assert_eq!(flags, pending, "{words:04X?}");
            }
        }
    }

    #[test]
    fn fsave_gives_a_handler_the_result_that_did_not_fit() {
        // MC68881/MC68882 User's Manual, 6.1.4 and 6.1.5
        let power = |exponent: i32, mantissa| {
            Extended80::from_parts(false, (exponent + 0x3FFF) as u16, mantissa)
        };
        const ONE: u64 = 1 << 63;
        const ODD: u64 = ONE | 1;
        for (words, source, destination, fpcr, biased, mantissa) in [
            // 2^16000 squared: 32000 + $3FFF - $6000
            (
                [0xF200, 0x00A3],
                power(16000, ONE),
                power(16000, ONE),
                0,
                0x5CFF,
                ONE,
            ),
            // 2^-16000 squared: -32000 + $3FFF + $6000
            (
                [0xF200, 0x00A3],
                power(-16000, ONE),
                power(-16000, ONE),
                0,
                0x22FF,
                ONE,
            ),
            // The largest number and half a unit, which carries: $1FFF is the
            // least there is after an overflow
            (
                [0xF200, 0x00A2],
                power(16383 - 64, ONE),
                power(16383, u64::MAX),
                0,
                0x1FFF,
                ONE,
            ),
            // Past single precision, which the operand is not rounded to
            (
                [0xF200, 0x00A3],
                power(100, ODD),
                power(100, ONE),
                0x40,
                0x60C7,
                ODD,
            ),
            (
                [0xF200, 0x00A3],
                power(-100, ODD),
                power(-100, ONE),
                0x40,
                0x1F37,
                ODD,
            ),
            // FTWOTOX: the greatest exponent there is, and one that is too much
            ([0xF200, 0x0091], real(40960.0), real(0.0), 0, 0x7FFF, ONE),
            ([0xF200, 0x0091], real(40961.0), real(0.0), 0, 0, ONE),
            ([0xF200, 0x0091], real(-40958.0), real(0.0), 0, 1, ONE),
            ([0xF200, 0x0091], real(-40959.0), real(0.0), 0, 0, ONE),
            // FMOVE.S FP0,D0: the mantissa of the format, the exponent as it is
            (
                [0xF200, 0x6400],
                power(1000, ODD),
                real(0.0),
                0,
                0x43E7,
                ONE,
            ),
            (
                [0xF200, 0x6400],
                power(-1000, ODD),
                real(0.0),
                0x30,
                0x3C17,
                ONE + (1 << 40),
            ),
            (
                [0xF200, 0x6400],
                power(-1000, u64::MAX),
                real(0.0),
                0,
                0x3C18,
                ONE,
            ),
            // FMOVE.D FP0,(A0)
            (
                [0xF210, 0x7400],
                power(1024, ONE | 1 << 10),
                real(0.0),
                0x30,
                0x43FF,
                ONE + (1 << 11),
            ),
        ] {
            let values = (source, destination);
            let (operand, _) =
                exceptional_operand(FpuVariant::Mc68881, words, values, 0xF800 | fpcr);
            let name = (words, source);
            assert_eq!(
                operand,
                Extended80::from_parts(false, biased, mantissa),
                "{name:04X?}"
            );
        }
    }

    #[test]
    fn frestore_brings_the_exceptional_operand_back() {
        // FSAVE -(SP); FRESTORE (SP)+; FSAVE -(SP)
        let (mut cpu, mut bus) = pending_operand_error(&[0xF327, 0xF35F, 0xF327]);
        cpu.step(&mut bus).unwrap();
        let frame: [u32; 7] = std::array::from_fn(|i| bus.read_u32(0x7E4 + 4 * i as u32).unwrap());
        assert_eq!(
            frame,
            [0x1F18_0000, 0xFFFF, 0x7FFF_0000, 0, 0, 0, 0x7400_FFFF]
        );
        bus.write_u32(0x7EC, 0xC000_0000).unwrap();
        bus.write_u32(0x7F4, 0x89AB_CDEF).unwrap();
        cpu.step(&mut bus).unwrap();
        cpu.step(&mut bus).unwrap();
        assert_eq!(bus.read_u32(0x7EC).unwrap(), 0xC000_0000);
        assert_eq!(bus.read_u32(0x7F4).unwrap(), 0x89AB_CDEF);
        assert_eq!(bus.read_u32(0x7FC).unwrap(), 0x7400_FFFF);
        cpu.reset_fpu();
        assert_eq!(cpu.exceptional_operand, Extended80::ZERO);
    }

    #[test]
    fn a_68882_handler_has_to_clear_the_exception() {
        // FNOP takes the trap, or FBSF one of its own; the handler is an FNOP.
        for (fpu, opcode, again) in [
            (FpuVariant::Mc68881, 0xF280, false),
            (FpuVariant::Mc68882, 0xF280, true),
            (FpuVariant::Mc68881, 0xF290, false),
            (FpuVariant::Mc68882, 0xF290, true),
        ] {
            let (mut cpu, mut bus) = pending_operand_error(&[opcode, 0]);
            cpu.config.fpu = fpu;
            if opcode == 0xF290 {
                cpu.pending_fpu_trap = None;
                cpu.fpu_mut().fpcr = 0x8000;
                cpu.fpu_mut().set_condition_codes(condition::NAN);
                bus.write_u32(4 * 48, 0x3000).unwrap();
            }
            for (address, word) in (0x3000..).step_by(2).zip([0xF280, 0]) {
                bus.write_u16(address, word).unwrap();
            }
            cpu.step(&mut bus).unwrap();
            assert_eq!(cpu.registers().pc, 0x3000);
            let sp = cpu.registers().a[7];
            cpu.step(&mut bus).unwrap();
            assert_eq!(cpu.registers().a[7] != sp, again);
        }
    }

    #[test]
    fn moves_of_several_registers_do_not_take_a_pending_exception() {
        for (words, takes) in [
            ([0xF227, 0xE001], false), // FMOVEM.X FP7,-(SP)
            ([0xF200, 0xA800], false), // FMOVE.L FPSR,D0
            ([0xF200, 0x0000], true),  // FMOVE.X FP0,FP0
            ([0xF200, 0x6000], true),  // FMOVE.L FP0,D0
            ([0xF280, 0x0000], true),  // FNOP
            ([0xF248, 0x0000], true),  // FDBF D0
        ] {
            let (mut cpu, mut bus) = pending_operand_error(&words);
            cpu.step(&mut bus).unwrap();
            assert_eq!(cpu.registers().pc == 0x3000, takes, "{words:04X?}");
            assert_eq!(cpu.pending_fpu_trap.is_none(), takes, "{words:04X?}");
        }
    }

    #[test]
    fn fsave_is_null_until_an_fpu_instruction_runs() {
        for (first, format) in [(0x4E71_4E71, 0), (0xF280_0000u32, 0x1F18_0000)] {
            let mut bus = FlatBus::new();
            bus.write_u32(0x100, first).unwrap(); // NOPs or FNOP
            bus.write_u16(0x104, 0xF310).unwrap(); // FSAVE (A0)
            let mut cpu = cpu_with(FpuVariant::Mc68881);
            cpu.registers_mut().a[0] = 0x400;
            while cpu.registers().pc != 0x106 {
                cpu.step(&mut bus).unwrap();
            }
            assert_eq!(bus.read_u32(0x400).unwrap(), format);
        }
    }
}
