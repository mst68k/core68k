# core68k

> It's A-trap!

An emulation core for the Motorola 68000 family, from the 68000 to the 68040, with the MC68881/MC68882 and 68040
floating-point units. `no_std`, no `unsafe`, no dependencies, no allocation.

core68k is the processor only. The host supplies memory and devices through the [`Bus`] trait, and decides whether
exceptions go through the guest's vector table or are handled in Rust. It was written for running classic Macintosh
software as part of [MST68K](https://github.com/mst68k), but nothing in the core is specific to the Mac.

## Processors

| `CpuVariant` | Address bus | MMU | `PrefetchModel::Exact` |
| --- | --- | --- | --- |
| `Mc68000`, `Mc68010` | 24-bit | – | Two-word prefetch queue, bus cycles in order |
| `Mc68020` | 32-bit | – | Instruction cache, three-word pipe, overlap between instructions |
| `Mc68EC020` | 24-bit | – | As the 68020 |
| `Mc68030` | 32-bit | Yes | Same as `Fast` |
| `Mc68EC030` | 32-bit | – | Same as `Fast` |
| `Mc68040` | 32-bit | Yes | Same as `Fast` |
| `Mc68EC040` | 32-bit | – | Same as `Fast` |

The FPU is chosen separately with `FpuVariant`: `None`, `Mc68881`, `Mc68882` or `Mc68040`. A `Mc68040` with
`FpuVariant::None` is a 68LC040. As on the real part, the 68040's FPU leaves the transcendental functions and packed
decimal to an F-line handler, which the guest or the host has to provide.

## Usage

```toml
[dependencies]
core68k = "0.1"
```

The six plain reads and writes are the only required methods of `Bus`. This runs a loop that adds 5 + 4 + 3 + 2 + 1:

```rust
use core68k::bus::{Bus, BusError};
use core68k::cpu::{Cpu, CpuConfig, CpuVariant, FpuVariant, PrefetchModel, RunStop};

struct Ram(Vec<u8>);

impl Bus for Ram {
    fn read_u8(&mut self, address: u32) -> Result<u8, BusError> {
        self.0.get(address as usize).copied().ok_or(BusError::bus(address))
    }
    fn read_u16(&mut self, address: u32) -> Result<u16, BusError> {
        Ok(u16::from_be_bytes([self.read_u8(address)?, self.read_u8(address.wrapping_add(1))?]))
    }
    fn read_u32(&mut self, address: u32) -> Result<u32, BusError> {
        let high = self.read_u16(address)?;
        let low = self.read_u16(address.wrapping_add(2))?;
        Ok(u32::from(high) << 16 | u32::from(low))
    }
    fn write_u8(&mut self, address: u32, value: u8) -> Result<(), BusError> {
        *self.0.get_mut(address as usize).ok_or(BusError::bus(address))? = value;
        Ok(())
    }
    fn write_u16(&mut self, address: u32, value: u16) -> Result<(), BusError> {
        self.write_u8(address, (value >> 8) as u8)?;
        self.write_u8(address.wrapping_add(1), value as u8)
    }
    fn write_u32(&mut self, address: u32, value: u32) -> Result<(), BusError> {
        self.write_u16(address, (value >> 16) as u16)?;
        self.write_u16(address.wrapping_add(2), value as u16)
    }
}

fn main() -> Result<(), BusError> {
    let mut ram = Ram(vec![0; 0x1_0000]);
    ram.write_u32(0, 0x8000)?; // reset vector: initial stack pointer
    ram.write_u32(4, 0x1000)?; // reset vector: initial program counter
    let program = [
        0x7005, //       MOVEQ  #5,D0
        0x7200, //       MOVEQ  #0,D1
        0xD240, // loop: ADD.W  D0,D1
        0x5340, //       SUBQ.W #1,D0
        0x66FA, //       BNE.S  loop
    ];
    for (address, word) in (0x1000..).step_by(2).zip(program) {
        ram.write_u16(address, word)?;
    }

    let mut cpu = Cpu::new(CpuConfig {
        variant: CpuVariant::Mc68000,
        fpu: FpuVariant::None,
        prefetch_model: PrefetchModel::Fast,
    });
    cpu.reset(&mut ram)?;

    let batch = cpu.run_instructions(&mut ram, 1_000, Some(0x100A));
    assert_eq!(batch.stop, RunStop::AtAddress);
    assert_eq!(cpu.registers().d[1], 15);
    Ok(())
}
```

`step` runs one instruction, `run` runs for a number of cycles, and `run_instructions` runs for a number of
instructions or up to an address.

## Handling traps in the host

By default an exception builds its stack frame and goes through the guest's vector table. `step_with` offers each
exception that an instruction raises to a closure first, before anything is stacked. A host that implements the
operating system itself can handle A-traps there, with no ROM and no vector table:

```rust
use core68k::bus::Bus;
use core68k::cpu::exceptions::Exception;
use core68k::cpu::{Cpu, CpuHalt, StepInfo};

fn step(cpu: &mut Cpu, bus: &mut impl Bus) -> Result<StepInfo, CpuHalt> {
    cpu.step_with(bus, |cpu, bus, exception| {
        if exception != Exception::LineA {
            return false; // take it through the vector table
        }
        match bus.read_u16(cpu.instruction_pc()) {
            // _StripAddress: the PC is already past the trap word.
            Ok(0xA055) => {
                cpu.registers_mut().d[0] &= 0x00FF_FFFF;
                true
            }
            _ => false,
        }
    })
}
```

For hosts that need the most speed, `Cpu::fast_68020` fixes the processor at compile time and drops cycle counting. Its
`step_fetched` takes an opcode that the host has already read, so A-traps can be dispatched without entering the core.

## Accuracy

**Bus and timing.** `Fast` reads operands on demand, and its cycle counts are only good for pacing. `Exact` models
instruction fetching and timing on the 68000, 68010 and 68020. The 68020's clocks come from the tables in its
manual, which give a maximum for multiplication and division, so those do not vary with their operands.

**Bus errors.** A 68020 or later that takes a bus error restarts the instruction instead of resuming it: the registers
are restored, and accesses that it had already made are made again. This matters for devices whose reads have side
effects.

**Floating point.** Arithmetic is done in software in the 80-bit extended format, never with host floats, so results are
the same on every host. Transcendental results are rounded from 128-bit intermediates. A real MC68881 is less accurate
and its exact errors are undocumented, so the last bits can differ from hardware.

**Not modelled.** The data caches of the 68030 and 68040, their instruction caches, and their instruction timing. Cache
control instructions are accepted on those processors but have nothing to act on. Coprocessors other than the FPU and
the 68030's MMU raise the F-line exception.

The [API documentation](https://docs.rs/core68k) covers interrupts, `STOP`, snapshots and changing the PC or code from
the host.

## Cargo features

Both are off by default.

| Feature | Adds |
| --- | --- |
| `disasm` | `disasm::mnemonic`, which names the family of an opcode. It does not decode operands. |
| `trace` | `Cpu::trace_line`, which gives the address, opcode and cycles of the last step. |

## Examples

Run one with `cargo run --example <name>`.

| Example | Shows |
| --- | --- |
| [`mac_smoke`](examples/mac_smoke.rs) | The smallest host: flat memory and a loop |
| [`mac_boot`](examples/mac_boot.rs) | Reset from ROM, then a jump to RAM |
| [`mac_bus`](examples/mac_bus.rs) | A memory map with RAM, ROM, a VIA and a clock chip |
| [`mac_via_irq`](examples/mac_via_irq.rs) | A timer interrupt that wakes the CPU from `STOP` |
| [`mac_ticks`](examples/mac_ticks.rs) | Repeated interrupts with vectors supplied by the bus |
| [`fpu_trap`](examples/fpu_trap.rs) | An enabled 68881 exception and its handler |
| [`bench`](examples/bench.rs) | `Cpu::fast_68020` against the run-time configuration; use `--release` |

## Minimum Rust version

Rust 1.75.

## License

Licensed under either of the [Apache License, Version 2.0](LICENSE-APACHE) or the [MIT license](LICENSE-MIT), at your
option.

core68k is not affiliated with or endorsed by Apple or Motorola.

[`Bus`]: https://docs.rs/core68k/latest/core68k/bus/trait.Bus.html
