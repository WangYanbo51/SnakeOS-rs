//! Syscall numbers, the register-level calling convention and stability tags.
//!
//! Semantic authority: per-syscall arguments, return values, error conditions,
//! character mapping, pointer safety rules and ELF ABI note format are
//! specified in `docs/abi/syscalls.md` and `docs/abi/arch/x86_64.md`; this file
//! owns the numeric encodings and typed register signatures and keeps rustdoc summaries short to avoid
//! duplicated semantics (U-7).
//!
//! Convention (x86-64 `SYSCALL`/`SYSRET`):
//!
//! - number in `rax`; arguments in `rdi`, `rsi`, `rdx`, `r10`, `r8`, `r9`;
//! - result in `rax`: `>= 0` on success, `-(errno)` on failure ([`crate::errno`]);
//! - `rcx` and `r11` are clobbered by hardware; other registers and FPU/SSE
//!   state are preserved; `DF` is 0, `IF` is set on return, `fs`/`gs` zero;
//! - [`SYSCALLS`] lists the argument kinds in register order. `U8`, `U32`
//!   and `I32` ignore high bits. `I64`, `U64` and `Ptr` use all 64 bits.
//!   For example, `ioctl.arg` is a pointer, while `fcntl.arg` is a `U32`.
//! - user copies check VMA permissions, resolve demand-zero and COW, then
//!   check effective user access. See the short transfer rules in syscalls.md.
//! - ABI v1 calls used by libc are [`Stability::Stable`]
//!   (`docs/abi/README.md` gives the promotion rules).

/// Number of arguments the calling convention carries in registers.
pub const SYSCALL_ARG_COUNT: usize = 6;

/// Stability level of an ABI interface (`docs/abi/README.md`).
///
/// * [`Stability::Stable`] — backwards compatible; user programs may depend
///   on it and changes require a new interface plus a `USER_ABI_VERSION`
///   bump.
/// * [`Stability::Testing`] — specified, possibly unimplemented, but may still change;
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

/// Register decoding only. Ptr is a full-width user address, never a Rust reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArgKind {
    U8,
    U32,
    I32,
    U64,
    I64,
    Ptr,
}

/// Descriptive metadata, not a structure passed across the syscall boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Syscall {
    pub nr: u64,
    pub name: &'static str,
    pub stability: Stability,
    pub args: &'static [ArgKind],
}

macro_rules! define_syscalls {
    ($($nr:literal => $id:ident, $name:literal, $level:ident, ($($arg:ident: $ty:ident),*);)+) => {
        $(
            #[doc = concat!("`", $name, "(", stringify!($($arg: $ty),*), ")`. See docs/abi/syscalls.md.")]
            pub const $id: u64 = $nr;
        )+

        pub const SYSCALLS: &[Syscall] = &[
            $(Syscall {
                nr: $id, name: $name, stability: Stability::$level,
                args: &[$(ArgKind::$ty),*],
            },)+
        ];
    };
}

