//! `#[repr(C)]` argument/result structs and flag constants shared by the
//! kernel and user-mode programs.

mod framebuffer;
mod fs;
mod input;
mod memory;
mod poll;
mod time;
mod tty;

pub use framebuffer::*;
pub use fs::*;
pub use input::*;
pub use memory::*;
pub use poll::*;
pub use time::*;
pub use tty::*;

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{align_of, offset_of, size_of};

    #[test]
    fn struct_layout_is_stable() {
        assert_eq!(offset_of!(Dirent, size), 0);
        assert_eq!(offset_of!(Dirent, kind), 8);
        assert_eq!(offset_of!(Dirent, name_len), 12);
        assert_eq!(offset_of!(Dirent, name), 16);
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
        assert_eq!(offset_of!(Statx, size), 0);
        assert_eq!(offset_of!(Statx, inode), 8);
        assert_eq!(offset_of!(Statx, mount_id), 16);
        assert_eq!(offset_of!(Statx, kind), 20);
        assert_eq!(offset_of!(Statx, mode), 24);
        assert_eq!(offset_of!(Statx, uid), 28);
        assert_eq!(offset_of!(Statx, gid), 32);
        assert_eq!(offset_of!(Statx, reserved), 36);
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

/// Per-process soft limits. Hard ceilings are defined in layout.
pub const RLIMIT_NOFILE: u32 = 1;
pub const RLIMIT_THREADS: u32 = 2;

/// Built-in accounts have a matching private primary group.
pub const UID_ROOT: u32 = 0;
pub const UID_GUEST: u32 = 1000;
