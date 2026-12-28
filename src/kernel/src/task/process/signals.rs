//! Coalesce catchable signals. TABLE serializes posting, changing the
//! mask and reserving a delivery. User memory is touched only after unlock.
use super::{thread, Binding, Errno, TABLE};
use snake_user_abi::{errno::EINVAL, status::*};

const CATCHABLE: [i32; 3] = [SIGINT, SIGTERM, SIGTSTP];
const VALID: u64 = (1 << SIGINT) | (1 << SIGTERM) | (1 << SIGTSTP);

#[derive(Clone, Copy, Default)]
struct Action {
    callback: u64,
    entry: u64,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Signals {
    actions: [Action; 3],
    mask: u64,
    pending: u64,
    saved_mask: Option<u64>,
}

impl Signals {
    pub(super) fn inherited(self) -> Self {
        Self { pending: 0, ..self }
    }
    fn ready(&self) -> u64 {
        if self.saved_mask.is_some() {
            0
        } else {
            self.pending & !self.mask
        }
    }
}

pub(super) fn post(b: &mut Binding, sig: i32) -> bool {
    if sig == SIGCONT {
        b.signals.pending &= !(1 << SIGTSTP);
    }
    let Some(i) = CATCHABLE.iter().position(|&s| s == sig) else {
        return false;
    };
    let state = &mut b.signals;
    if state.actions[i].entry == 0 && state.mask & (1 << sig) == 0 {
        return false;
    }
    state.pending |= 1 << sig;
    if state.ready() != 0 && b.interruptible {
        thread::wake(b.tid);
    }
    true
}

pub(super) fn interrupted(pid: i64) -> bool {
    TABLE
        .lock()
        .as_mut()
        .unwrap()
        .live_mut(pid)
        .unwrap()
        .signals
        .ready()
        != 0
}

pub(crate) fn sigaction(pid: i64, sig: i32, callback: u64, entry: u64) -> Result<i64, Errno> {
    let i = CATCHABLE.iter().position(|&s| s == sig).ok_or(EINVAL)?;
    TABLE
        .lock()
        .as_mut()
        .unwrap()
        .live_mut(pid)?
        .signals
        .actions[i] = Action { callback, entry };
    Ok(0)
}

pub(crate) fn sigmask(pid: i64, mask: u64) -> Result<i64, Errno> {
    if mask & !VALID != 0 {
        return Err(EINVAL);
    }
    let mut guard = TABLE.lock();
    let state = &mut guard.as_mut().unwrap().live_mut(pid)?.signals;
    Ok(core::mem::replace(&mut state.mask, mask) as i64)
}

pub(crate) fn reset_handlers(pid: i64) {
    let mut guard = TABLE.lock();
    let state = &mut guard.as_mut().unwrap().live_mut(pid).unwrap().signals;
    state.actions = [Action::default(); 3];
    if let Some(old) = state.saved_mask.take() {
        state.mask = old;
    }
}

pub(crate) fn finish_handler(pid: i64) {
    let mut guard = TABLE.lock();
    let state = &mut guard.as_mut().unwrap().live_mut(pid).unwrap().signals;
    state.mask = state.saved_mask.take().expect("saved signal context");
}

pub(crate) struct Delivery {
    pub(crate) sig: i32,
    pub(crate) callback: u64,
    pub(crate) entry: u64,
}

pub(super) fn take(b: &mut Binding) -> Option<Delivery> {
    let state = &mut b.signals;
    let ready = state.ready();
    if ready == 0 {
        return None;
    }
    let sig = ready.trailing_zeros() as i32;
    state.pending &= !(1 << sig);
    let action = state.actions[CATCHABLE.iter().position(|&s| s == sig).unwrap()];
    if action.entry == 0 {
        if sig == SIGTSTP {
            b.job.set_stopped(true);
        } else {
            b.terminate();
        }
        return None;
    }
    state.saved_mask = Some(state.mask);
    Some(Delivery {
        sig,
        callback: action.callback,
        entry: action.entry,
    })
}