// Numbers are explicit so reordering a line cannot renumber the ABI.
define_syscalls! {
    1 => SYS_YIELD, "yield", Stable, ();
    2 => SYS_EXIT, "exit", Stable, (code: U8);
    3 => SYS_GETPID, "getpid", Stable, ();
    4 => SYS_SLEEP_MS, "sleep_ms", Stable, (ms: I64);
    5 => SYS_WRITE, "write", Stable, (fd: I32, buf: Ptr, len: U64);
    6 => SYS_READ, "read", Stable, (fd: I32, buf: Ptr, len: U64);
    7 => SYS_OPEN, "open", Stable, (path: Ptr, path_len: U64, flags: U32);
    8 => SYS_CLOSE, "close", Stable, (fd: I32);
    9 => SYS_STAT, "stat", Stable, (path: Ptr, path_len: U64, stat: Ptr);
    10 => SYS_BRK, "brk", Stable, (addr: Ptr);
    11 => SYS_MMAP, "mmap", Stable, (addr: Ptr, len: U64, prot: U32, flags: U32);
    12 => SYS_MUNMAP, "munmap", Stable, (addr: Ptr, len: U64);
    13 => SYS_FORK, "fork", Stable, ();
    14 => SYS_EXEC, "exec", Stable, (path: Ptr, path_len: U64, argv: Ptr, argc: U64);
    15 => SYS_WAIT, "wait", Stable, (pid: I64, status: Ptr);
    16 => SYS_KILL, "kill", Stable, (pid: I64);
    17 => SYS_PIPE, "pipe", Stable, (fds: Ptr, flags: U32);
    18 => SYS_IOCTL, "ioctl", Stable, (fd: I32, request: U32, arg: Ptr);
    19 => SYS_TIME_MS, "time_ms", Stable, (clock_id: U32);
    20 => SYS_DUP2, "dup2", Stable, (oldfd: I32, newfd: I32);
    21 => SYS_LSEEK, "lseek", Stable, (fd: I32, offset: I64, whence: U32);
    22 => SYS_FSYNC, "fsync", Stable, (fd: I32);
    23 => SYS_UNLINK, "unlink", Stable, (path: Ptr, path_len: U64);
    24 => SYS_MKDIR, "mkdir", Stable, (path: Ptr, path_len: U64);
    25 => SYS_FSTAT, "fstat", Stable, (fd: I32, stat: Ptr);
    26 => SYS_POLL, "poll", Stable, (fds: Ptr, nfds: U64, timeout_ms: I64);
    27 => SYS_FCNTL, "fcntl", Stable, (fd: I32, cmd: U32, arg: U32);
    28 => SYS_READDIR, "readdir", Stable, (path: Ptr, path_len: U64, start: U64, entries: Ptr, count: U64);
    29 => SYS_STATX, "statx", Stable, (path: Ptr, path_len: U64, statx: Ptr);
    30 => SYS_LINK, "link", Stable, (old: Ptr, old_len: U64, new: Ptr, new_len: U64);
    31 => SYS_RENAME, "rename", Stable, (old: Ptr, old_len: U64, new: Ptr, new_len: U64);
    32 => SYS_FLOCK, "flock", Stable, (fd: I32, mode: U32);
    33 => SYS_MMAP_FILE, "mmap_file", Stable, (fd: I32, offset: U64, len: U64, prot: U32);
    34 => SYS_CHDIR, "chdir", Stable, (path: Ptr, path_len: U64);
    35 => SYS_GETCWD, "getcwd", Stable, (buf: Ptr, len: U64);
    36 => SYS_EXECVE, "execve", Stable, (path: Ptr, path_len: U64, argv: Ptr, argc: U64, envp: Ptr, envc: U64);
    37 => SYS_SETSID, "setsid", Stable, ();
    38 => SYS_GETPGID, "getpgid", Stable, ();
    39 => SYS_FORKPG, "forkpg", Stable, (pgid: I64);
    40 => SYS_TCSETPGRP, "tcsetpgrp", Stable, (pgid: I64);
    41 => SYS_SIGNAL, "signal", Stable, (target: I64, sig: I32);
    42 => SYS_TRY_WAIT, "try_wait", Stable, (pid: I64, status: Ptr);
    43 => SYS_SIGACTION, "sigaction", Stable, (sig: I32, handler: Ptr, entry: Ptr);
    44 => SYS_SIGMASK, "sigmask", Stable, (mask: U64);
    45 => SYS_SIGRETURN, "sigreturn", Stable, ();
    46 => SYS_GETTID, "gettid", Stable, ();
    47 => SYS_THREAD_CREATE, "thread_create", Stable, (entry: Ptr, stack_top: Ptr, tls: Ptr, arg: U64, data: U64);
    48 => SYS_THREAD_EXIT, "thread_exit", Stable, (code: U32);
    49 => SYS_THREAD_JOIN, "thread_join", Stable, (tid: U64);
    50 => SYS_SET_TLS, "set_tls", Stable, (base: Ptr);
    51 => SYS_FUTEX_WAIT, "futex_wait", Stable, (addr: Ptr, expected: U32, timeout_ms: I64);
    52 => SYS_FUTEX_WAKE, "futex_wake", Stable, (addr: Ptr, count: U32);
    53 => SYS_FUTEX_CANCEL, "futex_cancel", Stable, (tid: U64);
    54 => SYS_GETRANDOM, "getrandom", Stable, (buf: Ptr, len: U64);
    55 => SYS_GETRLIMIT, "getrlimit", Stable, (resource: U32);
    56 => SYS_SETRLIMIT, "setrlimit", Stable, (resource: U32, limit: U64);
    57 => SYS_CHANNEL, "channel", Stable, (fds: Ptr, flags: U32);
    58 => SYS_SEND_FD, "send_fd", Stable, (channel: I32, fd: I32);
    59 => SYS_RECV_FD, "recv_fd", Stable, (channel: I32);
    60 => SYS_SHM_CREATE, "shm_create", Stable, (len: U64);
    61 => SYS_GETUID, "getuid", Stable, ();
    62 => SYS_GETGID, "getgid", Stable, ();
    63 => SYS_SETUID, "setuid", Stable, (uid: U32);
    64 => SYS_CHMOD, "chmod", Stable, (path: Ptr, path_len: U64, mode: U32);
    65 => SYS_CHOWN, "chown", Stable, (path: Ptr, path_len: U64, uid: U32, gid: U32);
}

