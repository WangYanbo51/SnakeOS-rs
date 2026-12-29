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
/// Fail if the destination exists. Requires O_CREATE.
pub const O_EXCL: u32 = 1 << 13;
/// Truncate the file to zero length when opening for writing.
pub const O_TRUNC: u32 = 1 << 9;
/// Writes append at end of file (requires write access; `SYS_OPEN` returns
/// `-EINVAL` with `O_RDONLY`).
pub const O_APPEND: u32 = 1 << 10;
/// Close this descriptor on a successful `SYS_EXEC`; set at `SYS_OPEN` or
/// `SYS_PIPE` `flags` (and changeable later via `SYS_FCNTL` `F_SETFD`).
pub const O_CLOEXEC: u32 = 1 << 11;
/// Non-blocking mode (`-EAGAIN` on `SYS_READ` from `/dev/console`,
/// `/dev/input` or pipes with no data, and on `SYS_WRITE` to a full pipe);
/// set at `SYS_OPEN` or `SYS_PIPE` flags (both pipe ends) and changeable per
/// open file description via `SYS_FCNTL` `F_SETFL`. Details: `docs/abi/syscalls.md`.
pub const O_NONBLOCK: u32 = 1 << 12;

/// `SYS_FCNTL` `cmd`: read descriptor flags (`O_CLOEXEC`).
pub const F_GETFD: u32 = 1;
/// `SYS_FCNTL` `cmd`: set descriptor flags from `arg` (`O_CLOEXEC` only).
pub const F_SETFD: u32 = 2;
/// `SYS_FCNTL` `cmd`: read open file description status flags.
pub const F_GETFL: u32 = 3;
/// `SYS_FCNTL` `cmd`: set status flags from `arg` (`O_NONBLOCK` only).
pub const F_SETFL: u32 = 4;

/// `SYS_LSEEK` whence: offset from the start of the file.
pub const SEEK_SET: u32 = 0;
/// `SYS_LSEEK` whence: offset from the current position.
pub const SEEK_CUR: u32 = 1;
/// `SYS_LSEEK` whence: offset from the end of the file.
pub const SEEK_END: u32 = 2;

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

/// `Stat.mode` for a regular file (`0o644`).
pub const MODE_FILE: u32 = 0o644;
/// `Stat.mode` for a directory (`0o755`).
pub const MODE_DIR: u32 = 0o755;
/// `Stat.mode` for a character device (`0o600`).
pub const MODE_CHARDEV: u32 = 0o600;
/// `Stat.mode` for a pipe endpoint (`0o600`).
pub const MODE_PIPE: u32 = 0o600;

/// `SYS_STAT` / `SYS_FSTAT` result. `size` is the file size in bytes (0 for
/// directories and character devices), `mtime` is seconds since the Unix
/// epoch (0 when unknown), `kind` is one of `FT_*`, and `mode` uses inode bits on tmp.
/// Fixed mounts retain the legacy defaults by
/// `kind` (`FT_FILE` -> [`MODE_FILE`], `FT_DIR` -> [`MODE_DIR`],
/// `FT_CHARDEV` -> [`MODE_CHARDEV`], `FT_PIPE` -> [`MODE_PIPE`],
/// `FT_UNKNOWN` -> 0): these bits do not encode the caller-specific access policy.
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

/// Extended path metadata. Identity is local to a live object on this mount.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Statx {
    pub size: u64,
    pub inode: u64,
    pub mount_id: u32,
    pub kind: u32,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub reserved: u32,
}

impl Statx {
    pub fn same_file(&self, other: &Self) -> bool {
        self.mount_id == other.mount_id && self.inode == other.inode
    }
}

const _: () = {
    assert!(size_of::<Statx>() == 40);
    assert!(align_of::<Statx>() == 8);
};

/// A direct child of a directory. Name bytes after name_len are zero.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dirent {
    pub size: u64,
    pub kind: u32,
    pub name_len: u32,
    pub name: [u8; 256],
}

impl Dirent {
    pub const fn empty() -> Self {
        Self {
            size: 0,
            kind: FT_UNKNOWN,
            name_len: 0,
            name: [0; 256],
        }
    }

    pub fn name(&self) -> &[u8] {
        &self.name[..(self.name_len as usize).min(self.name.len())]
    }
}

const _: () = {
    assert!(size_of::<Dirent>() == 272);
    assert!(align_of::<Dirent>() == 8);
};

/// Two pipe descriptors written by `SYS_PIPE`: `[read_end, write_end]`.
pub type PipeFds = [i32; 2];

const _: () = {
    assert!(size_of::<PipeFds>() == 8);
};

/// Compute before committing the new open-file offset. The signed return
/// register reserves every negative value for errors.
pub const fn seek_position(
    current: u64,
    size: u64,
    offset: i64,
    whence: u32,
) -> Result<i64, crate::Errno> {
    let base = match whence {
        SEEK_SET => 0,
        SEEK_CUR => current,
        SEEK_END => size,
        _ => return Err(crate::errno::EINVAL),
    };
    let pos = base as i128 + offset as i128;
    if pos < 0 {
        Err(crate::errno::EINVAL)
    } else if pos > i64::MAX as i128 {
        Err(crate::errno::EOVERFLOW)
    } else {
        Ok(pos as i64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errno::{EINVAL, EOVERFLOW};

    #[test]
    fn seek_return_range() {
        assert_eq!(seek_position(9, 5, i64::MAX, SEEK_SET), Ok(i64::MAX));
        assert_eq!(
            seek_position(i64::MAX as u64, 5, 1, SEEK_CUR),
            Err(EOVERFLOW)
        );
        assert_eq!(seek_position(0, u64::MAX, i64::MIN, SEEK_END), Ok(i64::MAX));
        assert_eq!(seek_position(0, 5, -6, SEEK_END), Err(EINVAL));
        assert_eq!(seek_position(0, 5, 0, 3), Err(EINVAL));
    }
}

/// Nonblocking advisory locks, owned by an open description.
pub const LOCK_UN: u32 = 0;
pub const LOCK_SH: u32 = 1;
pub const LOCK_EX: u32 = 2;
