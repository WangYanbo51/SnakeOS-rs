//! A pipe end belongs to an open description, shared by fork and dup2.
//! Release the queue before sleeping so peers can make progress.
use super::fd::IoError;
use crate::{
    mm::address_space::AddressSpace,
    task::{process, sync::Mutex},
};
use alloc::collections::VecDeque;
use snake_user_abi::{
    errno::{EAGAIN, ENOMEM, EPIPE},
    layout::{MAX_FDS, MAX_PROCS, PIPE_CAPACITY},
    types::*,
    Errno,
};

struct Pipe {
    bytes: VecDeque<u8>,
    reader: bool,
    writer: bool,
}
struct Queue {
    pipe: Mutex<Option<Pipe>>,
    changed: process::Event,
}
impl Queue {
    fn notify(&self) {
        self.changed.notify();
        process::POLL.notify();
    }
}
// A live pipe may have just one remaining descriptor.
static PIPES: [Queue; MAX_PROCS * MAX_FDS] = [const {
    Queue {
        pipe: Mutex::new(None),
        changed: process::Event::new(),
    }
}; MAX_PROCS * MAX_FDS];

#[derive(Clone, Copy)]
pub(super) struct End {
    queue: &'static Queue,
    write: bool,
}

pub(super) fn create() -> Result<[End; 2], Errno> {
    let mut bytes = VecDeque::new();
    bytes.try_reserve_exact(PIPE_CAPACITY).map_err(|_| ENOMEM)?;
    for queue in &PIPES {
        let mut slot = queue.pipe.lock();
        if slot.is_none() {
            *slot = Some(Pipe {
                bytes,
                reader: true,
                writer: true,
            });
            return Ok([false, true].map(|write| End { queue, write }));
        }
    }
    Err(ENOMEM)
}

impl End {
    pub(super) fn close(self) {
        let mut slot = self.queue.pipe.lock();
        let pipe = slot.as_mut().unwrap();
        if self.write {
            pipe.writer = false;
        } else {
            pipe.reader = false;
        }
        if !pipe.reader && !pipe.writer {
            *slot = None;
        }
        self.queue.notify();
    }

    pub(super) fn ready(self, events: u16) -> u16 {
        let slot = self.queue.pipe.lock();
        let p = slot.as_ref().unwrap();
        if self.write {
            if !p.reader {
                POLLERR
            } else if p.bytes.len() < PIPE_CAPACITY {
                events & POLLOUT
            } else {
                0
            }
        } else {
            let data = if p.bytes.is_empty() {
                0
            } else {
                events & POLLIN
            };
            if p.writer {
                data
            } else {
                data | POLLHUP
            }
        }
    }

    pub(super) fn transfer(
        self,
        pid: i64,
        nonblock: bool,
        space: &mut AddressSpace,
        addr: u64,
        len: usize,
    ) -> Result<i64, IoError> {
        loop {
            let seen = self.queue.changed.snapshot();
            {
                let mut slot = self.queue.pipe.lock();
                let p = slot.as_mut().unwrap();
                if self.write {
                    if !p.reader {
                        return Err(EPIPE.into());
                    }
                    let room = PIPE_CAPACITY - p.bytes.len();
                    if room != 0 {
                        let mut buf = [0; 512];
                        let limit = room.min(len).min(buf.len());
                        let n = space
                            .copy_from_user(addr, &mut buf[..limit])
                            .map_err(IoError::UserCopy)?;
                        p.bytes.extend(&buf[..n]);
                        self.queue.notify();
                        return Ok(n as i64);
                    }
                } else if !p.bytes.is_empty() {
                    let (head, _) = p.bytes.as_slices();
                    let n = space
                        .copy_to_user(addr, &head[..head.len().min(len)])
                        .map_err(IoError::UserCopy)?;
                    p.bytes.drain(..n);
                    self.queue.notify();
                    return Ok(n as i64);
                } else if !p.writer {
                    return Ok(0);
                }
            }
            if nonblock {
                return Err(EAGAIN.into());
            }
            if process::killed(pid) {
                return Ok(0);
            }
            self.queue.changed.wait(pid, seen, None)?;
        }
    }
}

#[cfg(feature = "selftest")]
pub(super) fn assert_idle() {
    assert!(PIPES.iter().all(|q| q.pipe.lock().is_none()));
}
