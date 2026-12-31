//! Phase-0 baseline: DBRA + mix workloads, Configured vs Fast68020.
//! Run: cargo run --release -p core68k --example bench [-- --verify]
use core68k::bus::{Bus, BusError};
use core68k::cpu::{Cpu, CpuConfig, CpuVariant, Fast68020, FpuVariant, PrefetchModel};
use std::time::Instant;

struct Mem {
    b: Vec<u8>,
}
impl Mem {
    fn new() -> Self {
        Self {
            b: vec![0; 0x1_0000],
        }
    }
    fn w16(&mut self, a: u32, v: u16) {
        self.b[a as usize] = (v >> 8) as u8;
        self.b[a as usize + 1] = v as u8;
    }
    fn w32(&mut self, a: u32, v: u32) {
        self.w16(a, (v >> 16) as u16);
        self.w16(a + 2, v as u16);
    }
    fn hash(&self) -> u64 {
        self.b.iter().fold(0xcbf29ce484222325u64, |h, &x| {
            (h ^ x as u64).wrapping_mul(0x100000001b3)
        })
    }
}
impl Bus for Mem {
    fn read_u8(&mut self, a: u32) -> Result<u8, BusError> {
        Ok(self.b[(a & 0xFFFF) as usize])
    }
    fn read_u16(&mut self, a: u32) -> Result<u16, BusError> {
        Ok(((self.b[(a & 0xFFFF) as usize] as u16) << 8)
            | self.b[((a + 1) & 0xFFFF) as usize] as u16)
    }
    fn read_u32(&mut self, a: u32) -> Result<u32, BusError> {
        Ok(((self.read_u16(a)? as u32) << 16) | self.read_u16(a + 2)? as u32)
    }
    fn write_u8(&mut self, a: u32, v: u8) -> Result<(), BusError> {
        self.b[(a & 0xFFFF) as usize] = v;
        Ok(())
    }
    fn write_u16(&mut self, a: u32, v: u16) -> Result<(), BusError> {
        self.b[(a & 0xFFFF) as usize] = (v >> 8) as u8;
        self.b[((a + 1) & 0xFFFF) as usize] = v as u8;
        Ok(())
    }
    fn write_u32(&mut self, a: u32, v: u32) -> Result<(), BusError> {
        self.write_u16(a, (v >> 16) as u16)?;
        self.write_u16(a + 2, v as u16)
    }
    fn can_fail(&self) -> bool {
        false
    }
}

const N: u32 = 200_000;
fn setup_dbra(m: &mut Mem) {
    m.w16(0x100, 0x203C);
    m.w32(0x102, N); // MOVE.L #N,D0
    m.w16(0x106, 0x51C8);
    m.w16(0x108, 0xFFFE); // DBRA D0,*
    m.w16(0x10A, 0x4E71); // NOP
}
fn setup_mix(m: &mut Mem) {
    m.w16(0x100, 0x203C);
    m.w32(0x102, N); // MOVE.L #N,D0
    m.w16(0x106, 0xD281); // ADD.L D1,D2
    m.w16(0x108, 0x9481); // SUB.L D1,D2
    m.w16(0x10A, 0x51C8);
    m.w16(0x10C, 0xFFFA); // DBRA D0,loop(-6)
    m.w16(0x10E, 0x4E71);
}

fn main() {
    let verify = std::env::args().any(|a| a == "--verify");
    for (name, setup, end_pc) in [
        ("dbra", setup_dbra as fn(&mut Mem), 0x10Au32),
        ("mix", setup_mix, 0x10E),
    ] {
        // Fast68020 run
        let mut times = Vec::new();
        let mut instr = 0u64;
        let mut hash = 0u64;
        for _ in 0..5 {
            let mut m = Mem::new();
            setup(&mut m);
            let mut cpu = Cpu::<Fast68020>::fast_68020(FpuVariant::None);
            let t = Instant::now();
            let mut total = 0u64;
            for _ in 0..200 {
                cpu.registers_mut().pc = 0x100;
                cpu.registers_mut().a[7] = 0x8000;
                cpu.registers_mut().d[1] = 3;
                total += cpu
                    .run_instructions(&mut m, u64::MAX, Some(end_pc))
                    .instructions;
            }
            times.push(t.elapsed().as_nanos() as u64);
            instr = total;
            hash = m.hash();
            std::hint::black_box(cpu.registers().d[0]);
        }
        times.sort_unstable();
        let median = times[times.len() / 2] as f64 / 1e9;
        println!(
            "{name} Fast68020: instr={instr} median={median:.3}s MIPS={:.1} hash={hash:016x}",
            instr as f64 / median / 1e6
        );
        // Configured run for comparison
        let mut m = Mem::new();
        setup(&mut m);
        let mut cfg = CpuConfig {
            variant: CpuVariant::Mc68020,
            fpu: FpuVariant::None,
            prefetch_model: PrefetchModel::Fast,
        };
        cfg.prefetch_model = PrefetchModel::Fast;
        let mut cpu = Cpu::new(cfg);
        let t = Instant::now();
        let mut total = 0u64;
        for _ in 0..200 {
            cpu.registers_mut().pc = 0x100;
            cpu.registers_mut().a[7] = 0x8000;
            cpu.registers_mut().d[1] = 3;
            total += cpu
                .run_instructions(&mut m, u64::MAX, Some(end_pc))
                .instructions;
        }
        println!(
            "{name} Configured: instr={} elapsed={:.3}s hash={:016x}",
            total,
            t.elapsed().as_secs_f64(),
            m.hash()
        );
        if verify {
            assert_eq!(total, instr, "instruction count differs");
        }
    }
    println!("bench done");
}
