//! Counting semaphore (selftest builds).

use super::*;

// ---------------------------------------------------------------------------
// Counting semaphore
// ---------------------------------------------------------------------------

struct SemState {
    count: usize,
    waiters: WaitQueue,
}

pub struct Semaphore {
    state: UnsafeCell<SemState>,
}

// SAFETY: single-core kernel; state is only touched in IF=0 critical sections.
unsafe impl Sync for Semaphore {}

impl Semaphore {
    pub const fn new(count: usize) -> Self {
        Self {
            state: UnsafeCell::new(SemState {
                count,
                waiters: WaitQueue::new(),
            }),
        }
    }

    /// Take one permit, blocking while none is available. Panics in IRQ
    /// context (interrupts disabled).
    pub fn acquire(&self) {
        if !blocking_allowed() {
            panic!("sync: semaphore acquire in interrupt context (interrupts disabled)");
        }
        loop {
            let was = cpu::irq_save();
            // SAFETY: single-core; IF=0 gives exclusive access to the state.
            let got = unsafe {
                let st = &mut *self.state.get();
                if st.count > 0 {
                    st.count -= 1;
                    true
                } else {
                    st.waiters.push_current();
                    false
                }
            };
            if got {
                cpu::irq_restore(was);
                SEM_ACQUIRES.fetch_add(1, Ordering::Relaxed);
                return;
            }
            thread::block_current();
            // Spurious wake: unlink before retrying (no-op if `release`
            // already popped us).
            unsafe {
                (*self.state.get()).waiters.remove_current();
            }
            cpu::irq_restore(was);
        }
    }

    /// Non-blocking acquisition attempt (also legal in IRQ context).
    pub fn try_acquire(&self) -> bool {
        let was = cpu::irq_save();
        let got = unsafe {
            let st = &mut *self.state.get();
            if st.count > 0 {
                st.count -= 1;
                true
            } else {
                false
            }
        };
        cpu::irq_restore(was);
        if got {
            SEM_ACQUIRES.fetch_add(1, Ordering::Relaxed);
        }
        got
    }

    /// Return one permit, waking a blocked waiter if there is one. Safe from
    /// IRQ context (no allocation).
    pub fn release(&self) {
        let was = cpu::irq_save();
        // SAFETY: single-core; IF=0 gives exclusive access to the state.
        unsafe {
            let st = &mut *self.state.get();
            st.count += 1;
            st.waiters.wake_front();
        }
        cpu::irq_restore(was);
    }

    pub fn available(&self) -> usize {
        let was = cpu::irq_save();
        let n = unsafe { (*self.state.get()).count };
        cpu::irq_restore(was);
        n
    }

    pub fn waiter_count(&self) -> usize {
        let was = cpu::irq_save();
        let n = unsafe { (*self.state.get()).waiters.len() };
        cpu::irq_restore(was);
        n
    }
}
