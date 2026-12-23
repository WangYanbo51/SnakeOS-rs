//! Syscall numbers and the register-level calling convention.
//!
//! Convention (x86-64 `SYSCALL`/`SYSRET`, System V-like):
//!
//! - number in `rax`;
//! - arguments in `rdi`, `rsi`, `rdx`, `r10`, `r8`, `r9` (in that order);
//! - result in `rax`: `>= 0` on success, `-(errno)` on failure (see
//!   [`crate::errno`]);
//! - `rcx` and `r11` are clobbered by the instruction itself; the kernel
//!   preserves every other register including `rbx`, `rbp`, `r12`..`r15`,
//!   `rsp` and the FPU/SSE state;
//! - user pointers are validated by the kernel (`copy_from_user` /
//!   `copy_to_user`); a bad pointer yields `-EFAULT`, never a kernel fault.
//!
//! Numbers are SnakeOS-specific (not Linux). Unimplemented numbers return
//! `-ENOSYS`; numbers above [`SYSCALL_MAX`] are reserved.

/// Cooperative yield of the current thread (`SYS_YIELD()`).
pub const SYS_YIELD: u64 = 1;
/// Terminate the current process (`SYS_EXIT(code)`), never returns.
pub const SYS_EXIT: u64 = 2;
/// Current process id (`SYS_GETPID()`).
pub const SYS_GETPID: u64 = 3;
/// Sleep the current process for `ms` milliseconds (`SYS_SLEEP_MS(ms)`).
pub const SYS_SLEEP_MS: u64 = 4;
/// Write bytes to a file descriptor (`SYS_WRITE(fd, buf, len) -> written`).
pub const SYS_WRITE: u64 = 5;
/// Read bytes from a file descriptor (`SYS_READ(fd, buf, len) -> read`).
pub const SYS_READ: u64 = 6;
/// Open a path (`SYS_OPEN(path, path_len, flags) -> fd`).
pub const SYS_OPEN: u64 = 7;
/// Close a file descriptor (`SYS_CLOSE(fd)`).
pub const SYS_CLOSE: u64 = 8;
/// Stat a path (`SYS_STAT(path, path_len, *mut Stat)`).
pub const SYS_STAT: u64 = 9;
/// Set/inspect the program break (`SYS_BRK(addr) -> new_brk`; `addr == 0`
/// queries the current break).
pub const SYS_BRK: u64 = 10;
/// Map memory (`SYS_MMAP(addr, len, prot, flags) -> addr`).
pub const SYS_MMAP: u64 = 11;
/// Unmap memory (`SYS_MUNMAP(addr, len)`).
pub const SYS_MUNMAP: u64 = 12;
/// Clone the current process (`SYS_FORK() -> child pid in parent, 0 in child`).
pub const SYS_FORK: u64 = 13;
/// Replace the process image (`SYS_EXEC(path, path_len, argv, argc)`), only
/// returns on failure.
pub const SYS_EXEC: u64 = 14;
/// Wait for a child (`SYS_WAIT(pid, *mut i32) -> pid`).
pub const SYS_WAIT: u64 = 15;
/// Terminate another process (`SYS_KILL(pid)`).
pub const SYS_KILL: u64 = 16;
/// Create a pipe (`SYS_PIPE(*mut [i32; 2])`).
pub const SYS_PIPE: u64 = 17;
/// Device-specific control (`SYS_IOCTL(fd, request, arg)`).
pub const SYS_IOCTL: u64 = 18;

/// Highest defined syscall number.
pub const SYSCALL_MAX: u64 = SYS_IOCTL;

/// Number of arguments the calling convention carries in registers.
pub const SYSCALL_ARG_COUNT: usize = 6;

/// Symbolic name of a syscall number (for kernel logs and tracing).
pub const fn syscall_name(nr: u64) -> &'static str {
    match nr {
        SYS_YIELD => "yield",
        SYS_EXIT => "exit",
        SYS_GETPID => "getpid",
        SYS_SLEEP_MS => "sleep_ms",
        SYS_WRITE => "write",
        SYS_READ => "read",
        SYS_OPEN => "open",
        SYS_CLOSE => "close",
        SYS_STAT => "stat",
        SYS_BRK => "brk",
        SYS_MMAP => "mmap",
        SYS_MUNMAP => "munmap",
        SYS_FORK => "fork",
        SYS_EXEC => "exec",
        SYS_WAIT => "wait",
        SYS_KILL => "kill",
        SYS_PIPE => "pipe",
        SYS_IOCTL => "ioctl",
        _ => "unknown",
    }
}

/// Register slots of one syscall invocation, as decoded by the kernel entry.
///
/// This is a documentation/diagnostic helper, not part of the trap frame
/// layout: the kernel fills it from its saved registers and passes it to the
/// dispatcher. Argument order matches the ABI above.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SyscallArgs {
    pub nr: u64,
    pub a0: u64,
    pub a1: u64,
    pub a2: u64,
    pub a3: u64,
    pub a4: u64,
    pub a5: u64,
}

impl SyscallArgs {
    /// Build an argument block from a number and its six register arguments.
    pub const fn new(nr: u64, args: [u64; SYSCALL_ARG_COUNT]) -> Self {
        Self {
            nr,
            a0: args[0],
            a1: args[1],
            a2: args[2],
            a3: args[3],
            a4: args[4],
            a5: args[5],
        }
    }

    /// Register arguments as an array in ABI order.
    pub const fn args(&self) -> [u64; SYSCALL_ARG_COUNT] {
        [self.a0, self.a1, self.a2, self.a3, self.a4, self.a5]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_unique_and_dense() {
        let mut seen = [false; (SYSCALL_MAX + 1) as usize];
        for nr in 1..=SYSCALL_MAX {
            let name = syscall_name(nr);
            assert_ne!(name, "unknown", "syscall {nr} has no name");
            let idx = nr as usize;
            assert!(!seen[idx]);
            seen[idx] = true;
        }
        assert_eq!(syscall_name(0), "unknown");
        assert_eq!(syscall_name(SYSCALL_MAX + 1), "unknown");
    }

    #[test]
    fn every_number_is_contiguous() {
        // If a number is inserted the dense check above must still hold; this
        // guards against accidentally leaving a hole in the table.
        let mut nr = 1u64;
        while nr <= SYSCALL_MAX {
            assert_ne!(syscall_name(nr), "unknown");
            nr += 1;
        }
    }

    #[test]
    fn args_round_trip() {
        let a = SyscallArgs::new(SYS_WRITE, [1, 2, 3, 4, 5, 6]);
        assert_eq!(a.nr, SYS_WRITE);
        assert_eq!(a.args(), [1, 2, 3, 4, 5, 6]);
    }
}
