//! Family-level opcode naming for traces and conformance diffs
//! (feature `disasm`). This is deliberately not an operand decoder, so a
//! host that needs full disassembly has to bring its own.

/// The mnemonic family of `opcode`, e.g. `MOVE.L` for `0x203C`.
/// Line-A and Line-F words name their trap lines.
pub fn mnemonic(opcode: u16) -> &'static str {
    match opcode {
        0x4E71 => return "NOP",
        0x4E72 => return "STOP",
        0x4E73 => return "RTE",
        0x4E75 => return "RTS",
        0x4E74 => return "RTD",
        0x4AFC => return "ILLEGAL",
        _ => {}
    }
    match opcode >> 12 {
        0x0 => match opcode & 0xFF00 {
            0x0000 => "ORI",
            0x0200 => "ANDI",
            0x0400 => "SUBI",
            0x0600 => "ADDI",
            0x0A00 => "EORI",
            0x0C00 => "CMPI",
            _ => "GROUP0",
        },
        0x1 => "MOVE.B",
        0x2 => "MOVE.L",
        0x3 => "MOVE.W",
        0x4 => match opcode & 0xFF00 {
            0x4E00 if opcode & 0x00FF >= 0x80 => "JSR",
            0x4E00 => "JMP/TRAP",
            _ => "GROUP4",
        },
        0x5 => "ADDQ/SUBQ/Scc/DBcc",
        0x6 => "Bcc/BSR",
        0x7 => "MOVEQ",
        0x8 => "OR/DIV/SBCD/PACK",
        0x9 => "SUB",
        0xA => "LINE-A",
        0xB => "CMP/EOR",
        0xC => "AND/MUL/ABCD/EXG",
        0xD => "ADD",
        0xE => "SHIFT/BITFIELD",
        0xF => "LINE-F",
        _ => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::mnemonic;

    #[test]
    fn known_opcodes() {
        assert_eq!(mnemonic(0x4E71), "NOP");
        assert_eq!(mnemonic(0x4E75), "RTS");
        assert_eq!(mnemonic(0x203C), "MOVE.L");
        assert_eq!(mnemonic(0x7005), "MOVEQ");
        assert_eq!(mnemonic(0xA9EB), "LINE-A");
        assert_eq!(mnemonic(0xF200), "LINE-F");
        assert_eq!(mnemonic(0x51C8), "ADDQ/SUBQ/Scc/DBcc");
    }
}
