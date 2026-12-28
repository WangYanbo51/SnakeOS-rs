//! Stable error numbers and the `-errno` return convention.
//!
//! Values follow the traditional POSIX numbering (so they are familiar and
//! easy to look up), but the set is intentionally small: it contains the
//! errors the kernel can actually produce plus a few explicitly reserved
//! codes (see [`ALL`]). A syscall returns `-(errno)` as a
//! negative `i64` in `rax`; non-negative results are successes.
//!
//! Per-syscall error conditions (including path rules, `O_NONBLOCK` scope
//! and mount write policy) are specified in `docs/abi/syscalls.md`; error
//! codes are the ABI, and unknown errors are never invented by this crate
//! (see `MAX_ERRNO` for the `errno` numeric bound).
/// Error number carried negated in a syscall result.
pub type Errno = i32;

/// Exclusive upper bound on kernel-returned positive errno values (`-raw`
/// range accepted by [`error_of`] is `1..=MAX_ERRNO`).
const MAX_ERRNO: i32 = 4095;

/// Operation not permitted.
pub const EPERM: Errno = 1;
/// No such file or directory.
pub const ENOENT: Errno = 2;
/// No such process.
pub const ESRCH: Errno = 3;
/// Interrupted by a caught signal.
pub const EINTR: Errno = 4;
/// I/O error.
pub const EIO: Errno = 5;
/// Argument list too long (`exec` argv exceeds `MAX_ARGS` / `MAX_ARG_BYTES`).
pub const E2BIG: Errno = 7;
/// Exec format error (bad or unsupported ELF image).
pub const ENOEXEC: Errno = 8;
/// Bad file descriptor.
pub const EBADF: Errno = 9;
/// No child processes.
pub const ECHILD: Errno = 10;
/// Resource temporarily unavailable: non-blocking (`O_NONBLOCK`) read with
/// no data on `/dev/console`/`/dev/input`/pipe, or non-blocking pipe write on
/// a full pipe (see `docs/abi/syscalls.md`).
pub const EAGAIN: Errno = 11;
/// Out of memory.
pub const ENOMEM: Errno = 12;
/// Permission denied.
pub const EACCES: Errno = 13;
/// Bad address (user pointer failed validation).
pub const EFAULT: Errno = 14;
/// Resource busy.
pub const EBUSY: Errno = 16;
/// File exists.
pub const EEXIST: Errno = 17;
/// Not a directory.
pub const ENOTDIR: Errno = 20;
/// Is a directory (opening, executing or unlinking a directory).
pub const EISDIR: Errno = 21;
/// Invalid argument.
pub const EINVAL: Errno = 22;
/// Too many open files in the system (reserved: stage 7 has per-process fd
/// tables only and reports `EMFILE` when one is full).
pub const ENFILE: Errno = 23;
/// Too many open files in this process.
pub const EMFILE: Errno = 24;
/// Inappropriate ioctl for device / unknown ioctl request.
pub const ENOTTY: Errno = 25;
/// File too large (exceeds `RAMFS_MAX_FILE_BYTES` or filesystem limit).
pub const EFBIG: Errno = 27;
/// No space left on device.
pub const ENOSPC: Errno = 28;
/// Illegal seek (fd is a pipe, console or other non-seekable object).
pub const ESPIPE: Errno = 29;
/// Read-only filesystem.
pub const EROFS: Errno = 30;
/// Broken pipe (no readers).
pub const EPIPE: Errno = 32;
/// Result out of range.
pub const ERANGE: Errno = 34;
/// File name too long.
pub const ENAMETOOLONG: Errno = 36;
/// Function not implemented.
pub const ENOSYS: Errno = 38;
/// Directory not empty (reserved: stage 7 `SYS_UNLINK` does not remove
/// directories and returns `EISDIR` for any directory).
pub const ENOTEMPTY: Errno = 39;
/// Value too large for the data type.
pub const EOVERFLOW: Errno = 75;
/// Operation not supported.
pub const ENOTSUP: Errno = 95;
/// Operation timed out.
pub const ETIMEDOUT: Errno = 110;

/// Encode an errno as the negative syscall return value.
#[inline]
pub const fn neg(e: Errno) -> i64 {
    -(e as i64)
}

/// True when a raw syscall result is a valid error return (`-MAX_ERRNO..=-1`).
#[inline]
pub const fn is_error(raw: i64) -> bool {
    raw < 0 && raw >= -MAX_ERRNO as i64
}

/// Extract the errno from a raw syscall result, `None` for successes or
/// negative values outside `-MAX_ERRNO..=-1` (never panics or truncates).
#[inline]
pub const fn error_of(raw: i64) -> Option<Errno> {
    if is_error(raw) {
        Some((-raw) as Errno)
    } else {
        None
    }
}

/// Convert a raw syscall result into `Result<u64, Errno>`: non-negative
/// values become `Ok(value)`, `-MAX_ERRNO..=-1` become `Err(errno)`, and any
/// other negative value becomes `Err(EIO)` (never panics on `i64::MIN`).
#[inline]
pub const fn check(raw: i64) -> Result<u64, Errno> {
    if raw >= 0 {
        Ok(raw as u64)
    } else {
        match error_of(raw) {
            Some(e) => Err(e),
            None => Err(EIO),
        }
    }
}

