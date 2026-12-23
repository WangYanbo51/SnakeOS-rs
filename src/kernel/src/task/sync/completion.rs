//! One-shot completion with timeout (selftest builds).

use super::*;

// ---------------------------------------------------------------------------
// One-shot completion with timeout
// ---------------------------------------------------------------------------

struct CompletionState {
    done: bool,
    waiters: VecDeque<u64>,
}

pub struct Completion {
    state: UnsafeCell<CompletionState>,
}

// SAFETY: single-core kernel; state is only touched in IF=0 critical sections.
unsafe impl Sync for Completion {}

impl Completion {
    pub const fn new() -> Self {
        Self {
            state: UnsafeCell::new(CompletionState {
                done: false,
                waiters: VecDeque::new(),
            }),
        }
    }

    /// Mark the completion done and wake every waiter. Safe from IRQ context
    /// (no allocation).
    pub fn complete(&self) {
        let was = cpu::irq_save();
        // SAFETY: single-core; IF=0 gives exclusive access to the state.
        unsafe {
            let st = &mut *self.state.get();
            st.done = true;
            while let Some(tid) = st.waiters.pop_back() {
                thread::wake(tid);
            }
        }
        cpu::irq_restore(was);
    }

    pub fn is_completed(&self) -> bool {
        let was = cpu::irq_save();
        let done = unsafe { (*self.state.get()).done };
        cpu::irq_restore(was);
        done
    }

    pub fn waiter_count(&self) -> usize {
        let was = cpu::irq_save();
        let n = unsafe { (*self.state.get()).waiters.len() };
        cpu::irq_restore(was);
        n
    }

    /// Wait until the completion is done. Panics in IRQ context.
    pub fn wait(&self) {
        if !blocking_allowed() {
            panic!("sync: completion wait in interrupt context (interrupts disabled)");
        }
        COMP_WAITS.fetch_add(1, Ordering::Relaxed);
        let tid = thread::current_tid();
        loop {
            let was = cpu::irq_save();
            // SAFETY: single-core; IF=0 gives exclusive access to the state.
            let done = unsafe {
                let st = &mut *self.state.get();
                if st.done {
                    true
                } else {
                    st.waiters.push_back(tid);
                    false
                }
            };
            if done {
                cpu::irq_restore(was);
                return;
            }
            thread::block_current();
            cpu::irq_restore(was);
        }
    }

    /// Wait up to `timeout_ms` for completion. Returns true when completed,
    /// false on timeout. Panics in IRQ context.
    pub fn wait_timeout(&self, timeout_ms: u64) -> bool {
        if !blocking_allowed() {
            panic!("sync: completion wait in interrupt context (interrupts disabled)");
        }
        COMP_WAITS.fetch_add(1, Ordering::Relaxed);
        let tid = thread::current_tid();
        let ms_per_tick = (1000 / time::TICK_HZ).max(1);
        let ticks = if timeout_ms == 0 {
            0
        } else {
            (timeout_ms + ms_per_tick - 1) / ms_per_tick
        };
        let deadline = time::ticks().saturating_add(ticks);
        loop {
            let was = cpu::irq_save();
            let ptr = self.state.get();
            // SAFETY: single-core; IF=0 gives exclusive access to the state.
            let done = unsafe {
                let st = &mut *ptr;
                if st.done {
                    true
                } else {
                    st.waiters.push_back(tid);
                    false
                }
            };
            if done {
                cpu::irq_restore(was);
                return true;
            }
            let signaled = thread::block_until_or_wake(deadline);
            // Resumed with IF=0 still held; re-borrow the state to finish the
            // handshake (complete() may have run at the deadline boundary).
            let (done_now, timed_out) = unsafe {
                let st = &mut *ptr;
                if signaled {
                    (st.done, false)
                } else {
                    if let Some(pos) = st.waiters.iter().position(|&x| x == tid) {
                        st.waiters.remove(pos);
                    }
                    (st.done, true)
                }
            };
            cpu::irq_restore(was);
            if done_now {
                return true;
            }
            if timed_out {
                return false;
            }
        }
    }
}
