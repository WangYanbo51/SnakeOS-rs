//! Syscall numbers, the register-level calling convention and argument rules.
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
//! - `DF` is 0 on entry and on return; `IF` is set on return (the kernel is
//!   preemptible in user mode, see `SYS_YIELD`); stage 7 does not provide TLS,
//!   so user `fs`/`gs` bases are reserved (zero);
//! - user pointers are validated by the kernel (`copy_from_user` /
//!   `copy_to_user`, page by page); a bad pointer yields `-EFAULT`, never a
//!   kernel fault. Nested pointers (the `argv` array of `SYS_EXEC`) are
//!   validated level by level;
//! - file descriptors are `i32` sign-extended in a register; `pid` values are
//!   positive, monotonically increasing and never reused while the system is
//!   up. `SYS_WAIT` interprets its first argument as a signed `i64` so that
//!   `-1` means "any child".
//!
//! Path arguments are `(ptr, path_len)`: `path_len` bytes of UTF-8/ASCII
//! without a required NUL terminator, `0 < path_len <= layout::MAX_PATH`; the
//! path must be absolute. Normalization follows `snake-logic::path` (collapse
//! `//`, drop `.`, resolve `..` clamped at `/`). Errors: empty / relative /
//! embedded NUL / component > 255 bytes -> `EINVAL`; total length above
//! `MAX_PATH` -> `ENAMETOOLONG`; missing entry -> `ENOENT`.
//!
//! Short transfers: `SYS_READ`/`SYS_WRITE` may transfer fewer bytes than
//! requested and return the count actually moved; `len == 0` returns 0. If a
//! buffer spans an unmapped page, the bytes before the fault are transferred
//! and the partial count is returned; if no byte could be transferred the
//! call returns `-EFAULT`. On a pipe a blocking write waits until at least
//! one byte fits, then writes `1..=available` bytes and returns that count
//! (it never waits for the whole buffer); a blocking read returns up to
//! `len` available bytes and blocks only when the pipe is empty and a writer
//! exists. Stage 7 has no `O_NONBLOCK`, so blocking calls never return
//! `-EAGAIN`.
//!
//! Numbers are SnakeOS-specific (not Linux). Defined but unimplemented
//! numbers and every number above [`SYSCALL_MAX`] return `-ENOSYS` and are
//! counted in the `syscall.unknown` report key.
//!
//! Stability: every defined syscall is [`Stability::Testing`] in stage 7
//! (pre-1.0, no real user-space load yet); see [`syscall_stability`] and
//! `docs/abi/README.md` for the promotion rule. The auditable per-syscall
//! contract (arguments, returns, error codes, pointer safety) lives in
//! `docs/abi/syscalls.md` and is checked against this crate by
//! `scripts/check_abi_docs.py` on every regression.

