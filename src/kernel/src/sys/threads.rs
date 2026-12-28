//! Preemptive Ring 3 contexts sharing one kernel worker per process.
//! Switch only after returning to the kernel root, outside any syscall.
use super::dispatch::Outcome;
use crate::{
    arch::cpu::{self, user::Context},
    mm::address_space::{Access, AddressSpace},
    task::{process, time, user::UserThread},
};
use alloc::vec::Vec;
use snake_user_abi::{
    errno::{neg, EAGAIN, EBUSY, EFAULT, EINTR, EINVAL, ENOMEM, ESRCH, ETIMEDOUT},
    Errno,
};

#[derive(Clone, Copy)]
enum State {
    Ready,
    Sleep(u64),
    Join(u64),
    Exited(u32),
    Retry(u64),
    Futex { addr: u64, deadline: u64 },
}
struct Meta {
    id: u64,
    state: State,
    poll_end: Option<u64>,
}
impl Meta {
    fn new(id: u64) -> Self {
        Self {
            id,
            state: State::Ready,
            poll_end: None,
        }
    }
    fn runnable(&self, now: u64) -> bool {
        match self.state {
            State::Ready => true,
            State::Sleep(t) | State::Retry(t) | State::Futex { deadline: t, .. } => now >= t,
            _ => false,
        }
    }
}

struct Slot {
    meta: Meta,
    user: UserThread,
    mask: process::ThreadMask,
}

pub(super) struct Pool {
    current: Meta,
    others: Vec<Slot>,
    cursor: usize,
    last: u64,
    pub(super) limit: usize,
}

fn now() -> u64 {
    time::uptime_us() / 1000
}

impl Pool {
    pub(super) fn new() -> Self {
        Self {
            current: Meta::new(1),
            others: Vec::new(),
            cursor: 0,
            last: 1,
            limit: snake_user_abi::layout::MAX_THREADS,
        }
    }
    pub(super) fn id(&self) -> u64 {
        self.current.id
    }
    pub(super) fn multiple(&self) -> bool {
        !self.others.is_empty()
    }
    pub(super) fn retrying(&self) -> bool {
        matches!(self.current.state, State::Retry(_))
    }
    pub(super) fn retry(&mut self) {
        self.current.state = State::Retry(now() + 1);
    }
    pub(super) fn complete(&mut self) {
        self.current.state = State::Ready;
        self.current.poll_end = None;
    }
    pub(super) fn poll_pending(&mut self, timeout: i64) -> bool {
        timeout < 0
            || now()
                < *self
                    .current
                    .poll_end
                    .get_or_insert_with(|| now().saturating_add(timeout as u64))
    }
    pub(super) fn sleep(&mut self, ms: i64) -> Outcome {
        if !(0..=600_000).contains(&ms) {
            return Outcome::Return(Err(EINVAL));
        }
        self.current.state = State::Sleep(now() + ms as u64);
        Outcome::Park
    }
    fn word(space: &mut AddressSpace, addr: u64) -> Result<u32, Errno> {
        if addr & 3 != 0 {
            return Err(EINVAL);
        }
        let mut bytes = [0; 4];
        if space.copy_from_user(addr, &mut bytes)? != bytes.len() {
            return Err(EFAULT);
        }
        Ok(u32::from_le_bytes(bytes))
    }

    pub(super) fn futex_wait(
        &mut self,
        space: &mut AddressSpace,
        addr: u64,
        expected: u32,
        ms: i64,
    ) -> Outcome {
        if ms < -1 {
            return Outcome::Return(Err(EINVAL));
        }
        // The process has a single kernel worker. No sibling can run
        // between reading the word and publishing the wait state.
        match Self::word(space, addr) {
            Err(e) => return Outcome::Return(Err(e)),
            Ok(v) if v != expected => return Outcome::Return(Err(EAGAIN)),
            _ => {}
        }
        if ms == 0 {
            return Outcome::Return(Err(ETIMEDOUT));
        }
        let deadline = if ms == -1 {
            u64::MAX
        } else {
            now().saturating_add(ms as u64)
        };
        self.current.state = State::Futex { addr, deadline };
        Outcome::Park
    }

    pub(super) fn futex_wake(
        &mut self,
        space: &mut AddressSpace,
        addr: u64,
        count: u32,
    ) -> Result<i64, Errno> {
        Self::word(space, addr)?;
        let stamp = now();
        let mut woke = 0;
        for slot in &mut self.others {
            if woke == count {
                break;
            }
            if matches!(slot.meta.state, State::Futex { addr: key, deadline } if key == addr && deadline > stamp)
            {
                slot.meta.state = State::Ready;
                slot.user.context.frame.rax = 0;
                woke += 1;
            }
        }
        Ok(woke as i64)
    }

    pub(super) fn futex_cancel(&mut self, tid: u64) -> Result<i64, Errno> {
        if tid == self.id() {
            return Err(EAGAIN);
        }
        let slot = self
            .others
            .iter_mut()
            .find(|s| s.meta.id == tid)
            .ok_or(ESRCH)?;
        if !matches!(slot.meta.state, State::Futex { deadline, .. } if deadline > now()) {
            return Err(EAGAIN);
        }
        slot.meta.state = State::Ready;
        slot.user.context.frame.rax = neg(EINTR) as u64;
        Ok(0)
    }

