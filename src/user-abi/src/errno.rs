//! Stable error numbers and the `-errno` return convention.
//!
//! Values follow the traditional POSIX numbering (so they are familiar and
//! easy to look up), but the set is intentionally small: only errors the
//! kernel can actually produce are defined. A syscall returns `-(errno)` as a
//! negative `i64` in `rax`; non-negative results are successes.

/// Error number carried negated in a syscall result.
pub type Errno = i32;

/// Operation not permitted.
pub const EPERM: Errno = 1;
/// No such file or directory.
pub const ENOENT: Errno = 2;
/// I/O error.
pub const EIO: Errno = 5;
/// Bad file descriptor.
pub const EBADF: Errno = 9;
/// No child processes.
pub const ECHILD: Errno = 10;
/// Try again (non-blocking / empty pipe would block).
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
/// Is a directory.
pub const EISDIR: Errno = 21;
/// Invalid argument.
pub const EINVAL: Errno = 22;
/// Too many open files in the system.
pub const ENFILE: Errno = 23;
/// Too many open files in this process.
pub const EMFILE: Errno = 24;
/// No space left on device.
pub const ENOSPC: Errno = 28;
/// Broken pipe (no readers).
pub const EPIPE: Errno = 32;
/// Result out of range.
pub const ERANGE: Errno = 34;
/// File name too long.
pub const ENAMETOOLONG: Errno = 36;
/// Function not implemented.
pub const ENOSYS: Errno = 38;
/// Directory not empty.
pub const ENOTEMPTY: Errno = 39;
/// Value too large for the data type.
pub const EOVERFLOW: Errno = 75;
/// Operation timed out.
pub const ETIMEDOUT: Errno = 110;

/// Encode an errno as the negative syscall return value.
#[inline]
pub const fn neg(e: Errno) -> i64 {
    -(e as i64)
}

/// True when a raw syscall result is an error (`-errno`).
#[inline]
pub const fn is_error(raw: i64) -> bool {
    raw < 0
}

/// Extract the errno from a raw syscall result, if it is an error.
#[inline]
pub const fn error_of(raw: i64) -> Option<Errno> {
    if raw < 0 {
        Some(-raw as Errno)
    } else {
        None
    }
}

/// Convert a raw syscall result into `Result<u64, Errno>`.
#[inline]
pub const fn check(raw: i64) -> Result<u64, Errno> {
    if raw < 0 {
        Err(-raw as Errno)
    } else {
        Ok(raw as u64)
    }
}

/// Symbolic name of an errno (for kernel logs and user diagnostics).
pub const fn errno_name(e: Errno) -> &'static str {
    match e {
        EPERM => "EPERM",
        ENOENT => "ENOENT",
        EIO => "EIO",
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
        ENOSPC => "ENOSPC",
        EPIPE => "EPIPE",
        ERANGE => "ERANGE",
        ENAMETOOLONG => "ENAMETOOLONG",
        ENOSYS => "ENOSYS",
        ENOTEMPTY => "ENOTEMPTY",
        EOVERFLOW => "EOVERFLOW",
        ETIMEDOUT => "ETIMEDOUT",
        _ => "EUNKNOWN",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_error_values() {
        for &e in &[
            EPERM,
            ENOENT,
            EIO,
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
            ENOSPC,
            EPIPE,
            ERANGE,
            ENAMETOOLONG,
            ENOSYS,
            ENOTEMPTY,
            EOVERFLOW,
            ETIMEDOUT,
        ] {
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
    fn error_numbers_are_distinct() {
        let all = [
            EPERM,
            ENOENT,
            EIO,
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
            ENOSPC,
            EPIPE,
            ERANGE,
            ENAMETOOLONG,
            ENOSYS,
            ENOTEMPTY,
            EOVERFLOW,
            ETIMEDOUT,
        ];
        for i in 0..all.len() {
            assert!(all[i] > 0);
            for j in (i + 1)..all.len() {
                assert_ne!(all[i], all[j]);
            }
        }
    }
}