pub const SYSCALL_MAX: u64 = SYSCALLS.len() as u64;

const _: () = {
    let mut i = 0;
    while i < SYSCALLS.len() {
        assert!(SYSCALLS[i].nr == i as u64 + 1);
        assert!(SYSCALLS[i].args.len() <= SYSCALL_ARG_COUNT);
        i += 1;
    }
};

/// Resolve a raw register value without truncation.
pub const fn lookup(nr: u64) -> Option<&'static Syscall> {
    if nr == 0 || nr > SYSCALL_MAX {
        return None;
    }
    Some(&SYSCALLS[(nr - 1) as usize])
}

pub const fn syscall_stability(nr: u64) -> Option<Stability> {
    match lookup(nr) {
        Some(spec) => Some(spec.stability),
        None => None,
    }
}

pub const fn syscall_name(nr: u64) -> &'static str {
    match lookup(nr) {
        Some(spec) => spec.name,
        None => "unknown",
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
    fn argument_widths_and_unknown_numbers() {
        use ArgKind::*;
        assert_eq!(lookup(u64::MAX), None);
        assert_eq!(lookup(1 << 32 | SYS_READ), None);
        assert_eq!(lookup(SYS_READ).unwrap().args, &[I32, Ptr, U64]);
        assert_eq!(lookup(SYS_IOCTL).unwrap().args, &[I32, U32, Ptr]);
        assert_eq!(lookup(SYS_FCNTL).unwrap().args, &[I32, U32, U32]);
        assert_eq!(lookup(SYS_POLL).unwrap().args, &[Ptr, U64, I64]);
        assert_eq!(lookup(SYS_LSEEK).unwrap().args, &[I32, I64, U32]);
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

    /// ABI v1 calls are stable. Undefined numbers
    /// have no stability. Promoting a syscall must update `docs/abi/` in the
    /// same change (guarded by `scripts/check_abi_docs.py`).
    #[test]
    fn every_defined_syscall_has_a_stability() {
        for nr in 1..=SYSCALL_MAX {
            assert_eq!(syscall_stability(nr), Some(Stability::Stable));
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
        assert_eq!(
            (SYS_READDIR, SYS_STATX, SYSCALL_MAX, SYSCALL_ARG_COUNT),
            (28, 29, 65, 6)
        );
    }
}
