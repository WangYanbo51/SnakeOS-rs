//! Process-independent message pairs. One endpoint per open description.
//! The last close discards only its inbox, leaving peer messages drainable.
use super::fd::{Descriptor, IoError};
use crate::{
    mm::address_space::AddressSpace,
    task::{process, sync::Mutex},
};
use alloc::collections::VecDeque;
use snake_user_abi::{
    errno::{E2BIG, EAGAIN, EFAULT, ENOMEM, EPIPE},
    layout::{CHANNEL_DEPTH, CHANNEL_MESSAGE_MAX, MAX_FDS, MAX_PROCS},
    types::{POLLHUP, POLLIN, POLLOUT},
    Errno,
};

struct Message {
    handle: Option<Descriptor>,
    bytes: [u8; CHANNEL_MESSAGE_MAX],
    len: usize,
}

type Inbox = VecDeque<Message>;
struct Pair {
    inbox: Mutex<[Option<Inbox>; 2]>,
    changed: process::Event,
}

// A pair with only one end left still occupies one descriptor.
static PAIRS: [Pair; MAX_FDS * MAX_PROCS] = [const {
    Pair {
        inbox: Mutex::new([None, None]),
        changed: process::Event::new(),
    }
}; MAX_FDS * MAX_PROCS];

#[derive(Clone, Copy)]
pub(super) struct End {
    pair: &'static Pair,
    side: usize,
}

pub(super) fn create() -> Result<[End; 2], Errno> {
    let mut queues = [Inbox::new(), Inbox::new()];
    for queue in &mut queues {
        queue.try_reserve_exact(CHANNEL_DEPTH).map_err(|_| ENOMEM)?;
    }
    for pair in &PAIRS {
        let mut inbox = pair.inbox.lock();
        if inbox.iter().all(Option::is_none) {
            *inbox = queues.map(Some);
            return Ok([0, 1].map(|side| End { pair, side }));
        }
    }
    Err(ENOMEM)
}

impl End {
    fn notify(self) {
        self.pair.changed.notify();
        process::POLL.notify();
    }

    pub(super) fn close(self) {
        let pending = self.pair.inbox.lock()[self.side].take();
        drop(pending);
        self.notify();
    }

    pub(super) fn ready(self, events: u16) -> u16 {
        let inbox = self.pair.inbox.lock();
        let readable = if inbox[self.side].as_ref().unwrap().is_empty() {
            0
        } else {
            events & POLLIN
        };
        let writable = match &inbox[1 - self.side] {
            None => POLLHUP,
            Some(q) if q.len() < CHANNEL_DEPTH => events & POLLOUT,
            _ => 0,
        };
        readable | writable
    }

    // Snapshot before probing. Never sleep with the queue or file lock held.
    fn transfer(
        self,
        pid: i64,
        nonblock: bool,
        mut attempt: impl FnMut(&mut [Option<Inbox>; 2]) -> Result<Option<usize>, IoError>,
    ) -> Result<i64, IoError> {
        loop {
            let seen = self.pair.changed.snapshot();
            let result = attempt(&mut self.pair.inbox.lock())?;
            if let Some(n) = result {
                if n != 0 {
                    self.notify();
                }
                return Ok(n as i64);
            }
            if nonblock {
                return Err(EAGAIN.into());
            }
            if process::killed(pid) {
                return Ok(0);
            }
            self.pair.changed.wait(pid, seen, None)?;
        }
    }

    // A descriptor record occupies a normal FIFO slot. The caller validates
    // the target type and reserves a destination slot before consuming it.
    pub(super) fn send_fd(
        self,
        pid: i64,
        nonblock: bool,
        source: &Descriptor,
    ) -> Result<i64, IoError> {
        self.transfer(pid, nonblock, |queues| {
            let peer = queues[1 - self.side].as_mut().ok_or(EPIPE)?;
            if peer.len() == CHANNEL_DEPTH {
                return Ok(None);
            }
            peer.push_back(Message {
                handle: Some(source.clone()),
                bytes: [0; CHANNEL_MESSAGE_MAX],
                len: 0,
            });
            Ok(Some(1))
        })
        .map(|_| 0)
    }

    pub(super) fn recv_fd(
        self,
        pid: i64,
        nonblock: bool,
        dest: &mut Option<Descriptor>,
    ) -> Result<(), IoError> {
        self.transfer(pid, nonblock, |queues| {
            let closed = queues[1 - self.side].is_none();
            let inbox = queues[self.side].as_mut().unwrap();
            let Some(message) = inbox.front() else {
                return if closed { Err(EPIPE.into()) } else { Ok(None) };
            };
            if message.handle.is_none() {
                return Err(snake_user_abi::errno::EINVAL.into());
            }
            *dest = inbox.pop_front().unwrap().handle;
            Ok(Some(1))
        })?;
        if dest.is_none() {
            return Err(snake_user_abi::errno::EINTR.into());
        }
        Ok(())
    }

    pub(super) fn send(
        self,
        pid: i64,
        nonblock: bool,
        space: &mut AddressSpace,
        addr: u64,
        len: usize,
    ) -> Result<i64, IoError> {
        if len > CHANNEL_MESSAGE_MAX {
            return Err(E2BIG.into());
        }
        self.transfer(pid, nonblock, |queues| {
            let peer = queues[1 - self.side].as_mut().ok_or(EPIPE)?;
            if peer.len() == CHANNEL_DEPTH {
                return Ok(None);
            }
            let mut message = Message {
                handle: None,
                bytes: [0; CHANNEL_MESSAGE_MAX],
                len,
            };
            if space
                .copy_from_user(addr, &mut message.bytes[..len])
                .map_err(IoError::UserCopy)?
                != len
            {
                return Err(EFAULT.into());
            }
            peer.push_back(message);
            Ok(Some(len))
        })
    }

    pub(super) fn receive(
        self,
        pid: i64,
        nonblock: bool,
        space: &mut AddressSpace,
        addr: u64,
        len: usize,
    ) -> Result<i64, IoError> {
        self.transfer(pid, nonblock, |queues| {
            let closed = queues[1 - self.side].is_none();
            let inbox = queues[self.side].as_mut().unwrap();
            let Some(message) = inbox.front() else {
                return Ok(closed.then_some(0));
            };
            if message.handle.is_some() {
                return Err(snake_user_abi::errno::EINVAL.into());
            }
            let n = message.len;
            if n > len {
                return Err(E2BIG.into());
            }
            space
                .write_record(addr, &message.bytes[..n])
                .map_err(IoError::UserCopy)?;
            inbox.pop_front();
            Ok(Some(n))
        })
    }
}

#[cfg(feature = "selftest")]
pub(super) fn assert_idle() {
    assert!(PAIRS
        .iter()
        .all(|p| p.inbox.lock().iter().all(Option::is_none)));
}
