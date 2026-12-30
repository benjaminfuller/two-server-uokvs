#![feature(portable_simd)]
//! The full two-server design, implemented: the 2PC random walk with kill
//! marks, productive padding and the landing ring (`walk`), the record
//! shuffle that applies a walk to the replicated ciphertexts (`apply`), and
//! the benchmark drivers.

pub mod apply;
pub mod eval;
mod marks;
pub mod mkse;
pub mod mpc;
pub mod prep;
pub mod reads;
pub mod walk;
pub mod waves;
