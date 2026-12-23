//! Shared ABI between the SnakeOS-rs kernel and user-mode programs.
//!
//! This crate is deliberately tiny, dependency-free and `#![forbid(unsafe_code)]`
//! so that both sides of every user/kernel boundary compile against the exact
//! same constants and layouts:
//!
//! - [`layout`]: the user address-space map (code base, brk ceiling, mmap
//!   window, stack window with guard page, hard resource limits);
//! - [`syscall`]: syscall numbers, the x86-64 register convention and the
//!   syscall-name table used in diagnostics;
//! - [`errno`]: the stable error numbers and the `-errno` return convention;
//! - [`types`]: `#[repr(C)]` argument/result structs and flag constants
//!   (`Stat`, `TtySize`, open/mmap flags, file kinds, ioctl requests).
//!
//! Changing any value in this crate is an ABI break: the kernel and every
//! user binary must be rebuilt together. Layout-sensitive items carry
//! compile-time assertions.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

pub mod errno;
pub mod layout;
pub mod syscall;
pub mod types;

pub use errno::Errno;
pub use syscall::{SyscallArgs, SYSCALL_MAX};