    pub(super) fn create(
        &mut self,
        pid: i64,
        space: &mut AddressSpace,
        user: &UserThread,
    ) -> Result<i64, Errno> {
        if self.others.len() + 1 >= self.limit {
            return Err(EAGAIN);
        }
        let f = &user.context.frame;
        if f.rsi & 15 != 0 {
            return Err(EINVAL);
        }
        let sp = f.rsi.checked_sub(8).ok_or(EINVAL)?;
        space.resolve(f.rdi, Access::Execute)?;
        if f.rdx != 0 {
            space.check_output(f.rdx, 8)?;
        }
        self.others.try_reserve(1).map_err(|_| ENOMEM)?;
        let id = self
            .last
            .checked_add(1)
            .filter(|id| *id <= i64::MAX as u64)
            .ok_or(EAGAIN)?;
        space.write_record(sp, &0u64.to_le_bytes())?;
        let mut context = Context::new(f.rdi, sp);
        context.frame.rflags = 0x202;
        context.frame.rdi = f.r10;
        context.frame.rsi = f.r8;
        context.fs_base = f.rdx;
        self.others.push(Slot {
            meta: Meta::new(id),
            user: UserThread::new(context),
            mask: process::child_mask(pid),
        });
        self.last = id;
        Ok(id as i64)
    }

    fn join_inner(&mut self, target: u64) -> Result<Option<u32>, Errno> {
        if target <= 1 || target == self.id() {
            return Err(EINVAL);
        }
        let i = self
            .others
            .iter()
            .position(|s| s.meta.id == target)
            .ok_or(ESRCH)?;
        if let State::Exited(code) = self.others[i].meta.state {
            self.others.swap_remove(i);
            return Ok(Some(code));
        }
        if self
            .others
            .iter()
            .any(|s| matches!(s.meta.state,State::Join(t) if t==target))
        {
            return Err(EBUSY);
        }
        let mut next = &self.others[i];
        while let State::Join(t) = next.meta.state {
            if t == self.id() {
                return Err(EBUSY);
            }
            next = self.others.iter().find(|s| s.meta.id == t).ok_or(ESRCH)?;
        }
        self.current.state = State::Join(target);
        Ok(None)
    }
    pub(super) fn join(&mut self, target: u64) -> Outcome {
        match self.join_inner(target) {
            Ok(Some(code)) => Outcome::Return(Ok(code as i64)),
            Ok(None) => Outcome::Park,
            Err(e) => Outcome::Return(Err(e)),
        }
    }

    pub(super) fn finish(&mut self, code: u32) -> Outcome {
        if self.id() == 1 {
            return Outcome::Return(Err(EINVAL));
        }
        self.current.state = State::Exited(code);
        Outcome::Park
    }

    fn switch(&mut self, pid: i64, user: &mut UserThread, i: usize) {
        let slot = &mut self.others[i];
        process::exchange_mask(pid, &mut slot.mask);
        core::mem::swap(&mut self.current, &mut slot.meta);
        core::mem::swap(user, &mut slot.user);
        self.cursor = i + 1;
    }

    pub(super) fn schedule(&mut self, pid: i64, user: &mut UserThread) {
        debug_assert!(!cpu::interrupts_enabled());
        if !self.multiple() && matches!(self.current.state, State::Ready) {
            return;
        }
        if let State::Exited(code) = self.current.state {
            if let Some(i) = self
                .others
                .iter()
                .position(|s| matches!(s.meta.state,State::Join(t) if t==self.id()))
            {
                self.switch(pid, user, i);
                self.others.swap_remove(i);
                self.complete();
                user.context.frame.rax = code as u64;
                return;
            }
        }
        loop {
            if process::killed(pid) {
                return;
            }
            let n = self.others.len();
            let stamp = now();
            if let Some(i) = (0..n)
                .map(|k| (k + self.cursor) % n)
                .find(|&i| self.others[i].meta.runnable(stamp))
            {
                self.switch(pid, user, i);
            }
            if self.current.runnable(stamp) {
                if matches!(self.current.state, State::Futex { .. }) {
                    self.complete();
                    user.context.frame.rax = neg(ETIMEDOUT) as u64;
                } else if matches!(self.current.state, State::Sleep(_)) {
                    self.complete();
                }
                return;
            }
            // The worker may block only when every context is waiting.
            let (index, end) = self
                .others
                .iter()
                .map(|s| &s.meta)
                .chain(core::iter::once(&self.current))
                .enumerate()
                .filter_map(|(i, m)| match m.state {
                    State::Sleep(t) | State::Retry(t) | State::Futex { deadline: t, .. } => {
                        Some((i, t))
                    }
                    _ => None,
                })
                .min_by_key(|(_, t)| *t)
                .expect("acyclic join chain");
            if index != n {
                self.switch(pid, user, index);
            }
            cpu::sti();
            let result = process::sleep_ms(pid, end.saturating_sub(now()).min(600_000) as i64);
            cpu::irq_save();
            if let Err(e) = result {
                self.complete();
                user.context.frame.rax = neg(e) as u64;
                return;
            }
        }
    }
}