/// Cooperative yield of the current process (`SYS_YIELD()`); the timer also
/// preempts ring-3 code, so yielding is only a scheduling hint.
pub const SYS_YIELD: u64 = 1;
/// Terminate the current process (`SYS_EXIT(code)`), never returns. The wait
/// status is [`crate::status::exited`]`(code & 0xFF)`.
pub const SYS_EXIT: u64 = 2;
/// Current process id (`SYS_GETPID() -> pid`).
pub const SYS_GETPID: u64 = 3;
/// Sleep the current process for `ms` milliseconds (`SYS_SLEEP_MS(ms)`).
/// `0 <= ms <= 600_000`; negative or larger values return `-EINVAL`.
pub const SYS_SLEEP_MS: u64 = 4;
/// Write bytes to a file descriptor (`SYS_WRITE(fd, buf, len) -> written`).
pub const SYS_WRITE: u64 = 5;
/// Read bytes from a file descriptor (`SYS_READ(fd, buf, len) -> read`).
/// `/dev/console` returns raw input bytes without line discipline or echo and
/// blocks until at least one byte is available, then returns the bytes
/// available (short read); `/dev/input` blocks until a record is available
/// and returns whole [`crate::types::InputEvent`] records; pipes block while
/// empty and a writer exists; regular files return 0 at end of file;
/// `/dev/null` reads 0.
pub const SYS_READ: u64 = 6;
/// Open a path (`SYS_OPEN(path, path_len, flags) -> fd`); `flags` are the
/// `O_*` constants from [`crate::types`] (`O_CLOEXEC` marks the new
/// descriptor close-on-exec). Opening a directory returns `-EISDIR` (there is
/// no directory-enumeration syscall in stage 7).
pub const SYS_OPEN: u64 = 7;
/// Close a file descriptor (`SYS_CLOSE(fd) -> 0`).
pub const SYS_CLOSE: u64 = 8;
/// Stat a path (`SYS_STAT(path, path_len, *mut Stat) -> 0`).
pub const SYS_STAT: u64 = 9;
/// Set/inspect the program break (`SYS_BRK(addr) -> new_brk`). `addr == 0`
/// queries the current break and is always allowed. The initial break is the
/// end of the loaded image rounded up to a page; shrinking frees pages
/// immediately, growth maps zeroed pages. Any non-zero `addr` outside
/// `[initial_brk, USER_BRK_LIMIT]` returns `-EINVAL`; allocation failure
/// returns `-ENOMEM` and leaves the break unchanged.
pub const SYS_BRK: u64 = 10;
/// Map anonymous memory (`SYS_MMAP(addr, len, prot, flags) -> addr`).
/// Only anonymous mappings are supported (`MAP_ANONYMOUS` is required,
/// otherwise `-EINVAL`) and exactly one of `MAP_PRIVATE` / `MAP_SHARED` must
/// be set (neither or both -> `-EINVAL`); `len == 0` -> `-EINVAL`; `len` is
/// rounded up to a page; `prot` is a subset of `PROT_READ|PROT_WRITE|PROT_EXEC`
/// and `PROT_WRITE|PROT_EXEC` together returns `-EINVAL` (W^X). `MAP_PRIVATE`
/// pages are copy-on-write after `SYS_FORK`; `MAP_SHARED` anonymous pages are
/// the same physical pages in parent and child after `SYS_FORK` and stay
/// mapped in the other process when one side unmaps them. Without `MAP_FIXED`
/// the kernel picks a free range in `[USER_MMAP_BASE, USER_MMAP_TOP)`; with
/// `MAP_FIXED` the range must be page-aligned and inside that window and
/// replaces existing mappings. New pages are zeroed. Failure returns
/// `-ENOMEM`.
pub const SYS_MMAP: u64 = 11;
/// Unmap memory (`SYS_MUNMAP(addr, len) -> 0`). `addr` must be page-aligned
/// and inside the mmap window (`-EINVAL` otherwise); `len` is rounded up;
/// unmapped pages are a no-op success.
pub const SYS_MUNMAP: u64 = 12;
/// Clone the current process (`SYS_FORK() -> child pid in parent, 0 in
/// child`). The address space is shared copy-on-write; open descriptors are
/// duplicated (the `O_CLOEXEC` flag is only acted on by `SYS_EXEC`).
pub const SYS_FORK: u64 = 13;
/// Replace the process image (`SYS_EXEC(path, path_len, argv, argc)`), only
/// returns on failure. `argv` is a user pointer to `argc` user pointers to
/// NUL-terminated strings (`argv == 0` allowed when `argc == 0`);
/// `argc >= MAX_ARGS` (`MAX_ARGS` includes the trailing NULL slot) or total
/// string bytes (including NULs) above `MAX_ARG_BYTES` returns `-E2BIG`; bad
/// nested pointers return `-EFAULT`. The kernel writes the trailing NULL and
/// builds the new stack (`argc/argv/NULL/envp NULL/auxv`, see
/// [`crate::layout`]). On success the call never returns; on failure the old
/// image stays intact.
pub const SYS_EXEC: u64 = 14;
/// Wait for a child (`SYS_WAIT(pid, *mut i32) -> pid`). `pid == -1` waits
/// for any child; a positive `pid` must be a direct child (`-ECHILD`
/// otherwise, including for an existing process that is not a child);
/// `pid == 0` or `pid < -1` returns `-EINVAL` (stage 7 has no process
/// groups). Blocks while the child runs, reaps it, and writes the
/// [`crate::status`] encoding to `*status` (`status` may be NULL). Orphans
/// are reparented to PID 1.
pub const SYS_WAIT: u64 = 15;
/// Terminate another process (`SYS_KILL(pid) -> 0`). `pid` must be positive
/// (`-EINVAL` for `pid <= 0`; there are no process groups); `pid == 1` (init)
/// cannot be killed (`-EPERM`); an unknown or already-reaped pid returns
/// `-ESRCH`; killing a zombie is a no-op success; `pid == getpid()` is
/// allowed and terminates the caller. Stage 7 has no signals, so this simply
/// terminates the target with [`crate::status::killed`] status.
pub const SYS_KILL: u64 = 16;
/// Create a pipe (`SYS_PIPE(*mut [i32; 2]) -> 0`), writing
/// `[read_end, write_end]`. Capacity is `PIPE_CAPACITY` bytes; reads block
/// when empty and a writer exists, writes block when full; a blocked write
/// returns as soon as at least one byte fits (short write allowed, never
/// waits for the whole buffer); EOF is reported once all write ends are
/// closed, and writing with no readers returns `-EPIPE`.
pub const SYS_PIPE: u64 = 17;
/// Device-specific control (`SYS_IOCTL(fd, request, arg) -> 0`). Stage 7
/// defines `IOCTL_TTY_GETSIZE` (`arg` points to [`crate::types::TtySize`]);
/// unknown requests or non-TTY descriptors return `-ENOTTY`.
pub const SYS_IOCTL: u64 = 18;
/// Query a clock (`SYS_TIME_MS(clock_id) -> i64 ms`). `CLOCK_MONOTONIC`
/// returns milliseconds since boot; `CLOCK_REALTIME` returns milliseconds
/// since the Unix epoch and `-ENOSYS` when the RTC is unavailable (so an
/// unavailable clock is never confused with the epoch); unknown ids return
/// `-EINVAL`.
pub const SYS_TIME_MS: u64 = 19;
/// Duplicate a descriptor onto a specific number (`SYS_DUP2(oldfd, newfd) ->
/// newfd`). `oldfd` must be open (`-EBADF`); `newfd` must be in
/// `0..MAX_FDS` (`-EBADF`); if `newfd` was open it is closed first; if
/// `newfd == oldfd` the call is a no-op success. The new descriptor has
/// `O_CLOEXEC` cleared (the flag belongs to the descriptor, not the open
/// file); the open file description and offset are shared with `oldfd`.
pub const SYS_DUP2: u64 = 20;
/// Reposition a file offset (`SYS_LSEEK(fd, offset: i64, whence) -> offset`).
/// `whence` is `SEEK_SET`/`SEEK_CUR`/`SEEK_END`; a negative resulting offset
/// returns `-EINVAL`; pipes, consoles and other non-seekable descriptors
/// return `-ESPIPE`; seeking past end of file is allowed (reads then return
/// 0).
pub const SYS_LSEEK: u64 = 21;
/// Flush a descriptor (`SYS_FSYNC(fd) -> 0`). ramfs, `/dev/*` and pipes are
/// no-ops that succeed; FAT32 flushes the device in `disk-write` builds and
/// succeeds without I/O on read-only builds (nothing can be dirty).
pub const SYS_FSYNC: u64 = 22;
/// Remove a file (`SYS_UNLINK(path, path_len) -> 0`). Non-empty directory ->
/// `-ENOTEMPTY`; missing -> `-ENOENT`; read-only mount -> `-EROFS`. Open
/// files stay readable/writable until the last `close` releases them.
pub const SYS_UNLINK: u64 = 23;
/// Create a directory (`SYS_MKDIR(path, path_len) -> 0`). Existing ->
/// `-EEXIST`; missing parent -> `-ENOENT`; read-only mount -> `-EROFS`.
pub const SYS_MKDIR: u64 = 24;
/// Stat an open descriptor (`SYS_FSTAT(fd, *mut Stat) -> 0`).
pub const SYS_FSTAT: u64 = 25;

/// Highest defined syscall number.
pub const SYSCALL_MAX: u64 = SYS_FSTAT;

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
/// once a real user program depends on it (stage 7d onwards); the promotion
/// is recorded in `docs/abi/syscalls.md` and guarded by
/// `scripts/check_abi_docs.py`.
pub const fn syscall_stability(nr: u64) -> Option<Stability> {
    if matches!(nr, 1..=SYSCALL_MAX) {
        Some(Stability::Testing)
    } else {
        None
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
        assert_eq!((SYS_FSTAT, SYSCALL_MAX, SYSCALL_ARG_COUNT), (25, 25, 6));
    }
}
