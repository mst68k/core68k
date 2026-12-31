//! The F-line instructions that are not a coprocessor's: those of the 68030's
//! memory management unit, and the 68040's for its own, for its caches and to
//! move a line.

use crate::bus::Bus;

use super::ea::{Ea, EaTarget};
use super::exceptions::Exception;
use super::mmu::{Kind, Search, Target, ENABLE_030};
use super::{Cpu, CpuVariant, ExecError, Model, Size};

/// A word that begins with `F` and is no instruction.
const UNKNOWN: ExecError = ExecError::Exception(Exception::LineF);

/// Bits of `MMUSR` on the 68030 (MC68030UM, figure 9-38).
mod status_030 {
    pub const BUS_ERROR: u32 = 1 << 15;
    pub const LIMIT: u32 = 1 << 14;
    pub const SUPERVISOR: u32 = 1 << 13;
    pub const WRITE_PROTECTED: u32 = 1 << 11;
    pub const INVALID: u32 = 1 << 10;
    pub const MODIFIED: u32 = 1 << 9;
}

/// Bits of `MMUSR` on the 68040 (M68040UM, figure 3-6).
mod status_040 {
    pub const BUS_ERROR: u32 = 1 << 11;
    pub const WRITE_PROTECTED: u32 = 1 << 2;
    pub const TRANSPARENT: u32 = 1 << 1;
    pub const RESIDENT: u32 = 1;
}

impl<M: Model> Cpu<M> {
    /// The 68030's instructions for coprocessor 0, which is its MMU: `PMOVE`,
    /// `PFLUSH`, `PLOAD` and `PTEST` (MC68030UM 9.8).
    ///
    /// The rest of the 68851's are F-line exceptions, but a privilege violation
    /// comes first.
    #[inline(never)]
    pub(super) fn execute_mmu_030(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        if !self.registers.sr.supervisor() {
            return Err(ExecError::Privilege);
        }
        if opcode & 0xFFC0 != 0xF000 {
            return Err(UNKNOWN);
        }
        let command = self.fetch_word(bus)?;
        match command >> 13 {
            0 | 2 | 3 => self.execute_pmove(bus, opcode, command),
            1 if command & 0x1DE0 == 0 => {
                // PLOAD
                let target = self.mmu_target(bus, opcode, command, 1 << 9)?;
                self.paged_bus(bus).preload(target);
                Ok(())
            }
            1 if command == 0x2400 => {
                // PFLUSHA
                self.mmu.flush_030(0, 0, None);
                Ok(())
            }
            1 if matches!(command & 0x1F00, 0x1000 | 0x1800) => {
                // PFLUSH, for all pages or for one
                let mask = (command >> 5) as u8 & 7;
                let (fc, address) = if command & 0x0800 == 0 {
                    (self.mmu_function_code(command)?, None)
                } else {
                    let Target { fc, address, .. } = self.mmu_target(bus, opcode, command, 0)?;
                    (fc, Some(address))
                };
                self.mmu.flush_030(fc, mask, address);
                Ok(())
            }
            4 => self.execute_ptest_030(bus, opcode, command),
            _ => Err(UNKNOWN),
        }
    }

    /// `PMOVE`, and `PMOVEFD`, which does not flush the ATC.
    fn execute_pmove(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
        command: u16,
    ) -> Result<(), ExecError> {
        // TT0 and TT1, TC, SRP and CRP, or MMUSR, which has no FD bit.
        let register = command >> 10;
        let from_mmu = command & 0x0200 != 0;
        let keep_atc = command & 0x0100 != 0;
        let known = matches!(register, 0b000_010 | 0b000_011 | 0b010_000 | 0b010_010)
            || register == 0b010_011
            || register == 0b011_000 && !keep_atc;
        if !known || command & 0xFF != 0 {
            return Err(UNKNOWN);
        }
        let address = self.mmu_operand(bus, opcode)?;
        let fc = self.data_fc();
        if from_mmu {
            let mmu = self.mmu.registers;
            match register {
                0b000_010 | 0b000_011 => {
                    let value = mmu.data_transparent[usize::from(register & 1)];
                    self.write32(bus, fc, address, value)?;
                }
                0b010_000 => self.write32(bus, fc, address, mmu.tc)?,
                0b011_000 => self.write16(bus, fc, address, mmu.status as u16)?,
                _ => {
                    let root = if register & 1 == 0 {
                        mmu.supervisor_root
                    } else {
                        mmu.user_root
                    };
                    self.write32(bus, fc, address, (root >> 32) as u32)?;
                    self.write32(bus, fc, address.wrapping_add(4), root as u32)?;
                }
            }
            return Ok(());
        }
        let mut valid = true;
        match register {
            0b000_010 | 0b000_011 => {
                let value = self.read32(bus, fc, address)? & 0xFFFF_8777;
                self.mmu.registers.data_transparent[usize::from(register & 1)] = value;
            }
            0b010_000 => {
                let value = self.read32(bus, fc, address)? & 0x83FF_FFFF;
                valid = value & ENABLE_030 == 0 || is_consistent(value);
                self.mmu.registers.tc = if valid { value } else { value & !ENABLE_030 };
            }
            0b011_000 => {
                self.mmu.registers.status = u32::from(self.read16(bus, fc, address)? & 0xEE47);
                return Ok(());
            }
            _ => {
                let high = self.read32(bus, fc, address)? & 0xFFFF_0003;
                let low = self.read32(bus, fc, address.wrapping_add(4))?;
                let root = u64::from(high) << 32 | u64::from(low);
                if register & 1 == 0 {
                    self.mmu.registers.supervisor_root = root;
                } else {
                    self.mmu.registers.user_root = root;
                }
                valid = high & 3 != 0;
            }
        }
        if !keep_atc {
            self.mmu.flush_030(0, 0, None);
        }
        if valid {
            Ok(())
        } else {
            Err(ExecError::Exception(Exception::MmuConfiguration))
        }
    }

