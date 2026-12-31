//! Module instructions (`CALLM`, `RTM`), MC68020 only.
//!
//! The module descriptor and stack frame follow chapter 9 of the MC68020
//! User's Manual. Type `$00` descriptors keep the caller's stack; type `$01`
//! descriptors switch to the stack pointer at descriptor offset `$0C`.

use crate::bus::Bus;

use super::ea::Ea;
use super::exceptions::Exception;
use super::timing::call_module;
use super::{Cpu, ExecError, Model};

/// Size of the module call frame, excluding copied arguments.
const FRAME_SIZE: u32 = 0x18;

impl<M: Model> Cpu<M> {
    /// `CALLM #argcount,<ea>`.
    #[inline(never)]
    pub(super) fn execute_callm(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        if !self.is_68020() {
            return Err(ExecError::Illegal);
        }
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        let before = self.registers;
        if matches!(
            ea,
            Ea::Dn(_) | Ea::An(_) | Ea::PostInc(_) | Ea::PreDec(_) | Ea::Imm
        ) {
            return Err(ExecError::Illegal);
        }
        let descriptor = match self.ea_begin(bus, ea, super::Size::Long)? {
            super::ea::EaTarget::Memory { address, .. } => address,
            _ => return Err(ExecError::Illegal),
        };
        let argument_count = self.fetch_word(bus)?;

        let fc = self.operand_fc();
        let control = self.read16(bus, fc, descriptor)?;
        let opt = (control >> 13) & 7;
        let module_type = (control >> 11) & 3;
        let access_level = (control >> 8) & 7;
        if !matches!(opt, 0 | 4) || module_type > 1 {
            return Err(ExecError::Exception(Exception::FormatError));
        }
        let entry_pointer = self.read32(bus, fc, descriptor.wrapping_add(4))?;
        let data_pointer = self.read32(bus, fc, descriptor.wrapping_add(8))?;
        let entry_word = self.read16(bus, self.program_fc(), entry_pointer)?;
        let register = ((entry_word >> 12) & 7) as usize;
        let address_register = entry_word & 0x8000 != 0;

        let saved_sp = self.registers.a[7];
        let saved_pc = self.registers.pc;
        let saved_data = if address_register {
            self.registers.a[register]
        } else {
            self.registers.d[register]
        };

        // Type $01 uses a separate stack from the descriptor; the frame is
        // built there and the caller's SP is saved in it.
        let frame_pointer = if module_type == 1 {
            self.read32(bus, fc, descriptor.wrapping_add(0x0C))?
        } else {
            saved_sp
        };
        let frame = frame_pointer.wrapping_sub(FRAME_SIZE);
        let ccr = u16::from(self.registers.sr.ccr().bits());
        self.write16(
            bus,
            fc,
            frame,
            (opt << 13) | (module_type << 11) | (access_level << 8),
        )?;
        self.write16(
            bus,
            fc,
            frame.wrapping_add(2),
            (ccr << 11) | (argument_count & 0xFF),
        )?;
        self.write32(bus, fc, frame.wrapping_add(4), 0)?;
        self.write32(bus, fc, frame.wrapping_add(8), descriptor)?;
        self.write32(bus, fc, frame.wrapping_add(0x0C), saved_pc)?;
        self.write32(bus, fc, frame.wrapping_add(0x10), saved_data)?;
        self.write32(bus, fc, frame.wrapping_add(0x14), saved_sp)?;
        let mut words = 0;
        if module_type == 1 && opt == 0 && argument_count != 0 {
            // Copy arguments from the caller's stack to the new one.
            let count = u32::from(argument_count & 0xFF);
            words = count.div_ceil(2);
            let mut offset = 0;
            while offset < count {
                let word = self.read16(bus, fc, saved_sp.wrapping_add(offset))?;
                self.write16(bus, fc, frame_pointer.wrapping_add(offset), word)?;
                offset += 2;
            }
        }
        self.note_clocks(call_module(module_type, words));
        self.registers.a[7] = frame;

        if address_register {
            if register != 7 {
                self.registers.a[register] = data_pointer;
            }
        } else {
            self.registers.d[register] = data_pointer;
        }
        self.registers.pc = entry_pointer.wrapping_add(2);
        if self.exact() {
            self.restart_prefetch_discard(bus, 0)?;
        }
        self.check_landing(&before)
    }

    /// `RTM Rn`.
    #[inline(never)]
    pub(super) fn execute_rtm(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<(), ExecError> {
        if !self.is_68020() {
            return Err(ExecError::Illegal);
        }
        let before = self.registers;
        let register = (opcode & 7) as usize;
        let address_register = opcode & 8 != 0;
        let fc = self.data_fc();
        let frame = self.registers.a[7];
        let control = self.read16(bus, fc, frame)?;
        let opt = (control >> 13) & 7;
        let module_type = (control >> 11) & 3;
        if !matches!(opt, 0 | 4) || module_type > 1 {
            return Err(ExecError::Exception(Exception::FormatError));
        }
        let status = self.read16(bus, fc, frame.wrapping_add(2))?;
        let saved_pc = self.read32(bus, fc, frame.wrapping_add(0x0C))?;
        let saved_data = self.read32(bus, fc, frame.wrapping_add(0x10))?;
        let saved_sp = self.read32(bus, fc, frame.wrapping_add(0x14))?;

        if !(address_register && register == 7) {
            if address_register {
                self.registers.a[register] = saved_data;
            } else {
                self.registers.d[register] = saved_data;
            }
        }
        self.registers
            .sr
            .set_ccr(super::sr::Ccr::from_bits((status >> 11) as u8));
        self.registers.a[7] = saved_sp.wrapping_add(u32::from(status & 0xFF));
        self.registers.pc = saved_pc;
        if self.exact() {
            self.restart_prefetch_discard(bus, 0)?;
        }
        self.check_landing(&before)
    }
}
