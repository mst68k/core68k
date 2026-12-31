//! The MC68881/MC68882 floating-point coprocessor.

pub mod arith;
pub mod convert;
pub mod extended;
pub mod packed;
pub mod registers;
pub mod round;
pub mod transcendental;
mod wide;

pub use extended::Extended80;
pub use registers::FpuRegisters;
pub use round::{Precision, RoundingMode};
