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
/// Writes append at end of file (requires write access; `SYS_OPEN` returns
/// `-EINVAL` with `O_RDONLY`).
pub const O_APPEND: u32 = 1 << 10;
/// Close this descriptor on a successful `SYS_EXEC` (the kernel closes
/// `O_CLOEXEC` descriptors while replacing the image; there is no `fcntl` in
/// stage 7, so the flag can only be set at `SYS_OPEN` or in `SYS_PIPE`
/// flags).
pub const O_CLOEXEC: u32 = 1 << 11;
/// Non-blocking mode: `SYS_READ`/`SYS_WRITE` on `/dev/console`, `/dev/input`
/// and pipes return `-EAGAIN` instead of blocking when no data is available
/// (read) or no space is available (write); set at `SYS_OPEN` or (for both
/// pipe ends) in `SYS_PIPE` flags; `SYS_POLL` can be used to wait for
/// readiness on several descriptors at once.
pub const O_NONBLOCK: u32 = 1 << 12;

/// `SYS_LSEEK` whence: offset from the start of the file.
pub const SEEK_SET: u32 = 0;
/// `SYS_LSEEK` whence: offset from the current position.
pub const SEEK_CUR: u32 = 1;
/// `SYS_LSEEK` whence: offset from the end of the file.
pub const SEEK_END: u32 = 2;

/// `SYS_TIME_MS` clock id: milliseconds since boot.
pub const CLOCK_MONOTONIC: u32 = 0;
/// `SYS_TIME_MS` clock id: milliseconds since the Unix epoch (`SYS_TIME_MS`
/// returns `-ENOSYS` for this clock when the RTC is unavailable).
pub const CLOCK_REALTIME: u32 = 1;

/// Page may be read.
pub const PROT_READ: u32 = 1;
/// Page may be written.
pub const PROT_WRITE: u32 = 2;
/// Page may be executed.
pub const PROT_EXEC: u32 = 4;

/// Mapping is private (copy-on-write on fork); exactly one of `MAP_PRIVATE`
/// and `MAP_SHARED` must be set for `SYS_MMAP`.
pub const MAP_PRIVATE: u32 = 1;
/// Mapping is shared between parent and child (same physical pages after
/// `SYS_FORK`; unmapping in one process leaves the other mapped).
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
/// epoch (0 when unknown), `kind` is one of `FT_*`, and `mode` is fixed by
/// `kind` (`FT_FILE` -> [`MODE_FILE`], `FT_DIR` -> [`MODE_DIR`],
/// `FT_CHARDEV` -> [`MODE_CHARDEV`], `FT_PIPE` -> [`MODE_PIPE`],
/// `FT_UNKNOWN` -> 0): SnakeOS has no uid/permission model in stage 7.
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

// ---------------------------------------------------------------------------
// /dev/input events (SYS_READ returns whole InputEvent records)
// ---------------------------------------------------------------------------

/// Keyboard key event: `code` is a USB HID keyboard/keypad usage from page
/// 0x07 (`0x04..=0xE7`, the same model as the kernel `input::Key`),
/// `value` is 1 for press and 0 for release, `min`/`max` are 0.
pub const EV_KEY: u32 = 1;
/// Pointer button event: `code` is `BTN_LEFT`/`BTN_RIGHT`/`BTN_MIDDLE`,
/// `value` is 1 for press and 0 for release.
pub const EV_BUTTON: u32 = 2;
/// Relative pointer motion: `code` is `REL_X`/`REL_Y`, `value` is the signed
/// delta.
pub const EV_REL: u32 = 3;
/// Absolute pointer axis: `code` is `ABS_X`/`ABS_Y`, `value` is the position
/// in the device's logical range `min..=max` (0..=x_max / 0..=y_max).
pub const EV_ABS: u32 = 4;

/// Left mouse button.
pub const BTN_LEFT: u32 = 1;
/// Right mouse button.
pub const BTN_RIGHT: u32 = 2;
/// Middle mouse button.
pub const BTN_MIDDLE: u32 = 3;

/// Relative X axis.
pub const REL_X: u32 = 1;
/// Relative Y axis.
pub const REL_Y: u32 = 2;

