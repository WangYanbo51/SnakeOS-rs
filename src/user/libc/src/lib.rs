//! Minimal user-space C library for SnakeOS user programs (stage 7.0
//! skeleton).
//!
//! Re-exports the shared ABI crate `snake-user-abi` so user programs and the
//! kernel agree on syscall numbers, errno values, address-space layout and
//! struct layouts. Stage 7d adds the `SYSCALL` wrappers on top of this crate.
#![no_std]

pub use snake_user_abi as abi;
pub use snake_user_abi::{errno, layout, status, syscall, types, Errno};
