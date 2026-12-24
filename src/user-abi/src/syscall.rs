//! Syscall numbers, the register-level calling convention and stability tags.
//!
//! Semantic authority: per-syscall arguments, return values, error conditions,
//! character mapping, pointer safety rules and ELF ABI note format are
//! specified in `docs/abi/syscalls.md` and `docs/abi/arch/x86_64.md`; this file
//! owns the numeric encodings only and keeps rustdoc summaries short to avoid
//! duplicated semantics (U-7).
//!
//! Convention (x86-64 `SYSCALL`/`SYSRET`):
//!
//! - number in `rax`; arguments in `rdi`, `rsi`, `rdx`, `r10`, `r8`, `r9`;
//! - result in `rax`: `>= 0` on success, `-(errno)` on failure ([`crate::errno`]);
//! - `rcx` and `r11` are clobbered by hardware; other registers and FPU/SSE
//!   state are preserved; `DF` is 0, `IF` is set on return, `fs`/`gs` zero;
//! - register arguments are 64-bit and read by semantic type:
//!   - `u32` parameters (`flags`, `prot`, `request`, `whence`, `clock_id`,
//!     `cmd`, `arg`) use the low 32 bits only (`arg as u32`);
//!   - `fd` parameters use the low 32 bits interpreted as `i32`;
//!   - full 64-bit `u64`/`i64` parameters: `SYS_EXEC`'s `argc` and
//!     `SYS_POLL`'s `nfds` are unsigned `u64` (`argc >= MAX_ARGS` ->
//!     `-E2BIG`, `nfds > MAX_FDS` -> `-EINVAL`, so negative/wrapped values
//!     are rejected by range alone); `SYS_READ`/`SYS_WRITE`'s `len` is
//!     unsigned `u64`; `SYS_WAIT`'s `pid`, `SYS_POLL`'s `timeout_ms` and
//!     `SYS_LSEEK`'s `offset` are signed `i64`;
//! - user pointers are untrusted and validated via `copy_from_user` /
//!   `copy_to_user` (`-EFAULT` on failure, never a kernel fault);
//! - every defined syscall is [`Stability::Testing`] in stage 7
//!   (`docs/abi/README.md` gives the promotion rules).