/// Absolute X axis.
pub const ABS_X: u32 = 1;
/// Absolute Y axis.
pub const ABS_Y: u32 = 2;

/// Event came from the PS/2 controller.
pub const SRC_PS2: u32 = 1;
/// Event came from a USB HID device.
pub const SRC_USB: u32 = 2;

/// One `/dev/input` record (24 bytes). `SYS_READ` on `/dev/input` blocks until
/// at least one record is available and returns whole records only (`len`
/// must be at least 24, otherwise `-EINVAL`; `len` is rounded down to a
/// multiple of the record size); `min`/`max` are zero for kinds that do not
/// use them.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputEvent {
    pub kind: u32,
    pub code: u32,
    pub value: i32,
    pub min: i32,
    pub max: i32,
    pub source: u32,
}

const _: () = {
    assert!(size_of::<InputEvent>() == 24);
    assert!(align_of::<InputEvent>() == 4);
};

// ---------------------------------------------------------------------------
// SYS_POLL: readiness on several descriptors at once
// ---------------------------------------------------------------------------

/// `SYS_POLL` event: data is available to read (for a pipe read end this
/// includes data still buffered after the writers closed).
pub const POLLIN: u16 = 0x001;
/// `SYS_POLL` event: space is available to write.
pub const POLLOUT: u16 = 0x004;
/// `SYS_POLL` result bit: error condition (e.g. a pipe write end with no
/// readers).
pub const POLLERR: u16 = 0x008;
/// `SYS_POLL` result bit: hang-up (a pipe read end after all write ends were
/// closed); reported regardless of the requested `events`.
pub const POLLHUP: u16 = 0x010;
/// `SYS_POLL` result bit: the descriptor is not open (or out of range);
/// reported regardless of the requested `events`.
pub const POLLNVAL: u16 = 0x020;

/// One `SYS_POLL` entry (8 bytes, no padding). The caller fills `fd`
/// (negative means "ignore this entry") and `events` (a mask of `POLLIN` /
/// `POLLOUT`; unknown bits are ignored); the kernel only writes `revents`
/// with the ready/error bits and preserves `fd`/`events`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PollFd {
    pub fd: i32,
    pub events: u16,
    pub revents: u16,
}

