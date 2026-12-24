//! Ready queue, round-robin selection, time slices and preemption.
use super::*;

/// Append `t` to the intrusive ready queue. No allocation; safe in IRQ context.
///
/// SAFETY: caller holds IF=0 and `t` is not on any queue.
pub(super) unsafe fn ready_push_back(s: *mut Scheduler, t: *mut Thread) {
    (*t).ready_next = ptr::null_mut();
    let tail = (*s).ready_tail;
    if tail.is_null() {
        (*s).ready_head = t;
    } else {
        (*tail).ready_next = t;
    }
    (*s).ready_tail = t;
}

/// Pop the front of the intrusive ready queue (null when empty).
///
/// SAFETY: caller holds IF=0.
unsafe fn ready_pop_front(s: *mut Scheduler) -> *mut Thread {
    let t = (*s).ready_head;
    if t.is_null() {
        return ptr::null_mut();
    }
    let next = (*t).ready_next;
    (*s).ready_head = next;
    if next.is_null() {
        (*s).ready_tail = ptr::null_mut();
    }
    (*t).ready_next = ptr::null_mut();
    t
}

/// Core scheduling step, called with IF=0. Requeues the current thread if it
/// is still `Running` (and not idle), then switches to the next ready thread
/// (or the idle thread). A `Blocked` or `Exited` current thread is not
/// requeued. Returns immediately when the current thread is picked again.
///
/// SAFETY: caller holds IF=0 and `s` is the scheduler; no `&mut` to scheduler
/// state may be alive across the switch.
pub(super) unsafe fn schedule_locked(s: *mut Scheduler) {
    let cur = (*s).current;
    // A spinlock keeps interrupts disabled; switching away while holding one
    // would leak IF=0 into the next thread (and the lock would stay locked).
    if !cur.is_null() && (*cur).lock_depth != 0 {
        panic!("sync: context switch while holding a spinlock");
    }
    // Reclaim detached threads that exited earlier; they are no longer on the
    // CPU, so their stacks and TCBs can be freed here. Allocation-free.
    reap_detached(s);
    if (*cur).state == State::Running && !(*cur).is_idle {
        (*cur).state = State::Ready;
        ready_push_back(s, cur);
    }
    let next = ready_pop_front(s);
    let next = if next.is_null() { (*s).idle } else { next };
    (*s).need_resched = false;
    (*s).slice_left = TIME_SLICE_TICKS;
    if next == cur {
        (*cur).state = State::Running;
        return;
    }
    (*next).state = State::Running;
    (*s).current = next;
    (*s).switches += 1;
    // The IRQ stubs restore XMM state from this pointer on their exit path,
    // so a resumed thread finds its own state regardless of who switched in.
    cpu::set_current_fx_ptr(fx_ptr(next));
    // The next thread (or the resumed one) must find the scheduler cell free,
    // while IF stays 0 so no IRQ can observe the half-switched state.
    unsafe {
        SCHED.release_irq_off();
    }
    snake_context_switch(&mut (*cur).rsp, (*next).rsp);
    // Resumed: reclaim the lock flag (IF is still 0; the thread that switched
    // to us released it right before its own `snake_context_switch`).
    unsafe {
        // IF is already 0 across the switch; the saved state is not needed.
        let _ = SCHED.lock_irq_off();
    }
}

/// Called from the timer IRQ (IF=0) once per tick with the new tick count.
/// Wakes expired sleepers and accounts the running thread's time slice; never
/// allocates, prints or switches (the switch happens in `preempt_point`).
pub fn on_tick(now: u64) {
    // SAFETY: called from the timer IRQ handler with IF=0; all list
    // operations are intrusive (no allocation).
    with_sched(|s| unsafe {
        if (*s).current.is_null() {
            return;
        }
        // Move every sleeper whose deadline arrived to the ready queue.
        let mut t = (*s).sleep_head;
        while !t.is_null() {
            let next = (*t).sleep_next;
            if (*t).wake_tick <= now {
                sleep_unlink(s, t);
                (*t).woken_externally = false;
                (*t).state = State::Ready;
                ready_push_back(s, t);
            }
            t = next;
        }
        let cur = (*s).current;
        if (*cur).is_idle {
            // The idle thread only runs while nothing is ready; a woken
            // sleeper (or freshly spawned thread) needs an immediate switch.
            if !(*s).ready_head.is_null() {
                (*s).need_resched = true;
            }
        } else {
            if (*s).slice_left > 0 {
                (*s).slice_left -= 1;
            }
            if (*s).slice_left == 0 {
                (*s).need_resched = true;
            }
        }
    });
}

/// Preemption point on the IRQ return path (after the EOI was sent, still
/// with IF=0). Switches threads when `on_tick` asked for a reschedule; the
/// interrupted thread's IRQ frame stays on its own stack.
pub fn preempt_point() {
    // SAFETY: called from `irq_dispatch` with IF=0; IF stays 0.
    unsafe {
        let s = SCHED.lock_irq_off();
        if !(*s).current.is_null() && (*s).need_resched {
            schedule_locked(s);
        }
        SCHED.release_irq_off();
    }
}
