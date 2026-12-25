//! Minimal SnakeOS user runtime and typed syscall wrappers.
#![no_std]

pub use snake_user_abi as abi;
pub use snake_user_abi::{errno, layout, status, syscall, types, Errno};

// Only the first three arguments are needed by the initial calls.
// SAFETY: callers must validate any pointer and its lifetime for the call.
unsafe fn call(nr: u64, a: u64, b: u64, c: u64) -> Result<u64, Errno> {
    let result: i64;
    core::arch::asm!("syscall", inlateout("rax") nr=>result,
        in("rdi") a,in("rsi") b,in("rdx") c,
        lateout("rcx") _,lateout("r11") _,options(nostack));
    errno::check(result)
}

pub fn getpid() -> Result<u64, Errno> {
    // SAFETY: scalar return, no arguments.
    unsafe { call(syscall::SYS_GETPID, 0, 0, 0) }
}

pub fn yield_now() -> Result<(), Errno> {
    // SAFETY: no arguments or user buffers.
    unsafe { call(syscall::SYS_YIELD, 0, 0, 0) }.map(|_| ())
}

/// Block for a particular child or -1 for any child. A null status pointer
/// discards the encoded exit status.
pub fn wait(pid: i64, status: Option<&mut i32>) -> Result<i64, Errno> {
    let ptr = status.map_or(0, |slot| slot as *mut i32 as u64);
    // SAFETY: the optional exclusive borrow is valid until the call returns.
    unsafe { call(syscall::SYS_WAIT, pid as u64, ptr, 0) }.map(|child| child as i64)
}

pub fn close(fd: i32) -> Result<(), Errno> {
    // SAFETY: scalar arguments only.
    unsafe { call(syscall::SYS_CLOSE, fd as u64, 0, 0) }.map(|_| ())
}

pub fn dup2(old: i32, new: i32) -> Result<i32, Errno> {
    // SAFETY: scalar arguments only.
    unsafe { call(syscall::SYS_DUP2, old as u64, new as u64, 0) }.map(|n| n as i32)
}

pub fn fcntl(fd: i32, cmd: u32, arg: u32) -> Result<u32, Errno> {
    // SAFETY: all ABI v1 commands take scalar arguments.
    unsafe { call(syscall::SYS_FCNTL, fd as u64, cmd as u64, arg as u64) }.map(|n| n as u32)
}

pub fn lseek(fd: i32, offset: i64, whence: u32) -> Result<i64, Errno> {
    // SAFETY: scalar arguments only.
    unsafe { call(syscall::SYS_LSEEK, fd as u64, offset as u64, whence as u64) }.map(|n| n as i64)
}

pub fn write(fd: i32, bytes: &[u8]) -> Result<usize, Errno> {
    // SAFETY: the kernel reads at most this slice during the call.
    unsafe {
        call(
            syscall::SYS_WRITE,
            fd as u64,
            bytes.as_ptr() as u64,
            bytes.len() as u64,
        )
    }
    .map(|n| n as usize)
}

pub fn exit(code: u8) -> ! {
    // SAFETY: scalar argument. Trap if the kernel unexpectedly returns.
    unsafe {
        core::arch::asm!("syscall","ud2",in("rax") syscall::SYS_EXIT,in("rdi") code as u64,options(noreturn,nostack));
    }
}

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

/// Stand-in for a user program until it can make syscalls. Keep the panic
/// handler in the binary so real programs can choose their own policy.
#[macro_export]
macro_rules! placeholder {
    () => {
        const _: () = assert!($crate::layout::USER_BASE == 0x40_0000);

        #[panic_handler]
        fn panic(_: &core::panic::PanicInfo) -> ! {
            park()
        }

        $crate::entry!(rust_main);

        extern "C" fn rust_main(_initial_stack: *const u8) -> ! {
            park()
        }

        fn park() -> ! {
            loop {
                core::hint::spin_loop();
            }
        }
    };
}
