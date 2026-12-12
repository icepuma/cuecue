//! Scalar kernels of CUE's value lattice, verified with anneal.
//!
//! [`kernels`] is the verified code: a standalone file that anneal checks as
//! its own crate root (see `docs/VERIFICATION.md`). The other modules are thin,
//! unverified wrappers over it.

#![no_std]

mod default_mode;
mod field_marker;
pub mod kernels;
mod kind;

pub use kernels::{DefaultMode, FieldMarker};
pub use kind::Kind;
