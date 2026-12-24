//! Shared ABI between the SnakeOS-rs kernel and user-mode programs.
//!
//! This crate is deliberately tiny, dependency-free and `#![forbid(unsafe_code)]`
//! so that both sides of every user/kernel boundary compile against the exact
//! same constants and layouts:
//!
//! - [`layout`]: the user address-space map (code base, brk ceiling, mmap
//!   window, stack window with guard page, initial stack/auxv layout, the ELF
//!   ABI note, hard resource limits and ramfs limits);
//! - [`syscall`]: syscall numbers, the x86-64 register convention, argument
//!   rules, stability levels and the syscall-name table used in diagnostics;
//! - [`errno`]: the stable error numbers and the `-errno` return convention;
//! - [`types`]: `#[repr(C)]` argument/result structs and flag constants
//!   (`Stat`, `TtySize`, `PollFd`, `InputEvent`, open/mmap/poll flags, file
//!   kinds, ioctl requests);
//! - [`status`]: the `SYS_WAIT` exit-status encoding and its helpers.
//!
//! Changing any value in this crate is an ABI break: the kernel and every
//! user binary must be rebuilt together and [`USER_ABI_VERSION`] must be
//! bumped. Layout-sensitive items carry compile-time assertions and the
//! `*_are_frozen` host tests lock every exported number to its literal value.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

pub mod errno;
pub mod layout;
pub mod status;
pub mod syscall;
pub mod types;

pub use errno::Errno;
pub use syscall::{Stability, SyscallArgs, SYSCALL_MAX};

/// Version of the user/kernel ABI implemented by this crate. The kernel
/// reports it in the boot log (`user.abi`) and passes it to user programs in
/// the initial auxiliary vector (`layout::AT_ABI_VERSION`). Bump on any
/// breaking change to a syscall number, errno value, struct layout, flag bit
/// or layout constant.
pub const USER_ABI_VERSION: u32 = 1;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abi_version_is_frozen() {
        assert_eq!(USER_ABI_VERSION, 1);
    }
}
