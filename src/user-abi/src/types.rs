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
/// 0x07 (`KEY_*` constants below), `value` is 1 for press and 0 for release,
/// `min`/`max` are 0.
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

// Keyboard key codes for `InputEvent.code` (`EV_KEY`): USB HID usage page 0x07.
pub const KEY_A: u32 = 0x04;
pub const KEY_B: u32 = 0x05;
pub const KEY_C: u32 = 0x06;
pub const KEY_D: u32 = 0x07;
pub const KEY_E: u32 = 0x08;
pub const KEY_F: u32 = 0x09;
pub const KEY_G: u32 = 0x0A;
pub const KEY_H: u32 = 0x0B;
pub const KEY_I: u32 = 0x0C;
pub const KEY_J: u32 = 0x0D;
pub const KEY_K: u32 = 0x0E;
pub const KEY_L: u32 = 0x0F;
pub const KEY_M: u32 = 0x10;
pub const KEY_N: u32 = 0x11;
pub const KEY_O: u32 = 0x12;
pub const KEY_P: u32 = 0x13;
pub const KEY_Q: u32 = 0x14;
pub const KEY_R: u32 = 0x15;
pub const KEY_S: u32 = 0x16;
pub const KEY_T: u32 = 0x17;
pub const KEY_U: u32 = 0x18;
pub const KEY_V: u32 = 0x19;
pub const KEY_W: u32 = 0x1A;
pub const KEY_X: u32 = 0x1B;
pub const KEY_Y: u32 = 0x1C;
pub const KEY_Z: u32 = 0x1D;
pub const KEY_DIGIT1: u32 = 0x1E;
pub const KEY_DIGIT2: u32 = 0x1F;
pub const KEY_DIGIT3: u32 = 0x20;
pub const KEY_DIGIT4: u32 = 0x21;
pub const KEY_DIGIT5: u32 = 0x22;
pub const KEY_DIGIT6: u32 = 0x23;
pub const KEY_DIGIT7: u32 = 0x24;
pub const KEY_DIGIT8: u32 = 0x25;
pub const KEY_DIGIT9: u32 = 0x26;
pub const KEY_DIGIT0: u32 = 0x27;
pub const KEY_ENTER: u32 = 0x28;
pub const KEY_ESC: u32 = 0x29;
pub const KEY_BACKSPACE: u32 = 0x2A;
pub const KEY_TAB: u32 = 0x2B;
pub const KEY_SPACE: u32 = 0x2C;
pub const KEY_MINUS: u32 = 0x2D;
pub const KEY_EQUAL: u32 = 0x2E;
pub const KEY_LEFT_BRACKET: u32 = 0x2F;
pub const KEY_RIGHT_BRACKET: u32 = 0x30;
pub const KEY_BACKSLASH: u32 = 0x31;
pub const KEY_NON_US_HASH: u32 = 0x32;
pub const KEY_SEMICOLON: u32 = 0x33;
pub const KEY_APOSTROPHE: u32 = 0x34;
pub const KEY_GRAVE: u32 = 0x35;
pub const KEY_COMMA: u32 = 0x36;
pub const KEY_PERIOD: u32 = 0x37;
pub const KEY_SLASH: u32 = 0x38;
pub const KEY_CAPS_LOCK: u32 = 0x39;
pub const KEY_F1: u32 = 0x3A;
pub const KEY_F2: u32 = 0x3B;
pub const KEY_F3: u32 = 0x3C;
pub const KEY_F4: u32 = 0x3D;
pub const KEY_F5: u32 = 0x3E;
pub const KEY_F6: u32 = 0x3F;
pub const KEY_F7: u32 = 0x40;
pub const KEY_F8: u32 = 0x41;
pub const KEY_F9: u32 = 0x42;
pub const KEY_F10: u32 = 0x43;
pub const KEY_F11: u32 = 0x44;
pub const KEY_F12: u32 = 0x45;
pub const KEY_PRINT_SCREEN: u32 = 0x46;
pub const KEY_SCROLL_LOCK: u32 = 0x47;
pub const KEY_PAUSE: u32 = 0x48;
pub const KEY_INSERT: u32 = 0x49;
pub const KEY_HOME: u32 = 0x4A;
pub const KEY_PAGE_UP: u32 = 0x4B;
pub const KEY_DELETE: u32 = 0x4C;
pub const KEY_END: u32 = 0x4D;
pub const KEY_PAGE_DOWN: u32 = 0x4E;
pub const KEY_RIGHT: u32 = 0x4F;
pub const KEY_LEFT: u32 = 0x50;
pub const KEY_DOWN: u32 = 0x51;
pub const KEY_UP: u32 = 0x52;
pub const KEY_NUM_LOCK: u32 = 0x53;
pub const KEY_NUM_PAD_DIVIDE: u32 = 0x54;
pub const KEY_NUM_PAD_MULTIPLY: u32 = 0x55;
pub const KEY_NUM_PAD_MINUS: u32 = 0x56;
pub const KEY_NUM_PAD_PLUS: u32 = 0x57;
pub const KEY_NUM_PAD_ENTER: u32 = 0x58;
pub const KEY_NUM_PAD1: u32 = 0x59;
pub const KEY_NUM_PAD2: u32 = 0x5A;
pub const KEY_NUM_PAD3: u32 = 0x5B;
pub const KEY_NUM_PAD4: u32 = 0x5C;
pub const KEY_NUM_PAD5: u32 = 0x5D;
pub const KEY_NUM_PAD6: u32 = 0x5E;
pub const KEY_NUM_PAD7: u32 = 0x5F;
pub const KEY_NUM_PAD8: u32 = 0x60;
pub const KEY_NUM_PAD9: u32 = 0x61;
pub const KEY_NUM_PAD0: u32 = 0x62;
pub const KEY_NUM_PAD_DECIMAL: u32 = 0x63;
pub const KEY_INTL_BACKSLASH: u32 = 0x64;
pub const KEY_MENU: u32 = 0x65;
pub const KEY_POWER: u32 = 0x66;
pub const KEY_NUM_PAD_EQUAL: u32 = 0x67;
pub const KEY_F13: u32 = 0x68;
pub const KEY_F14: u32 = 0x69;
pub const KEY_F15: u32 = 0x6A;
pub const KEY_F16: u32 = 0x6B;
pub const KEY_F17: u32 = 0x6C;
pub const KEY_F18: u32 = 0x6D;
pub const KEY_F19: u32 = 0x6E;
pub const KEY_F20: u32 = 0x6F;
pub const KEY_F21: u32 = 0x70;
pub const KEY_F22: u32 = 0x71;
pub const KEY_F23: u32 = 0x72;
pub const KEY_F24: u32 = 0x73;
pub const KEY_LEFT_CTRL: u32 = 0xE0;
pub const KEY_LEFT_SHIFT: u32 = 0xE1;
pub const KEY_LEFT_ALT: u32 = 0xE2;
pub const KEY_LEFT_META: u32 = 0xE3;
pub const KEY_RIGHT_CTRL: u32 = 0xE4;
pub const KEY_RIGHT_SHIFT: u32 = 0xE5;
pub const KEY_RIGHT_ALT: u32 = 0xE6;
pub const KEY_RIGHT_META: u32 = 0xE7;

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
        assert_eq!((F_GETFD, F_SETFD, F_GETFL, F_SETFL), (1, 2, 3, 4));
        assert_eq!(
            (KEY_A, KEY_Z, KEY_DIGIT0, KEY_DIGIT1),
            (0x04, 0x1D, 0x27, 0x1E)
        );
        assert_eq!(
            (KEY_ENTER, KEY_ESC, KEY_BACKSPACE, KEY_SPACE),
            (0x28, 0x29, 0x2A, 0x2C)
        );
        assert_eq!(
            (KEY_LEFT_CTRL, KEY_RIGHT_CTRL, KEY_RIGHT_META),
            (0xE0, 0xE4, 0xE7)
        );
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

