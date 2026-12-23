//! `#[repr(C)]` argument/result structs and flag constants shared by the
//! kernel and user-mode programs.

use core::mem::{align_of, size_of};

/// Open a file read-only (default).
pub const O_RDONLY: u32 = 0;
/// Open a file write-only.
pub const O_WRONLY: u32 = 1;
/// Open a file read-write.
pub const O_RDWR: u32 = 2;
/// Access-mode mask (`O_RDONLY`/`O_WRONLY`/`O_RDWR`).
pub const O_ACCMODE: u32 = 3;
/// Create the file if it does not exist.
pub const O_CREATE: u32 = 1 << 8;
/// Truncate the file to zero length when opening for writing.
pub const O_TRUNC: u32 = 1 << 9;
/// Writes append at end of file.
pub const O_APPEND: u32 = 1 << 10;

/// Page may be read.
pub const PROT_READ: u32 = 1;
/// Page may be written.
pub const PROT_WRITE: u32 = 2;
/// Page may be executed.
pub const PROT_EXEC: u32 = 4;

/// Mapping is private (copy-on-write on fork).
pub const MAP_PRIVATE: u32 = 1;
/// Mapping is shared between parent and child.
pub const MAP_SHARED: u32 = 2;
/// Anonymous mapping (not backed by a file).
pub const MAP_ANONYMOUS: u32 = 4;
/// Map at exactly the requested address.
pub const MAP_FIXED: u32 = 8;

/// File kind: unknown/other.
pub const FT_UNKNOWN: u32 = 0;
/// Regular file.
pub const FT_FILE: u32 = 1;
/// Directory.
pub const FT_DIR: u32 = 2;
/// Character device (console, fb, input).
pub const FT_CHARDEV: u32 = 3;
/// Pipe endpoint.
pub const FT_PIPE: u32 = 4;

/// `SYS_STAT` result. `size` is the file size in bytes (0 for directories
/// and character devices), `mtime` is seconds since the Unix epoch (0 when
/// unknown), `kind` is one of `FT_*`, `mode` carries permission bits.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stat {
    pub size: u64,
    pub mtime: u64,
    pub kind: u32,
    pub mode: u32,
}

const _: () = {
    assert!(size_of::<Stat>() == 24);
    assert!(align_of::<Stat>() == 8);
};

/// `SYS_IOCTL` request: query the terminal size (`arg` points to a
/// [`TtySize`]).
pub const IOCTL_TTY_GETSIZE: u32 = 1;

/// Console geometry returned by [`IOCTL_TTY_GETSIZE`].
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TtySize {
    pub rows: u16,
    pub cols: u16,
}

const _: () = {
    assert!(size_of::<TtySize>() == 4);
    assert!(align_of::<TtySize>() == 2);
};

/// Two pipe descriptors written by `SYS_PIPE`: `[read_end, write_end]`.
pub type PipeFds = [i32; 2];

const _: () = {
    assert!(size_of::<PipeFds>() == 8);
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn struct_layout_is_stable() {
        assert_eq!(size_of::<Stat>(), 24);
        assert_eq!(align_of::<Stat>(), 8);
        assert_eq!(size_of::<TtySize>(), 4);
        assert_eq!(size_of::<PipeFds>(), 8);
    }

    #[test]
    fn flag_bits_do_not_collide() {
        assert_eq!(O_RDONLY & O_ACCMODE, 0);
        assert_eq!(O_WRONLY & O_ACCMODE, 1);
        assert_eq!(O_RDWR & O_ACCMODE, 2);
        assert_eq!(O_CREATE & O_ACCMODE, 0);
        assert_eq!(O_TRUNC & O_ACCMODE, 0);
        assert_eq!(O_APPEND & O_ACCMODE, 0);
        assert_eq!(PROT_READ & PROT_WRITE, 0);
        assert_eq!(PROT_READ & PROT_EXEC, 0);
        assert_eq!(PROT_WRITE & PROT_EXEC, 0);
        assert_eq!(MAP_PRIVATE & MAP_SHARED, 0);
        assert_eq!(MAP_ANONYMOUS & MAP_FIXED, 0);
        assert_eq!(IOCTL_TTY_GETSIZE, 1);
    }
}
