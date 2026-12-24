use core::mem::{align_of, size_of};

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