/// Cooperate and yield the CPU (`SYS_YIELD() -> 0`).
///
/// Details: `docs/abi/syscalls.md`.
pub const SYS_YIELD: u64 = 1;
/// Terminate the current process (`SYS_EXIT(code)`, never returns).
///
/// Details: `docs/abi/syscalls.md`.
pub const SYS_EXIT: u64 = 2;
/// Return the current process id (`SYS_GETPID() -> pid`).
///
/// Details: `docs/abi/syscalls.md`.
pub const SYS_GETPID: u64 = 3;
/// Sleep for `ms` milliseconds (`SYS_SLEEP_MS(ms) -> 0`; `TICK_HZ` granularity).
///
/// Details: `docs/abi/syscalls.md`.
pub const SYS_SLEEP_MS: u64 = 4;
/// Write bytes to an fd (`SYS_WRITE(fd, buf, len) -> written`); may short-write.
///
/// Details: `docs/abi/syscalls.md`.
pub const SYS_WRITE: u64 = 5;
/// Read bytes from an fd (`SYS_READ(fd, buf, len) -> read`); may short-read.
///
/// Details: `docs/abi/syscalls.md`.
pub const SYS_READ: u64 = 6;
/// Open a path and return a new fd (`SYS_OPEN(path, path_len, flags) -> fd`).
///
/// Details: `docs/abi/syscalls.md`.
pub const SYS_OPEN: u64 = 7;
/// Close an fd and drop one reference (`SYS_CLOSE(fd) -> 0`).
///
/// Details: `docs/abi/syscalls.md`.
pub const SYS_CLOSE: u64 = 8;
/// Query metadata of a path (`SYS_STAT(path, path_len, *mut Stat) -> 0`).
///
/// Details: `docs/abi/syscalls.md`.
pub const SYS_STAT: u64 = 9;
/// Query or grow/shrink the program break (`SYS_BRK(addr) -> new_brk`); demand-zero pages.
///
/// Details: `docs/abi/syscalls.md`.
pub const SYS_BRK: u64 = 10;
/// Create an anonymous mapping (`SYS_MMAP(addr, len, prot, flags) -> base`); demand-zero pages.
///
/// Details: `docs/abi/syscalls.md`.
pub const SYS_MMAP: u64 = 11;
/// Unmap an anonymous range (`SYS_MUNMAP(addr, len) -> 0`).
///
/// Details: `docs/abi/syscalls.md`.
pub const SYS_MUNMAP: u64 = 12;
/// Fork the current process (`SYS_FORK() -> child pid or 0`); COW private memory.
///
/// Details: `docs/abi/syscalls.md`.
pub const SYS_FORK: u64 = 13;
/// Execute a user ELF image (`SYS_EXEC(path, path_len, argv, argc)`, returns only on failure).
///
/// Details: `docs/abi/syscalls.md`.
pub const SYS_EXEC: u64 = 14;
/// Wait for and reap a child (`SYS_WAIT(pid, *mut i32) -> pid`).
///
/// Details: `docs/abi/syscalls.md`.
pub const SYS_WAIT: u64 = 15;
/// Terminate a process by pid (`SYS_KILL(pid) -> 0`).
///
/// Details: `docs/abi/syscalls.md`.
pub const SYS_KILL: u64 = 16;
/// Create a pipe (`SYS_PIPE(*mut [i32; 2], flags) -> 0`); failure installs no fd.
///
/// Details: `docs/abi/syscalls.md`.
pub const SYS_PIPE: u64 = 17;
/// Device control (`SYS_IOCTL(fd, request, arg) -> 0`; stage 7: `IOCTL_TTY_GETSIZE`).
///
/// Details: `docs/abi/syscalls.md`.
pub const SYS_IOCTL: u64 = 18;
/// Read a clock in milliseconds (`SYS_TIME_MS(clock_id) -> ms`).
///
/// Details: `docs/abi/syscalls.md`.
pub const SYS_TIME_MS: u64 = 19;
/// Duplicate an fd onto a target number (`SYS_DUP2(oldfd, newfd) -> newfd`).
///
/// Details: `docs/abi/syscalls.md`.
pub const SYS_DUP2: u64 = 20;
/// Reposition a file offset (`SYS_LSEEK(fd, offset, whence) -> new offset`).
///
/// Details: `docs/abi/syscalls.md`.
pub const SYS_LSEEK: u64 = 21;
/// Flush a descriptor (`SYS_FSYNC(fd) -> 0`).
///
/// Details: `docs/abi/syscalls.md`.
pub const SYS_FSYNC: u64 = 22;
/// Remove a regular file (`SYS_UNLINK(path, path_len) -> 0`; directories fail `EISDIR`).
///
/// Details: `docs/abi/syscalls.md`.
pub const SYS_UNLINK: u64 = 23;
/// Create a directory (`SYS_MKDIR(path, path_len) -> 0`).
///
/// Details: `docs/abi/syscalls.md`.
pub const SYS_MKDIR: u64 = 24;
/// Query metadata of an open fd (`SYS_FSTAT(fd, *mut Stat) -> 0`).
///
/// Details: `docs/abi/syscalls.md`.
pub const SYS_FSTAT: u64 = 25;
/// Wait for readiness on descriptors (`SYS_POLL(fds, nfds, timeout_ms) -> ready count`).
///
/// Details: `docs/abi/syscalls.md`.
pub const SYS_POLL: u64 = 26;

/// Get/set descriptor and status flags (`SYS_FCNTL(fd, cmd, arg) -> value`).
///
/// Details: `docs/abi/syscalls.md`.
pub const SYS_FCNTL: u64 = 27;

pub const SYSCALL_MAX: u64 = SYS_FCNTL;

/// Number of arguments the calling convention carries in registers.
pub const SYSCALL_ARG_COUNT: usize = 6;

/// Stability level of an ABI interface (`docs/abi/README.md`).
///
/// * [`Stability::Stable`] — backwards compatible; user programs may depend
///   on it and changes require a new interface plus a `USER_ABI_VERSION`
///   bump.
/// * [`Stability::Testing`] — present and implemented, but may still change;
///   callers use it at their own risk.
/// * [`Stability::Deprecated`] — still works, scheduled for removal; the
///   entry in `docs/abi/` names the replacement and the removal condition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stability {
    /// Frozen: changes require a new interface and a version bump.
    Stable,
    /// Usable, may still change.
    Testing,
    /// Scheduled for removal.
    Deprecated,
}

impl Stability {
    /// Lower-case name used in the `docs/abi/` tables and diagnostics.
    pub const fn name(self) -> &'static str {
        match self {
            Stability::Stable => "stable",
            Stability::Testing => "testing",
            Stability::Deprecated => "deprecated",
        }
    }
}