/// Symbolic name of an errno (for kernel logs and user diagnostics).
pub const fn errno_name(e: Errno) -> &'static str {
    match e {
        EPERM => "EPERM",
        ENOENT => "ENOENT",
        ESRCH => "ESRCH",
        EINTR => "EINTR",
        EIO => "EIO",
        E2BIG => "E2BIG",
        ENOEXEC => "ENOEXEC",
        EBADF => "EBADF",
        ECHILD => "ECHILD",
        EAGAIN => "EAGAIN",
        ENOMEM => "ENOMEM",
        EACCES => "EACCES",
        EFAULT => "EFAULT",
        EBUSY => "EBUSY",
        EEXIST => "EEXIST",
        ENOTDIR => "ENOTDIR",
        EISDIR => "EISDIR",
        EINVAL => "EINVAL",
        ENFILE => "ENFILE",
        EMFILE => "EMFILE",
        ENOTTY => "ENOTTY",
        EFBIG => "EFBIG",
        ENOSPC => "ENOSPC",
        ESPIPE => "ESPIPE",
        EROFS => "EROFS",
        EPIPE => "EPIPE",
        ERANGE => "ERANGE",
        ENAMETOOLONG => "ENAMETOOLONG",
        ENOSYS => "ENOSYS",
        ENOTEMPTY => "ENOTEMPTY",
        EOVERFLOW => "EOVERFLOW",
        ENOTSUP => "ENOTSUP",
        ETIMEDOUT => "ETIMEDOUT",
        _ => "EUNKNOWN",
    }
}

/// Every defined errno: produced by the kernel or explicitly reserved (used
/// by the self-tests below).
pub const ALL: [Errno; 33] = [
    EPERM,
    ENOENT,
    ESRCH,
    EINTR,
    EIO,
    E2BIG,
    ENOEXEC,
    EBADF,
    ECHILD,
    EAGAIN,
    ENOMEM,
    EACCES,
    EFAULT,
    EBUSY,
    EEXIST,
    ENOTDIR,
    EISDIR,
    EINVAL,
    ENFILE,
    EMFILE,
    ENOTTY,
    EFBIG,
    ENOSPC,
    ESPIPE,
    EROFS,
    EPIPE,
    ERANGE,
    ENAMETOOLONG,
    ENOSYS,
    ENOTEMPTY,
    EOVERFLOW,
    ENOTSUP,
    ETIMEDOUT,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_error_values() {
        for &e in &ALL {
            let raw = neg(e);
            assert!(raw < 0);
            assert!(is_error(raw));
            assert_eq!(error_of(raw), Some(e));
            assert_eq!(check(raw), Err(e));
            assert_ne!(errno_name(e), "EUNKNOWN");
        }
    }

    #[test]
    fn success_values_pass_through() {
        assert!(!is_error(0));
        assert!(!is_error(4096));
        assert_eq!(error_of(0), None);
        assert_eq!(check(0), Ok(0));
        assert_eq!(check(12345), Ok(12345));
    }

    #[test]
    fn out_of_range_negative_raw_values_do_not_overflow_or_truncate() {
        assert!(!is_error(i64::MIN));
        assert_eq!(error_of(i64::MIN), None);
        assert_eq!(check(i64::MIN), Err(EIO));
        assert_eq!(error_of(-0x1_0000_0001), None);
        assert_eq!(check(-0x1_0000_0001), Err(EIO));
        assert_eq!(error_of(-4095), Some(4095));
        assert_eq!(error_of(-4096), None);
        assert_eq!(error_of(-1), Some(1));
        assert_eq!(check(0), Ok(0));
    }

    #[test]
    fn error_numbers_are_distinct() {
        for i in 0..ALL.len() {
            assert!(ALL[i] > 0);
            for j in (i + 1)..ALL.len() {
                assert_ne!(ALL[i], ALL[j]);
            }
        }
    }

    /// Frozen ABI values: changing any number is an ABI break (bump
    /// `USER_ABI_VERSION` and rebuild every user binary).
    #[test]
    fn error_numbers_are_frozen() {
        assert_eq!(EINTR, 4);
        assert_eq!(
            (
                EPERM, ENOENT, ESRCH, EIO, E2BIG, ENOEXEC, EBADF, ECHILD, EAGAIN, ENOMEM, EACCES,
                EFAULT,
            ),
            (1, 2, 3, 5, 7, 8, 9, 10, 11, 12, 13, 14),
        );
        assert_eq!(
            (EBUSY, EEXIST, ENOTDIR, EISDIR, EINVAL, ENFILE, EMFILE, ENOTTY, EFBIG, ENOSPC),
            (16, 17, 20, 21, 22, 23, 24, 25, 27, 28),
        );
        assert_eq!(
            (
                ESPIPE,
                EROFS,
                EPIPE,
                ERANGE,
                ENAMETOOLONG,
                ENOSYS,
                ENOTEMPTY,
                EOVERFLOW,
                ENOTSUP,
                ETIMEDOUT,
            ),
            (29, 30, 32, 34, 36, 38, 39, 75, 95, 110),
        );
    }
}
