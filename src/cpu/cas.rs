//! Compare and swap (`CAS`, `CAS2`), 68020+.

use crate::bus::Bus;

use super::ea::Ea;
use super::{flags, Cpu, ExecError, Model, Size};

impl<M: Model> Cpu<M> {
    /// `CAS Dc,Du,<ea>`.
    #[inline(never)]
    pub(super) fn execute_cas(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<(), ExecError> {
        if !self.is_32_bit() {
            return Err(ExecError::Illegal);
        }
        let size = match (opcode >> 9) & 3 {
            1 => Size::Byte,
            2 => Size::Word,
            3 => Size::Long,
            _ => return Err(ExecError::Illegal),
        };
        let specification = self.fetch_word(bus)?;
        let update = ((specification >> 6) & 7) as usize;
        let compare = (specification & 7) as usize;
        let ea =
            Ea::decode(((opcode >> 3) & 7) as u8, (opcode & 7) as u8).ok_or(ExecError::Illegal)?;
        if matches!(
            ea,
            Ea::Dn(_) | Ea::An(_) | Ea::PcDisp16 | Ea::PcIndex | Ea::Imm
        ) {
            return Err(ExecError::Illegal);
        }

        let target = self.ea_begin(bus, ea, size)?;
        let address = match target {
            super::ea::EaTarget::Memory { address, .. } => address,
            _ => return Err(ExecError::Illegal),
        };
        self.synchronize();
        self.now.locked = true;
        let memory = self.read_sized(bus, address, size)?;
        let compare_value = self.registers.d[compare] & size.mask();
        let ccr = flags::cmp_flags(memory, compare_value, size, self.registers.sr.ccr());
        self.registers.sr.set_ccr(ccr);

        if memory == compare_value {
            let update_value = self.registers.d[update];
            self.write_sized(bus, address, size, update_value)?;
        } else {
            let register = &mut self.registers.d[compare];
            *register = (*register & !size.mask()) | (memory & size.mask());
        }
        self.ea_end(target);
        Ok(())
    }

    /// `CAS2 Dc1:Dc2,Du1:Du2,(Rn1):(Rn2)`.
    #[inline(never)]
    pub(super) fn execute_cas2(
        &mut self,
        bus: &mut impl Bus,
        opcode: u16,
    ) -> Result<(), ExecError> {
        if !self.is_32_bit() {
            return Err(ExecError::Illegal);
        }
        let size = match (opcode >> 9) & 3 {
            2 => Size::Word,
            3 => Size::Long,
            _ => return Err(ExecError::Illegal),
        };
        let first = self.fetch_word(bus)?;
        let second = self.fetch_word(bus)?;

        let address1 = self.cas2_address(first);
        let address2 = self.cas2_address(second);
        let update1 = ((first >> 6) & 7) as usize;
        let compare1 = (first & 7) as usize;
        let update2 = ((second >> 6) & 7) as usize;
        let compare2 = (second & 7) as usize;

        self.synchronize();
        self.now.locked = true;
        let memory1 = self.read_sized(bus, address1, size)?;
        let memory2 = self.read_sized(bus, address2, size)?;
        let value1 = self.registers.d[compare1] & size.mask();
        let value2 = self.registers.d[compare2] & size.mask();

        let ccr1 = flags::cmp_flags(memory1, value1, size, self.registers.sr.ccr());
        self.registers.sr.set_ccr(ccr1);
        let equal1 = memory1 == value1;
        let equal2 = if equal1 {
            let ccr2 = flags::cmp_flags(memory2, value2, size, ccr1);
            self.registers.sr.set_ccr(ccr2);
            memory2 == value2
        } else {
            false
        };

        if equal1 && equal2 {
            let update_value1 = self.registers.d[update1];
            let update_value2 = self.registers.d[update2];
            self.write_sized(bus, address1, size, update_value1)?;
            self.write_sized(bus, address2, size, update_value2)?;
        } else {
            // With one register for both, the first operand is the one it
            // keeps (M68000PRM, CAS2).
            for (register, memory) in [(compare2, memory2), (compare1, memory1)] {
                let destination = &mut self.registers.d[register];
                *destination = (*destination & !size.mask()) | (memory & size.mask());
            }
        }
        Ok(())
    }

    fn cas2_address(&self, specification: u16) -> u32 {
        let register = ((specification >> 12) & 7) as usize;
        if specification & 0x8000 != 0 {
            self.registers.a[register]
        } else {
            self.registers.d[register]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::Bus;
    use crate::cpu::{CpuConfig, CpuVariant, FpuVariant, PrefetchModel};
    use crate::test_support::FlatBus;

    fn cpu_at(pc: u32) -> Cpu {
        let mut cpu = Cpu::new(CpuConfig {
            variant: CpuVariant::Mc68020,
            fpu: FpuVariant::None,
            prefetch_model: PrefetchModel::Fast,
        });
        cpu.registers_mut().pc = pc;
        cpu
    }

    #[test]
    fn cas_equal_writes_update() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0x0ED0).unwrap(); // CAS.L D1,D2,(A0)
        bus.write_u16(0x102, 0x0081).unwrap(); // Du=D2, Dc=D1
        bus.write_u32(0x200, 5).unwrap();
        let mut cpu = cpu_at(0x100);
        cpu.registers_mut().a[0] = 0x200;
        cpu.registers_mut().d[1] = 5;
        cpu.registers_mut().d[2] = 9;
        cpu.step(&mut bus).unwrap();
        assert_eq!(bus.read_u32(0x200).unwrap(), 9);
        assert_eq!(cpu.registers().d[1], 5);
        assert!(cpu.registers().sr.ccr().z());
    }

    #[test]
    fn cas_mismatch_loads_compare_register() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0x0ED0).unwrap();
        bus.write_u16(0x102, 0x0081).unwrap();
        bus.write_u32(0x200, 5).unwrap();
        let mut cpu = cpu_at(0x100);
        cpu.registers_mut().a[0] = 0x200;
        cpu.registers_mut().d[1] = 7;
        cpu.registers_mut().d[2] = 9;
        cpu.step(&mut bus).unwrap();
        assert_eq!(bus.read_u32(0x200).unwrap(), 5);
        assert_eq!(cpu.registers().d[1], 5);
        assert!(!cpu.registers().sr.ccr().z());
    }

    #[test]
    fn cas2_equal_writes_both() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0x0CFC).unwrap(); // CAS2.W
        bus.write_u16(0x102, 0x0081).unwrap(); // Rn1=D0, Du1=D2, Dc1=D1
        bus.write_u16(0x104, 0x3105).unwrap(); // Rn2=D3, Du2=D4, Dc2=D5
        bus.write_u16(0x200, 0x11).unwrap();
        bus.write_u16(0x210, 0x22).unwrap();
        let mut cpu = cpu_at(0x100);
        cpu.registers_mut().d[0] = 0x200;
        cpu.registers_mut().d[3] = 0x210;
        cpu.registers_mut().d[1] = 0x11;
        cpu.registers_mut().d[5] = 0x22;
        cpu.registers_mut().d[2] = 0xAB;
        cpu.registers_mut().d[4] = 0xCD;
        cpu.step(&mut bus).unwrap();
        assert_eq!(bus.read_u16(0x200).unwrap(), 0xAB);
        assert_eq!(bus.read_u16(0x210).unwrap(), 0xCD);
    }

    #[test]
    fn cas2_mismatch_in_one_register_keeps_the_first_operand() {
        let mut bus = FlatBus::new();
        bus.write_u16(0x100, 0x0CFC).unwrap(); // CAS2.W
        bus.write_u16(0x102, 0x0081).unwrap(); // Rn1=D0, Du1=D2, Dc1=D1
        bus.write_u16(0x104, 0x3101).unwrap(); // Rn2=D3, Du2=D4, Dc2=D1
        bus.write_u16(0x200, 0x11).unwrap();
        bus.write_u16(0x210, 0x22).unwrap();
        let mut cpu = cpu_at(0x100);
        cpu.registers_mut().d[0] = 0x200;
        cpu.registers_mut().d[3] = 0x210;
        cpu.registers_mut().d[1] = 0x11;
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().d[1], 0x11);
        cpu.registers_mut().pc = 0x100;
        cpu.registers_mut().d[1] = 0x33;
        cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.registers().d[1], 0x11);
    }
}
