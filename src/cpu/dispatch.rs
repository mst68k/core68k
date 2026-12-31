//! Opcode dispatch and MOVE.

use super::ea::Ea;
use super::exceptions::Exception;
use super::{flags, logic, sr};
use super::{Cpu, ExecError, Model, Size};
use crate::bus::{Bus, BusErrorKind};
impl<M: Model> Cpu<M> {
    /// Hand `opcode` to the code for its family. This is inlined into the step,
    /// and that code never is: one call runs an instruction.
    #[inline(always)]
    pub(super) fn execute(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<(), ExecError> {
        match opcode >> 12 {
            0x0 => {
                if opcode & 0xFF00 == 0x0E00 && (opcode >> 6) & 3 != 3 {
                    return self.execute_moves(bus, opcode);
                }
                if opcode & 0xFFC0 == 0x06C0 {
                    if (opcode >> 3) & 7 < 2 {
                        return self.execute_rtm(bus, opcode);
                    }
                    return self.execute_callm(bus, opcode);
                }
                if opcode & 0xF9C0 == 0x00C0 && (opcode >> 9) & 3 != 3 {
                    self.execute_chk2_cmp2(bus, opcode)
                } else if opcode & 0xFDFF == 0x0CFC {
                    self.execute_cas2(bus, opcode)
                } else if opcode & 0xF9C0 == 0x08C0 && (opcode >> 9) & 3 != 0 {
                    self.execute_cas(bus, opcode)
                } else if opcode & 0x0100 != 0 {
                    // Dynamic bit ops share this space with MOVEP; MOVEP is
                    // identified by its mode field of 001.
                    if opcode & 0x0038 == 0x0008 {
                        self.execute_movep(bus, opcode)
                    } else {
                        self.execute_bit(bus, opcode)
                    }
                } else if opcode & 0x0F00 == 0x0800 {
                    self.execute_bit(bus, opcode)
                } else {
                    match opcode & 0xFF00 {
                        0x0000 => self.execute_immediate_logic(bus, opcode, logic::LogicOp::Or),
                        0x0200 => self.execute_immediate_logic(bus, opcode, logic::LogicOp::And),
                        0x0400 => self.execute_subi(bus, opcode),
                        0x0600 => self.execute_addi(bus, opcode),
                        0x0A00 => self.execute_immediate_logic(bus, opcode, logic::LogicOp::Eor),
                        0x0C00 => self.execute_cmpi(bus, opcode),
                        _ => Err(ExecError::Illegal),
                    }
                }
            }
            0x1..=0x3 => self.execute_move(bus, opcode),
            0x4 => match opcode & 0xFFC0 {
                0x40C0 => self.execute_move_from_sr(bus, opcode),
                0x42C0 => self.execute_move_from_ccr(bus, opcode),
                0x4800 if opcode & 0xFFF8 == 0x4808 => self.execute_link_long(bus, opcode),
                0x4800 => self.execute_nbcd(bus, opcode),
                0x49C0 if opcode & 0x0038 == 0 => self.execute_ext(bus, opcode),
                _ if opcode & 0xF1C0 == 0x41C0 => self.execute_lea(bus, opcode),
                _ if opcode & 0xF140 == 0x4100 => self.execute_chk(bus, opcode),
                0x44C0 => self.execute_move_to_ccr(bus, opcode),
                0x46C0 => self.execute_move_to_sr(bus, opcode),
                0x4840 if opcode & 0x0038 == 0 => self.execute_swap(opcode),
                0x4840 => self.execute_pea(bus, opcode),
                0x4AC0 => self.execute_tas(bus, opcode),
                0x4880 if opcode & 0x0038 == 0 => self.execute_ext(bus, opcode),
                0x4880 => self.execute_movem(bus, opcode, true, false),
                0x48C0 if opcode & 0x0038 == 0 => self.execute_ext(bus, opcode),
                0x48C0 => self.execute_movem(bus, opcode, true, true),
                0x4C80 => self.execute_movem(bus, opcode, false, false),
                0x4CC0 => self.execute_movem(bus, opcode, false, true),
                0x4C00 => self.execute_long_muldiv(bus, opcode),
                0x4C40 => self.execute_long_muldiv(bus, opcode),
                _ => match opcode & 0xFF00 {
                    0x4000 => self.execute_neg(bus, opcode, true),
                    0x4200 if opcode & 0x00C0 != 0x00C0 => self.execute_clr(bus, opcode),
                    0x4400 => self.execute_neg(bus, opcode, false),
                    0x4600 if opcode & 0x00C0 != 0x00C0 => self.execute_not(bus, opcode),
                    0x4A00 if opcode & 0x00C0 != 0x00C0 => self.execute_tst(bus, opcode),
                    0x4E00 => self.execute_system(bus, opcode),
                    _ => Err(ExecError::Illegal),
                },
            },
            0x5 => {
                // TRAPcc takes the three register values of mode 111 that
                // are not data alterable; 000 and 001 are Scc (xxx).W and .L.
                if matches!(opcode & 0xF0FF, 0x50FA..=0x50FC) && self.is_32_bit() {
                    self.execute_trapcc(bus, opcode)
                } else if opcode & 0x00C0 == 0x00C0 {
                    if opcode & 0x00F8 == 0x00C8 {
                        self.execute_dbcc(bus, opcode)
                    } else {
                        self.execute_scc(bus, opcode)
                    }
                } else if opcode & 0x0100 == 0 {
                    self.execute_addq(bus, opcode)
                } else {
                    self.execute_subq(bus, opcode)
                }
            }
            0x6 => self.execute_branch(bus, opcode),
            0x8 => {
                if opcode & 0xF1F0 == 0x8140 {
                    self.execute_pack(bus, opcode)
                } else if opcode & 0xF1F0 == 0x8180 {
                    self.execute_unpk(bus, opcode)
                } else if opcode & 0xF1F0 == 0x8100 {
                    self.execute_sbcd(bus, opcode)
                } else if opcode & 0x00C0 == 0x00C0 {
                    if opcode & 0x0100 == 0 {
                        self.execute_divu(bus, opcode)
                    } else {
                        self.execute_divs(bus, opcode)
                    }
                } else {
                    self.execute_or(bus, opcode)
                }
            }
            0x9 => self.execute_sub(bus, opcode),
            0xB => {
                let opmode = (opcode >> 6) & 7;
                match opmode {
                    0..=2 => self.execute_cmp(bus, opcode),
                    3 | 7 => self.execute_cmpa(bus, opcode),
                    4..=6 => {
                        if opcode & 0x0038 == 0x0008 {
                            self.execute_cmpm(bus, opcode)
                        } else {
                            self.execute_eor(bus, opcode)
                        }
                    }
                    _ => Err(ExecError::Illegal),
                }
            }
            0xC => {
                if opcode & 0xF1F8 == 0xC140
                    || opcode & 0xF1F8 == 0xC148
                    || opcode & 0xF1F8 == 0xC188
                {
                    self.execute_exg(bus, opcode)
                } else if opcode & 0xF1F0 == 0xC100 {
                    self.execute_abcd(bus, opcode)
                } else if opcode & 0x00C0 == 0x00C0 {
                    if opcode & 0x0100 == 0 {
                        self.execute_mulu(bus, opcode)
                    } else {
                        self.execute_muls(bus, opcode)
                    }
                } else {
                    self.execute_and(bus, opcode)
                }
            }
            0x7 => self.execute_moveq(opcode),
            0xD => self.execute_add(bus, opcode),
            0xE if opcode & 0x0800 != 0 && opcode & 0x00C0 == 0x00C0 => {
                self.execute_bitfield(bus, opcode)
            }
            0xE => self.execute_shift(bus, opcode),
            0xA => Err(ExecError::Exception(Exception::LineA)),
            0xF => self.execute_f_line(bus, opcode),
            _ => Err(ExecError::Illegal),
        }
    }

    #[inline(never)]
    pub(super) fn execute_move(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        match opcode >> 12 {
            0x1 => self.move_sized(bus, opcode, Size::Byte),
            0x3 => self.move_sized(bus, opcode, Size::Word),
            0x2 => self.move_sized(bus, opcode, Size::Long),
            _ => Err(ExecError::Illegal),
        }
    }

    /// `MOVE` and `MOVEA`. Inlined, so that there is code for each size.
    #[inline(always)]
    pub(super) fn move_sized(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
        size: Size,
    ) -> Result<(), ExecError> {
        let source =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        let destination = Ea::decode(((opcode >> 6) & 7) as u8, ((opcode >> 9) & 7) as u8)
            .ok_or(ExecError::Illegal)?;

        // Byte moves between an address register and anything are illegal,
        // and the destination has to be alterable.
        if !destination.is_alterable()
            || (matches!(size, Size::Byte)
                && (source.is_address_register() || destination.is_address_register()))
        {
            return Err(ExecError::Illegal);
        }

        let value = self.ea_read_sized(bus, source, size)?;
        if !self.is_32_bit() {
            self.now.source_was_memory = !matches!(source, Ea::Dn(_) | Ea::An(_) | Ea::Imm);
        }
        // MOVEA (destination An) does not affect the flags.
        let prior = self.registers.sr.ccr();
        if !matches!(destination, Ea::An(_)) {
            let ccr = flags::logic_flags(value, size, prior);
            self.registers.sr.set_ccr(ccr);
        }
        if let Err(error) = self.ea_write_sized(bus, destination, size, value) {
            if !self.is_32_bit() && matches!((size, error), (Size::Long, BusErrorKind::Address)) {
                self.unfinished_move_flags(destination, value, prior);
            }
            return Err(error.into());
        }
        Ok(())
    }

    /// Set the flags that a `MOVE.L` to an odd address leaves on the 68000. It
    /// looks at one word of the value at a time, and the bus cycle that takes
    /// the address error comes before it has seen both.
    #[cold]
    pub(super) fn unfinished_move_flags(&mut self, destination: Ea, value: u32, prior: sr::Ccr) {
        let low = flags::logic_flags(value, Size::Word, prior);
        let ccr = match destination {
            Ea::Indirect(_) | Ea::PostInc(_) if self.now.source_was_memory => low,
            Ea::Indirect(_) | Ea::PostInc(_) => prior,
            Ea::AbsL if self.now.source_was_memory => low,
            Ea::Disp16(_) | Ea::Index(_) if !self.now.source_was_memory => {
                let mut high = prior;
                high.set_n(value >> 31 != 0);
                high.set_z(value >> 16 == 0 && prior.z());
                high
            }
            _ => return,
        };
        self.registers.sr.set_ccr(ccr);
    }
}
