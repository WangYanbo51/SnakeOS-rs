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
//! - register arguments are 64-bit but only read at their semantic width:
//!   `u32` parameters (`flags`, `prot`, `request`, `whence`, `clock_id`) use
//!   the low 32 bits and ignore the upper 32 bits; file descriptors are `i32`
//!   taken from the low 32 bits and sign-extended; `SYS_WAIT`'s first
//!   argument, `SYS_POLL`'s `timeout_ms` and `SYS_LSEEK`'s `offset` are
//!   signed 64-bit values. `pid` values are positive, monotonically
//!   increasing and never reused while the system is up; `SYS_WAIT` with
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
//! requested and return the count actually moved; `len == 0` returns 0 after
//! validating `fd` (an invalid or wrongly-directed descriptor returns
//! `-EBADF`; a valid one returns 0 without touching the buffer or the
//! device). If a buffer spans an unmapped page, the bytes before the fault are transferred
//! and the partial count is returned; if no byte could be transferred the
//! call returns `-EFAULT`. On a pipe a blocking write waits until at least
//! one byte fits, then writes `1..=available` bytes and returns that count
//! (it never waits for the whole buffer); a blocking read returns up to
//! `len` available bytes and blocks only when the pipe is empty and a writer
//! exists. With `O_NONBLOCK` set on the descriptor, a read with no data
//! available or a write with no space available returns `-EAGAIN` instead of
//! blocking (regular files and `/dev/null` never return `-EAGAIN`); the
//! blocking form is used when the flag is clear.
//!
//! `/dev/console` is a translated ASCII character stream, not raw HID key
//! codes: the kernel maps key presses (US layout, Shift/CapsLock/Ctrl) to
//! bytes and special keys to fixed escape sequences, and accepts a minimal
//! control set on write (no ANSI). Raw key codes are only available from
//! `/dev/input`. The exact mapping is specified in `docs/abi/syscalls.md`.
//!
//! `SYS_POLL` waits for readiness on several descriptors at once
//! (`/dev/console`, `/dev/input`, pipes, regular files, `/dev/null`):
//! `timeout_ms == 0` polls, `-1` waits indefinitely, a positive value waits
//! up to that many milliseconds; the call returns the number of entries with
//! non-zero `revents` (0 on timeout). Child exit is not a pollable event in
//! stage 7 (a shell uses blocking `SYS_WAIT` for its foreground command).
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
/// On `/dev/console` the bytes are drawn on the text console with a minimal
/// control set: `\n` moves to column 0 of the next line, `\r` returns to
/// column 0, `\t` advances to the next multiple of 8 columns, `0x08`
/// (backspace) moves left one column and clears that cell, printable ASCII
/// `0x20..=0x7E` is written, and every other byte is ignored (no ANSI/CSI
/// parsing, no UTF-8). With `O_NONBLOCK` a full pipe returns `-EAGAIN`
/// instead of blocking; writing a pipe with no readers returns `-EPIPE`.
/// `len == 0` returns 0, but `fd` is validated first: an invalid or
/// non-writable descriptor returns `-EBADF`, a valid one returns 0 without
/// touching the buffer or the device.
pub const SYS_WRITE: u64 = 5;
/// Read bytes from a file descriptor (`SYS_READ(fd, buf, len) -> read`).
/// `/dev/console` returns a translated ASCII character stream: the kernel
/// maps key presses (US layout with Shift/CapsLock, Ctrl+letter to `0x01..=
/// 0x1A`) to bytes and special keys to fixed escape sequences (arrows
/// `ESC [ A/B/C/D`, Home `ESC [ H`, End `ESC [ F`, Insert `ESC [ 2 ~`,
/// Delete `ESC [ 3 ~`, PageUp `ESC [ 5 ~`, PageDown `ESC [ 6 ~`); modifier
/// keys alone and all other non-character keys are dropped, there is no line
/// discipline (always raw), no echo, no auto-repeat and no termios. Reads
/// are a plain byte stream: short reads are allowed and an escape sequence
/// may be split across several reads (callers assemble sequences with an
/// incremental parser); `len == 0` returns 0 after validating `fd` (`-EBADF`
/// if invalid or not readable) without consuming input or touching the
/// buffer/device.
/// `/dev/input` returns whole [`crate::types::InputEvent`] records (raw HID
/// key codes; `len == 0` returns 0, otherwise `len < 24` -> `-EINVAL` and
/// `len` is rounded down to a multiple of 24). `/dev/console`, `/dev/input`
/// and pipes block until at least one byte/record is available
/// (console/input) or while the pipe is empty with a writer, unless
/// `O_NONBLOCK` is set, in which case they return `-EAGAIN` when they would
/// block. Regular files return 0 at end of file; `/dev/null` reads 0.
pub const SYS_READ: u64 = 6;
/// Open a path (`SYS_OPEN(path, path_len, flags) -> fd`); `flags` are the
/// `O_*` constants from [`crate::types`]: access mode `O_RDONLY` (default) /
/// `O_WRONLY` / `O_RDWR`, optionally `O_CREATE`, `O_TRUNC`, `O_APPEND`,
/// `O_CLOEXEC` and `O_NONBLOCK`. Unknown flag bits, and `O_TRUNC` or
/// `O_APPEND` without write access, return `-EINVAL`; `O_CREATE` on an existing regular file is
/// a success no-op; `O_CREATE`/`O_TRUNC` targeting an existing non-regular
/// file (`/dev/*`, a directory) return `-EINVAL` (`-EISDIR` for a directory
/// before the flag checks). `O_CREATE`/`O_TRUNC`/`O_WRONLY`/`O_RDWR` on a
/// read-only FAT32 mount return `-EROFS`. Opening a directory returns
/// `-EISDIR` (there is no directory-enumeration syscall in stage 7).
pub const SYS_OPEN: u64 = 7;
/// Close a file descriptor (`SYS_CLOSE(fd) -> 0`).
pub const SYS_CLOSE: u64 = 8;
/// Stat a path (`SYS_STAT(path, path_len, *mut Stat) -> 0`).
pub const SYS_STAT: u64 = 9;
/// Set/inspect the program break (`SYS_BRK(addr) -> new_brk`). `addr == 0`
/// queries the current break and is always allowed. The initial break is the
/// end of the loaded image rounded up to a page; shrinking frees pages
/// immediately, growth maps zeroed pages. Any non-zero `addr` must be
/// page-aligned and inside `[initial_brk, USER_BRK_LIMIT]` (`-EINVAL`
/// otherwise, including any growth when `initial_brk == USER_BRK_LIMIT`);
/// the returned break is always page-aligned. Allocation failure returns
/// `-ENOMEM` and leaves the break unchanged.
pub const SYS_BRK: u64 = 10;
/// Map anonymous memory (`SYS_MMAP(addr, len, prot, flags) -> addr`).
/// Only anonymous mappings are supported (`MAP_ANONYMOUS` is required,
/// otherwise `-EINVAL`) and exactly one of `MAP_PRIVATE` / `MAP_SHARED` must
/// be set (neither or both -> `-EINVAL`); `len == 0` -> `-EINVAL`; `len` is
/// rounded up to a page; `prot` is a subset of `PROT_READ|PROT_WRITE|PROT_EXEC`
/// (0, i.e. `PROT_NONE`, is allowed) and `PROT_WRITE|PROT_EXEC` together
/// returns `-EINVAL` (W^X). `MAP_PRIVATE` pages are copy-on-write after
/// `SYS_FORK`; `MAP_SHARED` anonymous pages are the same physical pages in
/// parent and child after `SYS_FORK` and stay mapped in the other process
/// when one side unmaps them. Without `MAP_FIXED` the `addr` argument is
/// ignored and the kernel picks a free range in `[USER_MMAP_BASE,
/// USER_MMAP_TOP)`; with `MAP_FIXED` the range must be page-aligned and
/// inside that window and replaces every existing mapping it overlaps (across
/// any number of mappings). New pages are zeroed. Failure returns `-ENOMEM`;
/// a `MAP_FIXED` replacement is atomic: if any new page cannot be allocated,
/// `-ENOMEM` is returned and every existing mapping stays unchanged.
pub const SYS_MMAP: u64 = 11;
/// Unmap memory (`SYS_MUNMAP(addr, len) -> 0`). `addr` must be page-aligned
/// and inside the mmap window and `addr + len` (with `len` rounded up) must
/// not exceed `USER_MMAP_TOP` (`-EINVAL` otherwise); unmapped pages are a
/// no-op success.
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
/// nested pointers return `-EFAULT`; a directory path returns `-EISDIR`; a
/// missing path returns `-ENOENT`. The ELF image must be a static non-PIE
/// ELF64 `ET_EXEC` for x86-64 whose `PT_NOTE` segment carries exactly one
/// SnakeOS ABI note with descriptor `USER_ABI_VERSION` (see
/// [`crate::layout::ABI_NOTE_TYPE`]); a missing or mismatched note, or any
/// other format/layout violation, returns `-ENOEXEC`. The kernel writes the
/// trailing NULL and builds the new stack (`argc/argv/NULL/envp NULL/auxv`,
/// see [`crate::layout`]). On success the call never returns; on failure the
/// old image stays intact.
pub const SYS_EXEC: u64 = 14;
/// Wait for a child (`SYS_WAIT(pid, *mut i32) -> pid`). `pid == -1` waits
/// for any child; a positive `pid` must be a direct child (`-ECHILD`
/// otherwise, including for an existing process that is not a child);
/// `pid == 0` or `pid < -1` returns `-EINVAL` (stage 7 has no process
/// groups). A child that already exited is reaped immediately without
/// blocking. The status is written to `*status` (`status` may be NULL) and
/// the child is released only after the write succeeds; if the copy fails
/// the child stays a zombie and the call returns `-EFAULT`, so the caller can
/// retry with a valid pointer. Orphans are reparented to PID 1.
pub const SYS_WAIT: u64 = 15;
/// Terminate another process (`SYS_KILL(pid) -> 0`). `pid` must be positive
/// (`-EINVAL` for `pid <= 0`; there are no process groups); `pid == 1` (init)
/// cannot be killed (`-EPERM`); an unknown or already-reaped pid returns
/// `-ESRCH`; killing a zombie is a no-op success; `pid == getpid()` is
/// allowed and terminates the caller. Stage 7 has no signals, so this simply
/// terminates the target with [`crate::status::killed`] status: a target
/// blocked in an interruptible wait (`SYS_READ` on console/input/pipe,
/// `SYS_WAIT`, `SYS_SLEEP_MS`, `SYS_POLL`) is woken and exits without
/// returning to user mode; a target inside an uninterruptible kernel path is
/// terminated before it next returns to user mode.
pub const SYS_KILL: u64 = 16;
/// Create a pipe (`SYS_PIPE(*mut [i32; 2], flags) -> 0`), writing
/// `[read_end, write_end]`. `flags` may contain `O_NONBLOCK` (set on the
/// open file description of both ends) and `O_CLOEXEC` (set on both
/// descriptors); any other bit returns `-EINVAL`. Capacity is
/// `PIPE_CAPACITY` bytes; reads block when empty and a writer exists (or
/// return `-EAGAIN` with `O_NONBLOCK`), writes block when full (or return
/// `-EAGAIN` with `O_NONBLOCK`); a blocked write returns as soon as at least
/// one byte fits (short write allowed, never waits for the whole buffer);
/// EOF is reported once all write ends are closed, and writing with no
/// readers returns `-EPIPE`. The kernel ring buffer allocation can fail with
/// `-ENOMEM`. Checks run in this order: `flags` (`-EINVAL`), free FD slots
/// (`-EMFILE`), ring buffer (`-ENOMEM`), writing `[read_end, write_end]` to
/// user memory (`-EFAULT`); any failure installs no descriptor, consumes no
/// FD slot and leaks no buffer (a failed write-back rolls back both ends).
pub const SYS_PIPE: u64 = 17;
/// Device-specific control (`SYS_IOCTL(fd, request, arg) -> 0`). Stage 7
/// defines `IOCTL_TTY_GETSIZE` (`arg` points to [`crate::types::TtySize`]);
/// unknown requests or non-TTY descriptors return `-ENOTTY`.
pub const SYS_IOCTL: u64 = 18;
/// Query a clock (`SYS_TIME_MS(clock_id) -> i64 ms`). `CLOCK_MONOTONIC`
/// returns milliseconds since boot; `CLOCK_REALTIME` returns milliseconds
/// since the Unix epoch and `-ENOSYS` when the RTC is unavailable (so an
/// unavailable clock is never confused with the epoch). The RTC value is
/// interpreted as UTC (no time zone support; `Stat.mtime` uses the same
/// source and convention) and has second precision, so the millisecond part
/// is always 0. Unknown ids return `-EINVAL`.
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
/// 0). A subsequent `SYS_WRITE` at an offset past end of file zero-fills the
/// gap on both ramfs and FAT32 (no sparse files) and is bounded by the same
/// limits as any write (`-EFBIG` single-file limit, `-ENOSPC` ramfs
/// capacity/entry limit).
pub const SYS_LSEEK: u64 = 21;
/// Flush a descriptor (`SYS_FSYNC(fd) -> 0`). ramfs, `/dev/*` and pipes are
/// no-ops that succeed; FAT32 flushes the device in `disk-write` builds and
/// succeeds without I/O on read-only builds (nothing can be dirty).
pub const SYS_FSYNC: u64 = 22;
/// Remove a file (`SYS_UNLINK(path, path_len) -> 0`). Any directory
/// (empty or not) -> `-EISDIR` (stage 7 has no `SYS_RMDIR`); missing ->
/// `-ENOENT`; read-only mount -> `-EROFS`. Open files stay
/// readable/writable until the last `close` releases them.
pub const SYS_UNLINK: u64 = 23;
/// Create a directory (`SYS_MKDIR(path, path_len) -> 0`). Existing ->
/// `-EEXIST`; missing parent -> `-ENOENT`; read-only mount -> `-EROFS`.
pub const SYS_MKDIR: u64 = 24;
/// Stat an open descriptor (`SYS_FSTAT(fd, *mut Stat) -> 0`).
pub const SYS_FSTAT: u64 = 25;
/// Wait for readiness on several descriptors
/// (`SYS_POLL(fds: *mut PollFd, nfds, timeout_ms: i64) -> ready`). `fds`
/// points to `nfds` user [`crate::types::PollFd`] entries (`nfds <=
/// MAX_FDS`, otherwise `-EINVAL`); the kernel reads `fd`/`events`, writes
/// `revents` only, and leaves `fd`/`events` untouched. `timeout_ms == 0`
/// polls without waiting, `-1` waits indefinitely, a positive value waits up
/// to that many milliseconds (`timeout_ms < -1` -> `-EINVAL`); a positive
/// timeout has `TICK_HZ` tick granularity (same as `SYS_SLEEP_MS`) and may
/// wait up to one tick longer; with `nfds == 0` and a non-negative timeout
/// the call sleeps up to `timeout_ms` (same granularity) and returns 0
/// (`nfds == 0` with `-1` -> `-EINVAL`). Supported descriptors are
/// `/dev/console`, `/dev/input`, both pipe ends, regular files and
/// `/dev/null`: regular files and `/dev/null` are always ready for the
/// requested `POLLIN`/`POLLOUT`; `/dev/console` reports `POLLIN` when input
/// bytes are queued and `POLLOUT` always; `/dev/input` reports `POLLIN` when
/// an event is queued; a pipe read end reports `POLLIN` when data is
/// available and `POLLHUP` once all write ends are closed; a pipe write end
/// reports `POLLOUT` when space is available and `POLLERR` when there are no
/// readers. A negative `fd` is ignored (`revents = 0`); a non-negative `fd`
/// that is out of range or not open gets `POLLNVAL`. Unknown `events` bits
/// are ignored; `POLLERR`/`POLLHUP`/`POLLNVAL` are reported regardless of
/// `events`. Returns the number of entries with non-zero `revents` (0 on
/// timeout). Blocking in `SYS_POLL` is interruptible by `SYS_KILL`; stage 7
/// has no `EINTR`. Child exit is not a pollable event (use `SYS_WAIT`).
pub const SYS_POLL: u64 = 26;

/// Highest defined syscall number.
pub const SYSCALL_MAX: u64 = SYS_POLL;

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
        assert_eq!((SYS_FSTAT, SYS_POLL), (25, 26));
        assert_eq!((SYSCALL_MAX, SYSCALL_ARG_COUNT), (26, 6));
    }
}