    /// `PTEST`: look an address up in the ATC, for level 0, or in the tables. It
    /// changes neither.
    fn execute_ptest_030(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
        command: u16,
    ) -> Result<(), ExecError> {
        use status_030::*;
        let level = (command >> 10) as u8 & 7;
        let result = (command & 0x0100 != 0).then_some(usize::from(command >> 5 & 7));
        if level == 0 && command & 0x01E0 != 0 || result.is_none() && command & 0x00E0 != 0 {
            return Err(UNKNOWN);
        }
        let target = self.mmu_target(bus, opcode, command, 1 << 9)?;
        if level == 0 {
            self.mmu.registers.status = self.mmu.test_atc(target);
            return Ok(());
        }
        let search = self.paged_bus(bus).search(target, false, level);
        let mut status = u32::from(search.levels);
        for (condition, bits) in [
            (search.bus_error, BUS_ERROR | INVALID),
            (search.limit, LIMIT | INVALID),
            (search.invalid, INVALID),
            (search.supervisor_violation, SUPERVISOR),
            (search.write_protected, WRITE_PROTECTED),
            (search.modified, MODIFIED),
        ] {
            if condition {
                status |= bits;
            }
        }
        self.mmu.registers.status = status;
        if let Some(register) = result {
            self.registers.a[register] = search.descriptor;
        }
        Ok(())
    }

