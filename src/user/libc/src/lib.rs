//! Minimal user-space C library for SnakeOS user programs (stage 7.0
//! skeleton).
//!
//! Re-exports the shared ABI crate `snake-user-abi` so user programs and the
//! kernel agree on syscall numbers, errno values, address-space layout and
//! struct layouts. Stage 7d adds the `SYSCALL` wrappers on top of this crate.
#![no_std]

pub use snake_user_abi as abi;
pub use snake_user_abi::{errno, layout, status, syscall, types, Errno};

/// Emit the ELF `_start` assembly trampoline for a Rust entry function.
///
/// The kernel enters user images with `rsp % 16 == 0` (psABI `_start` entry
/// convention), whereas a normal `extern "C"` Rust function expects
/// `rsp % 16 == 8` at function entry (`call` pushes an 8-byte return address).
/// The trampoline saves the initial stack pointer in `rdi`, aligns `rsp` down
/// to 16 bytes, calls `$entry` (whose signature must be
/// `extern "C" fn(*const u8) -> !`), and parks the CPU if it ever returns.
///
/// ```ignore
/// snake_user_libc::entry!(rust_main);
/// extern "C" fn rust_main(initial_stack: *const u8) -> ! { loop {} }
/// ```
#[macro_export]
macro_rules! entry {
    ($entry:path) => {
        core::arch::global_asm!(
            ".section .text._start,\"ax\",@progbits",
            ".global _start",
            ".type _start,@function",
            "_start:",
            "mov rdi, rsp",
            "and rsp, -16",
            "call {func}",
            "2:",
            "pause",
            "jmp 2b",
            func = sym $entry,
        );
    };
}
