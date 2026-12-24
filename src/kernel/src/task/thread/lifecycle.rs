//! Exit, join, detach and delayed reclamation of thread resources.
use super::*;

/// Terminate the calling thread. Never returns; the TCB and stack stay
/// allocated until another thread calls `join(tid)`, or are reclaimed
/// automatically on the next scheduler pass if the thread was detached.
pub fn exit() -> ! {
    let _was = cpu::irq_save();
    // SAFETY: as in `yield_now`; this thread is never scheduled again.
    unsafe {
        let s = SCHED.lock_irq_off();
        let cur = (*s).current;
        (*cur).state = State::Exited;
        (*s).exited += 1;
        if (*cur).detached {
            (*s).has_detached_exited = true;
        }
        // Wake the thread blocked in join(), if any. It re-runs try_reap and
        // reclaims this TCB/stack once we have switched away. The scheduler
        // cell is already held, so wake the joiner TCB directly.
        let joiner = (*cur).joiner;
        (*cur).joiner = ptr::null_mut();
        if !joiner.is_null() {
            wake_ref(s, joiner);
        }
        schedule_locked(s);
        SCHED.release_irq_off();
    }
    cpu::halt_loop();
}

/// Wait until thread `tid` exits, then reclaim its stack and TCB.
#[cfg(feature = "selftest")]
pub fn join(tid: u64) -> Result<()> {
    let me = current_ptr();
    loop {
        let was = cpu::irq_save();
        // SAFETY: scheduler cell held with IF=0 for the whole check.
        let res = unsafe {
            let s = SCHED.lock_irq_off();
            let r = try_reap_locked(s, tid);
            SCHED.release_irq_off();
            r
        };
        match res {
            Ok(true) => {
                cpu::irq_restore(was);
                return Ok(());
            }
            Err(e) => {
                cpu::irq_restore(was);
                return Err(e);
            }
            Ok(false) => {
                // Still running: register as its (single) joiner and block on
                // the TCB instead of spinning in the ready queue. `exit()`
                // wakes us; the loop then reaps the exited thread. IF stays 0
                // from here through block_current() so the target cannot exit
                // between registering the joiner and going to sleep.
                let registered = unsafe {
                    let s = SCHED.lock_irq_off();
                    let r = match find_pos(s, tid) {
                        Some(pos) => {
                            let t = (&(*s).threads)[pos];
                            if (*t).joiner.is_null() || (*t).joiner == me {
                                (*t).joiner = me;
                                true
                            } else {
                                false
                            }
                        }
                        None => false,
                    };
                    SCHED.release_irq_off();
                    r
                };
                if !registered {
                    cpu::irq_restore(was);
                    return Err(Error::conflict("thread: already being joined"));
                }
                // Called with IF=0; returns with IF=0, restored just below.
                block_current();
                cpu::irq_restore(was);
            }
        }
    }
}

/// Detach thread `tid`: when it exits, its TCB and stack are reclaimed
/// automatically instead of waiting for `join`. If the thread already exited,
/// it is reclaimed immediately. Joining a detached thread is rejected.
#[cfg(feature = "selftest")]
pub fn detach(tid: u64) -> Result<()> {
    // SAFETY: scheduler cell held with IF=0; no switch in this path.
    with_sched(|s| unsafe {
        if (*(*s).current).tid == tid {
            Err(Error::invalid("thread: detach on self"))
        } else {
            match find_pos(s, tid) {
                None => Err(Error::missing("thread: unknown thread id")),
                Some(pos) => {
                    let target = (&(*s).threads)[pos];
                    if (*target).is_idle {
                        Err(Error::invalid("thread: cannot detach the idle thread"))
                    } else if (*target).detached {
                        Err(Error::conflict("thread: already detached"))
                    } else if !(*target).joiner.is_null() {
                        Err(Error::conflict("thread: thread is being joined"))
                    } else {
                        (*target).detached = true;
                        if (*target).state == State::Exited {
                            (*s).has_detached_exited = true;
                            reap_detached(s);
                        }
                        Ok(())
                    }
                }
            }
        }
    })
}

/// SAFETY: caller must have interrupts disabled.
#[cfg(feature = "selftest")]
unsafe fn find_pos(s: *mut Scheduler, tid: u64) -> Option<usize> {
    let threads = &(*s).threads;
    threads.iter().position(|&t| (*t).tid == tid)
}

/// Reclaim the thread at `pos` in `s.threads` (must be `Exited` and not the
/// running thread). Frees the TCB, unmaps the stack, returns its physical
/// pages and recycles its virtual slot. Performs no heap allocation.
///
/// SAFETY: caller holds IF=0; `pos` is valid and not `current`.
unsafe fn reap_at(s: *mut Scheduler, pos: usize) {
    let target = (&(*s).threads)[pos];
    (*s).threads.swap_remove(pos);
    (*s).live -= 1;
    (*s).stack_bytes_live -= STACK_SIZE;
    let slot = (*target).stack_slot;
    let stack_phys = (*target).stack_phys;
    drop(Box::from_raw(target));
    free_stack(s, slot, stack_phys);
}

/// Reclaim every exited detached thread that is not currently running.
///
/// SAFETY: caller holds IF=0.
pub(super) unsafe fn reap_detached(s: *mut Scheduler) {
    if !(*s).has_detached_exited {
        return;
    }
    let cur = (*s).current;
    let mut remaining = false;
    let mut i = 0;
    while i < (*s).threads.len() {
        let t = (&(*s).threads)[i];
        let dead_detached = (*t).detached && (*t).state == State::Exited && !(*t).is_idle;
        if dead_detached && t != cur {
            reap_at(s, i);
        } else {
            if dead_detached {
                // The exiting thread itself is still running on its stack;
                // keep the flag so a later scheduler pass reaps it.
                remaining = true;
            }
            i += 1;
        }
    }
    (*s).has_detached_exited = remaining;
}

/// SAFETY: caller must hold the scheduler cell and IF=0.
#[cfg(feature = "selftest")]
unsafe fn try_reap_locked(s: *mut Scheduler, tid: u64) -> Result<bool> {
    if (*(*s).current).tid == tid {
        return Err(Error::invalid("thread: join on self"));
    }
    let Some(pos) = find_pos(s, tid) else {
        return Err(Error::missing("thread: unknown thread id"));
    };
    let target = (&(*s).threads)[pos];
    if (*target).is_idle {
        return Err(Error::invalid("thread: cannot join the idle thread"));
    }
    if (*target).detached {
        return Err(Error::conflict("thread: cannot join a detached thread"));
    }
    if (*target).state != State::Exited {
        return Ok(false);
    }
    reap_at(s, pos);
    Ok(true)
}