    /// The address that one of the MMU's instructions names: a control alterable
    /// one.
    fn mmu_operand(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<u32, ExecError> {
        let ea = Ea::decode((opcode >> 3 & 7) as u8, (opcode & 7) as u8).ok_or(UNKNOWN)?;
        if !matches!(
            ea,
            Ea::Indirect(_) | Ea::Disp16(_) | Ea::Index(_) | Ea::AbsW | Ea::AbsL
        ) {
            return Err(UNKNOWN);
        }
        match self.ea_begin(bus, ea, Size::Long)? {
            EaTarget::Memory { address, .. } => Ok(address),
            _ => Err(UNKNOWN),
        }
    }

    /// What one of the MMU's instructions is about. It is a read if one of the
    /// bits of `read` is set in `command`.
    fn mmu_target(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
        command: u16,
        read: u16,
    ) -> Result<Target, ExecError> {
        let fc = self.mmu_function_code(command)?;
        Ok(Target {
            address: self.mmu_operand(bus, opcode)?,
            fc,
            write: command & read == 0,
        })
    }

    /// The function code in the low five bits of `command`: an immediate, a data
    /// register, `DFC` or `SFC`.
    fn mmu_function_code(&self, command: u16) -> Result<u8, ExecError> {
        Ok(match command & 0x1F {
            0 => self.control.sfc,
            1 => self.control.dfc,
            field @ 0x08..=0x0F => self.registers.d[usize::from(field & 7)] as u8 & 7,
            field @ 0x10..=0x17 => field as u8 & 7,
            _ => return Err(UNKNOWN),
        })
    }

    /// The 68040's instructions from `$F400` to `$F6FF`.
    #[inline(never)]
    pub(super) fn execute_supervisor_040(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        let register = usize::from(opcode & 7);
        // A 68EC040 has no MMU: its flush and test instructions are absent,
        // while its cache instructions and MOVE16 remain.
        if self.variant() == CpuVariant::Mc68EC040
            && matches!(opcode, 0xF500..=0xF51F | 0xF548..=0xF54F | 0xF568..=0xF56F)
        {
            return Err(ExecError::Illegal);
        }
        match opcode {
            // CINV and CPUSH. There is no cache here for them to act on. A scope
            // of 0 is not one.
            0xF400..=0xF4FF if opcode & 0x18 == 0 => Err(ExecError::Illegal),
            0xF400..=0xF4FF | 0xF500..=0xF51F | 0xF548..=0xF54F | 0xF568..=0xF56F
                if !self.registers.sr.supervisor() =>
            {
                Err(ExecError::Privilege)
            }
            0xF400..=0xF4FF => {
                self.synchronize();
                Ok(())
            }
            0xF500..=0xF51F => {
                // PFLUSH: one page or all, and with the global ones or without
                self.synchronize();
                let address = (opcode & 0x10 == 0).then_some(self.registers.a[register]);
                let keep_global = opcode & 0x08 == 0;
                self.mmu.flush_040(self.control.dfc, address, keep_global);
                Ok(())
            }
            0xF548..=0xF54F | 0xF568..=0xF56F => {
                self.synchronize();
                let target = Target {
                    address: self.registers.a[register],
                    fc: self.control.dfc,
                    write: opcode & 0x20 == 0,
                };
                self.execute_ptest_040(bus, target);
                Ok(())
            }
            0xF600..=0xF627 => self.execute_move16(bus, opcode),
            _ => Err(UNKNOWN),
        }
    }

    /// `PTEST`: search the tables as an access would, with the same marks and the
    /// same new ATC entry, and say what there was (M68040UM 3.1.4).
    fn execute_ptest_040(&mut self, bus: &mut impl Bus, target: Target) {
        use status_040::*;
        if self.mmu.transparent_040(target).is_some() {
            self.mmu.registers.status = TRANSPARENT | RESIDENT;
            return;
        }
        let search = self.paged_bus(bus).preload(target);
        self.mmu.registers.status = match search {
            Search {
                bus_error: true, ..
            } => BUS_ERROR,
            Search {
                frame: Some(frame), ..
            } => {
                let protected = if search.write_protected {
                    WRITE_PROTECTED
                } else {
                    0
                };
                // With pages of 8 KB, bit 12 is the address's.
                let within = target.address & !self.mmu.page_mask(Kind::Mc68040);
                (frame | within) & !0xFFF | search.attributes | protected | RESIDENT
            }
            _ => 0,
        };
    }

    /// `MOVE16`: copy the sixteen bytes of a line. The addresses' low four bits
    /// do not count (M68000PRM, MOVE16).
    fn execute_move16(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<(), ExecError> {
        let x = usize::from(opcode & 7);
        let (from, to, steps) = if opcode >= 0xF620 {
            // (Ax)+,(Ay)+
            let command = self.fetch_word(bus)?;
            if command & 0x8FFF != 0x8000 {
                return Err(UNKNOWN);
            }
            let y = usize::from(command >> 12 & 7);
            (self.registers.a[x], self.registers.a[y], [Some(x), Some(y)])
        } else {
            let absolute = self.fetch_long(bus)?;
            let register = self.registers.a[x];
            let step = (opcode & 0x10 == 0).then_some(x);
            if opcode & 0x08 == 0 {
                (register, absolute, [step, None])
            } else {
                (absolute, register, [step, None])
            }
        };
        let fc = self.data_fc();
        let mut line = [0; 4];
        for (word, offset) in line.iter_mut().zip([0, 4, 8, 12]) {
            let read = self.read32(bus, fc, from & !15 | offset);
            *word = read.map_err(|error| self.failed_line(from, error))?;
        }
        for (word, offset) in line.into_iter().zip([0, 4, 8, 12]) {
            let written = self.write32(bus, fc, to & !15 | offset, word);
            written.map_err(|error| self.failed_line(to, error))?;
        }
        if let [Some(x), Some(y)] = steps {
            // One register for both is stepped once.
            self.registers.a[y] = to.wrapping_add(16);
            self.registers.a[x] = from.wrapping_add(16);
        } else if let [Some(x), None] = steps {
            self.registers.a[x] = self.registers.a[x].wrapping_add(16);
        }
        Ok(())
    }

    /// Report a fault in part of a line as one of the line.
    #[cold]
    fn failed_line(&mut self, address: u32, error: crate::bus::BusErrorKind) -> ExecError {
        self.fault.address = address & !15;
        self.fault.size = 16;
        error.into()
    }
}

/// Whether the fields of a 68030's `TC` add up to an address, with pages of 256
/// bytes or more (MC68030UM 9.7.5.3).
fn is_consistent(tc: u32) -> bool {
    let page = tc >> 20 & 15;
    let widths = [tc >> 12 & 15, tc >> 8 & 15, tc >> 4 & 15, tc & 15];
    let indexes: u32 = widths.into_iter().take_while(|&width| width != 0).sum();
    page >= 8 && page + (tc >> 16 & 15) + indexes == 32
}

#[cfg(test)]
mod tests;