/// Stability of syscall number `nr`; `None` for undefined numbers.
///
/// Stage 7 has no real user-space load yet, so every defined syscall is
/// [`Stability::Testing`]. A syscall is promoted to [`Stability::Stable`]
/// once a real user program depends on it (stage 7d onwards) by changing its
/// arm below and the matching row in `docs/abi/syscalls.md` in the same
/// commit; `scripts/check_abi_docs.py` compares the two per syscall.
pub const fn syscall_stability(nr: u64) -> Option<Stability> {
    match nr {
        SYS_YIELD => Some(Stability::Testing),
        SYS_EXIT => Some(Stability::Testing),
        SYS_GETPID => Some(Stability::Testing),
        SYS_SLEEP_MS => Some(Stability::Testing),
        SYS_WRITE => Some(Stability::Testing),
        SYS_READ => Some(Stability::Testing),
        SYS_OPEN => Some(Stability::Testing),
        SYS_CLOSE => Some(Stability::Testing),
        SYS_STAT => Some(Stability::Testing),
        SYS_BRK => Some(Stability::Testing),
        SYS_MMAP => Some(Stability::Testing),
        SYS_MUNMAP => Some(Stability::Testing),
        SYS_FORK => Some(Stability::Testing),
        SYS_EXEC => Some(Stability::Testing),
        SYS_WAIT => Some(Stability::Testing),
        SYS_KILL => Some(Stability::Testing),
        SYS_PIPE => Some(Stability::Testing),
        SYS_IOCTL => Some(Stability::Testing),
        SYS_TIME_MS => Some(Stability::Testing),
        SYS_DUP2 => Some(Stability::Testing),
        SYS_LSEEK => Some(Stability::Testing),
        SYS_FSYNC => Some(Stability::Testing),
        SYS_UNLINK => Some(Stability::Testing),
        SYS_MKDIR => Some(Stability::Testing),
        SYS_FSTAT => Some(Stability::Testing),
        SYS_POLL => Some(Stability::Testing),
        SYS_FCNTL => Some(Stability::Testing),
        _ => None,
    }
}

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
        SYS_TIME_MS => "time_ms",
        SYS_DUP2 => "dup2",
        SYS_LSEEK => "lseek",
        SYS_FSYNC => "fsync",
        SYS_UNLINK => "unlink",
        SYS_MKDIR => "mkdir",
        SYS_FSTAT => "fstat",
        SYS_POLL => "poll",
        SYS_FCNTL => "fcntl",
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

    /// Stability names are part of the `docs/abi/` vocabulary.
    #[test]
    fn stability_names_are_frozen() {
        assert_eq!(Stability::Stable.name(), "stable");
        assert_eq!(Stability::Testing.name(), "testing");
        assert_eq!(Stability::Deprecated.name(), "deprecated");
    }

    /// Stage 7 policy: every defined syscall is `Testing`, undefined numbers
    /// have no stability. Promoting a syscall must update `docs/abi/` in the
    /// same change (guarded by `scripts/check_abi_docs.py`).
    #[test]
    fn every_defined_syscall_has_a_stability() {
        for nr in 1..=SYSCALL_MAX {
            assert_eq!(syscall_stability(nr), Some(Stability::Testing));
        }
        assert_eq!(syscall_stability(0), None);
        assert_eq!(syscall_stability(SYSCALL_MAX + 1), None);
    }

    /// Frozen ABI values: changing any number is an ABI break (bump
    /// `USER_ABI_VERSION` and rebuild every user binary).
    #[test]
    fn syscall_numbers_are_frozen() {
        assert_eq!(
            (
                SYS_YIELD,
                SYS_EXIT,
                SYS_GETPID,
                SYS_SLEEP_MS,
                SYS_WRITE,
                SYS_READ,
                SYS_OPEN,
                SYS_CLOSE,
                SYS_STAT,
                SYS_BRK,
                SYS_MMAP,
                SYS_MUNMAP,
            ),
            (1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12),
        );
        assert_eq!(
            (
                SYS_FORK,
                SYS_EXEC,
                SYS_WAIT,
                SYS_KILL,
                SYS_PIPE,
                SYS_IOCTL,
                SYS_TIME_MS,
                SYS_DUP2,
                SYS_LSEEK,
                SYS_FSYNC,
                SYS_UNLINK,
                SYS_MKDIR,
            ),
            (13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24),
        );
        assert_eq!((SYS_FSTAT, SYS_POLL, SYS_FCNTL), (25, 26, 27));
        assert_eq!((SYSCALL_MAX, SYSCALL_ARG_COUNT), (27, 6));
    }
}