#[cfg(test)]
mod key_tests {
    #[test]
    fn key_codes_are_frozen() {
        let expected = [
            (super::KEY_A, 0x04),
            (super::KEY_B, 0x05),
            (super::KEY_C, 0x06),
            (super::KEY_D, 0x07),
            (super::KEY_E, 0x08),
            (super::KEY_F, 0x09),
            (super::KEY_G, 0x0A),
            (super::KEY_H, 0x0B),
            (super::KEY_I, 0x0C),
            (super::KEY_J, 0x0D),
            (super::KEY_K, 0x0E),
            (super::KEY_L, 0x0F),
            (super::KEY_M, 0x10),
            (super::KEY_N, 0x11),
            (super::KEY_O, 0x12),
            (super::KEY_P, 0x13),
            (super::KEY_Q, 0x14),
            (super::KEY_R, 0x15),
            (super::KEY_S, 0x16),
            (super::KEY_T, 0x17),
            (super::KEY_U, 0x18),
            (super::KEY_V, 0x19),
            (super::KEY_W, 0x1A),
            (super::KEY_X, 0x1B),
            (super::KEY_Y, 0x1C),
            (super::KEY_Z, 0x1D),
            (super::KEY_DIGIT1, 0x1E),
            (super::KEY_DIGIT2, 0x1F),
            (super::KEY_DIGIT3, 0x20),
            (super::KEY_DIGIT4, 0x21),
            (super::KEY_DIGIT5, 0x22),
            (super::KEY_DIGIT6, 0x23),
            (super::KEY_DIGIT7, 0x24),
            (super::KEY_DIGIT8, 0x25),
            (super::KEY_DIGIT9, 0x26),
            (super::KEY_DIGIT0, 0x27),
            (super::KEY_ENTER, 0x28),
            (super::KEY_ESC, 0x29),
            (super::KEY_BACKSPACE, 0x2A),
            (super::KEY_TAB, 0x2B),
            (super::KEY_SPACE, 0x2C),
            (super::KEY_MINUS, 0x2D),
            (super::KEY_EQUAL, 0x2E),
            (super::KEY_LEFT_BRACKET, 0x2F),
            (super::KEY_RIGHT_BRACKET, 0x30),
            (super::KEY_BACKSLASH, 0x31),
            (super::KEY_NON_US_HASH, 0x32),
            (super::KEY_SEMICOLON, 0x33),
            (super::KEY_APOSTROPHE, 0x34),
            (super::KEY_GRAVE, 0x35),
            (super::KEY_COMMA, 0x36),
            (super::KEY_PERIOD, 0x37),
            (super::KEY_SLASH, 0x38),
            (super::KEY_CAPS_LOCK, 0x39),
            (super::KEY_F1, 0x3A),
            (super::KEY_F2, 0x3B),
            (super::KEY_F3, 0x3C),
            (super::KEY_F4, 0x3D),
            (super::KEY_F5, 0x3E),
            (super::KEY_F6, 0x3F),
            (super::KEY_F7, 0x40),
            (super::KEY_F8, 0x41),
            (super::KEY_F9, 0x42),
            (super::KEY_F10, 0x43),
            (super::KEY_F11, 0x44),
            (super::KEY_F12, 0x45),
            (super::KEY_PRINT_SCREEN, 0x46),
            (super::KEY_SCROLL_LOCK, 0x47),
            (super::KEY_PAUSE, 0x48),
            (super::KEY_INSERT, 0x49),
            (super::KEY_HOME, 0x4A),
            (super::KEY_PAGE_UP, 0x4B),
            (super::KEY_DELETE, 0x4C),
            (super::KEY_END, 0x4D),
            (super::KEY_PAGE_DOWN, 0x4E),
            (super::KEY_RIGHT, 0x4F),
            (super::KEY_LEFT, 0x50),
            (super::KEY_DOWN, 0x51),
            (super::KEY_UP, 0x52),
            (super::KEY_NUM_LOCK, 0x53),
            (super::KEY_NUM_PAD_DIVIDE, 0x54),
            (super::KEY_NUM_PAD_MULTIPLY, 0x55),
            (super::KEY_NUM_PAD_MINUS, 0x56),
            (super::KEY_NUM_PAD_PLUS, 0x57),
            (super::KEY_NUM_PAD_ENTER, 0x58),
            (super::KEY_NUM_PAD1, 0x59),
            (super::KEY_NUM_PAD2, 0x5A),
            (super::KEY_NUM_PAD3, 0x5B),
            (super::KEY_NUM_PAD4, 0x5C),
            (super::KEY_NUM_PAD5, 0x5D),
            (super::KEY_NUM_PAD6, 0x5E),
            (super::KEY_NUM_PAD7, 0x5F),
            (super::KEY_NUM_PAD8, 0x60),
            (super::KEY_NUM_PAD9, 0x61),
            (super::KEY_NUM_PAD0, 0x62),
            (super::KEY_NUM_PAD_DECIMAL, 0x63),
            (super::KEY_INTL_BACKSLASH, 0x64),
            (super::KEY_MENU, 0x65),
            (super::KEY_POWER, 0x66),
            (super::KEY_NUM_PAD_EQUAL, 0x67),
            (super::KEY_F13, 0x68),
            (super::KEY_F14, 0x69),
            (super::KEY_F15, 0x6A),
            (super::KEY_F16, 0x6B),
            (super::KEY_F17, 0x6C),
            (super::KEY_F18, 0x6D),
            (super::KEY_F19, 0x6E),
            (super::KEY_F20, 0x6F),
            (super::KEY_F21, 0x70),
            (super::KEY_F22, 0x71),
            (super::KEY_F23, 0x72),
            (super::KEY_F24, 0x73),
            (super::KEY_LEFT_CTRL, 0xE0),
            (super::KEY_LEFT_SHIFT, 0xE1),
            (super::KEY_LEFT_ALT, 0xE2),
            (super::KEY_LEFT_META, 0xE3),
            (super::KEY_RIGHT_CTRL, 0xE4),
            (super::KEY_RIGHT_SHIFT, 0xE5),
            (super::KEY_RIGHT_ALT, 0xE6),
            (super::KEY_RIGHT_META, 0xE7),
        ];
        assert_eq!(expected.len(), 120);
        for i in 0..expected.len() {
            let (name, val) = expected[i];
            assert_eq!(name, val);
            for j in (i + 1)..expected.len() {
                assert_ne!(val, expected[j].1);
            }
        }
    }
}
