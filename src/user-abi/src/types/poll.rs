use core::mem::{align_of, size_of};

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

/// Console subscription to child exit or an unobserved stop.
pub const POLLCHILD: u16 = 0x040;

/// One `SYS_POLL` entry (8 bytes, no padding). The caller fills `fd`
/// (negative means "ignore this entry") and `events` (a mask of `POLLIN` /
/// `POLLOUT` / `POLLCHILD`; unknown bits are ignored); the kernel only writes `revents`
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
