use core::mem::{align_of, size_of};

/// `SYS_IOCTL` request: query the terminal size (`arg` points to a
/// [`TtySize`]).
pub const IOCTL_TTY_GETSIZE: u32 = 1;
/// PID 1 binds its process to a one-based terminal number before fork.
pub const IOCTL_TTY_BIND: u32 = 0x5401;
pub const IOCTL_TTY_GETMODE: u32 = 0x5402;
pub const IOCTL_TTY_SETMODE: u32 = 0x5403;
/// Root only. Discard queued keys and the pending line on this terminal (arg = 0).
pub const IOCTL_TTY_FLUSH_INPUT: u32 = 0x5404;
pub const TTY_ICANON: u32 = 1;
pub const TTY_ECHO: u32 = 2;
pub const TTY_COUNT: usize = 2;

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