const _: () = {
    assert!(size_of::<PollFd>() == 8);
    assert!(align_of::<PollFd>() == 4);
};

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::offset_of;

    #[test]
    fn struct_layout_is_stable() {
        assert_eq!(size_of::<Stat>(), 24);
        assert_eq!(align_of::<Stat>(), 8);
        assert_eq!(size_of::<TtySize>(), 4);
        assert_eq!(size_of::<PipeFds>(), 8);
        assert_eq!(size_of::<InputEvent>(), 24);
        assert_eq!(align_of::<InputEvent>(), 4);
        assert_eq!(size_of::<PollFd>(), 8);
        assert_eq!(align_of::<PollFd>(), 4);
    }

    #[test]
    fn struct_field_offsets_are_frozen() {
        assert_eq!(offset_of!(Stat, size), 0);
        assert_eq!(offset_of!(Stat, mtime), 8);
        assert_eq!(offset_of!(Stat, kind), 16);
        assert_eq!(offset_of!(Stat, mode), 20);
        assert_eq!(offset_of!(TtySize, rows), 0);
        assert_eq!(offset_of!(TtySize, cols), 2);
        assert_eq!(offset_of!(InputEvent, kind), 0);
        assert_eq!(offset_of!(InputEvent, code), 4);
        assert_eq!(offset_of!(InputEvent, value), 8);
        assert_eq!(offset_of!(InputEvent, min), 12);
        assert_eq!(offset_of!(InputEvent, max), 16);
        assert_eq!(offset_of!(InputEvent, source), 20);
        assert_eq!(offset_of!(PollFd, fd), 0);
        assert_eq!(offset_of!(PollFd, events), 4);
        assert_eq!(offset_of!(PollFd, revents), 6);
    }

    #[test]
    fn flag_bits_do_not_collide() {
        assert_eq!(O_RDONLY & O_ACCMODE, 0);
        assert_eq!(O_WRONLY & O_ACCMODE, 1);
        assert_eq!(O_RDWR & O_ACCMODE, 2);
        assert_eq!(O_CREATE & O_ACCMODE, 0);
        assert_eq!(O_TRUNC & O_ACCMODE, 0);
        assert_eq!(O_APPEND & O_ACCMODE, 0);
        assert_eq!(O_CLOEXEC & O_ACCMODE, 0);
        assert_eq!(O_NONBLOCK & O_ACCMODE, 0);
        assert_eq!(O_CREATE & O_TRUNC, 0);
        assert_eq!(O_CREATE & O_APPEND, 0);
        assert_eq!(O_CREATE & O_CLOEXEC, 0);
        assert_eq!(O_CREATE & O_NONBLOCK, 0);
        assert_eq!(O_TRUNC & O_APPEND, 0);
        assert_eq!(O_TRUNC & O_CLOEXEC, 0);
        assert_eq!(O_TRUNC & O_NONBLOCK, 0);
        assert_eq!(O_APPEND & O_CLOEXEC, 0);
        assert_eq!(O_APPEND & O_NONBLOCK, 0);
        assert_eq!(O_CLOEXEC & O_NONBLOCK, 0);
        assert_eq!(PROT_READ & PROT_WRITE, 0);
        assert_eq!(PROT_READ & PROT_EXEC, 0);
        assert_eq!(PROT_WRITE & PROT_EXEC, 0);
        assert_eq!(MAP_PRIVATE & MAP_SHARED, 0);
        assert_eq!(MAP_ANONYMOUS & MAP_FIXED, 0);
        assert_eq!(POLLIN & POLLOUT, 0);
        assert_eq!(POLLIN & POLLERR, 0);
        assert_eq!(POLLIN & POLLHUP, 0);
        assert_eq!(POLLIN & POLLNVAL, 0);
        assert_eq!(POLLOUT & POLLERR, 0);
        assert_eq!(POLLOUT & POLLHUP, 0);
        assert_eq!(POLLOUT & POLLNVAL, 0);
        assert_eq!(POLLERR & POLLHUP, 0);
        assert_eq!(POLLERR & POLLNVAL, 0);
        assert_eq!(POLLHUP & POLLNVAL, 0);
        assert_eq!(IOCTL_TTY_GETSIZE, 1);
    }

    /// Frozen ABI values: changing any value is an ABI break.
    #[test]
    fn flag_and_kind_values_are_frozen() {
        assert_eq!(
            (
                O_RDONLY, O_WRONLY, O_RDWR, O_ACCMODE, O_CREATE, O_TRUNC, O_APPEND, O_CLOEXEC,
                O_NONBLOCK
            ),
            (0, 1, 2, 3, 1 << 8, 1 << 9, 1 << 10, 1 << 11, 1 << 12),
        );
        assert_eq!((SEEK_SET, SEEK_CUR, SEEK_END), (0, 1, 2));
        assert_eq!((CLOCK_MONOTONIC, CLOCK_REALTIME), (0, 1));
        assert_eq!((PROT_READ, PROT_WRITE, PROT_EXEC), (1, 2, 4));
        assert_eq!(
            (MAP_PRIVATE, MAP_SHARED, MAP_ANONYMOUS, MAP_FIXED),
            (1, 2, 4, 8),
        );
        assert_eq!(
            (FT_UNKNOWN, FT_FILE, FT_DIR, FT_CHARDEV, FT_PIPE),
            (0, 1, 2, 3, 4),
        );
        assert_eq!(
            (MODE_FILE, MODE_DIR, MODE_CHARDEV, MODE_PIPE),
            (0o644, 0o755, 0o600, 0o600),
        );
        assert_eq!(IOCTL_TTY_GETSIZE, 1);
        assert_eq!((EV_KEY, EV_BUTTON, EV_REL, EV_ABS), (1, 2, 3, 4),);
        assert_eq!((BTN_LEFT, BTN_RIGHT, BTN_MIDDLE), (1, 2, 3));
        assert_eq!((REL_X, REL_Y, ABS_X, ABS_Y), (1, 2, 1, 2));
        assert_eq!((SRC_PS2, SRC_USB), (1, 2));
        assert_eq!(
            (POLLIN, POLLOUT, POLLERR, POLLHUP, POLLNVAL),
            (0x001, 0x004, 0x008, 0x010, 0x020),
        );
    }
}
