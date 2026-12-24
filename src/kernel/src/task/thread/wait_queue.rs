//! Intrusive FIFO for blocking primitives.
use super::{current_ptr, wake_ref, with_sched, Thread};
use core::ptr;

/// FIFO wait queue embedded in a blocking primitive. The queue links live in
/// the TCB (`wait_next`), so enqueue, dequeue and wake never allocate and are
/// safe with IF=0 or in IRQ context. Every operation must be performed in an
/// IF=0 critical section on the single core.
pub struct WaitQueue {
    head: *mut Thread,
    tail: *mut Thread,
    count: usize,
}

// SAFETY: Moving the queue transfers its links, not the TCBs. Waiters stay
// live until dequeued and all link operations require IF=0 on the sole CPU.
unsafe impl Send for WaitQueue {}

impl WaitQueue {
    pub const fn new() -> Self {
        Self {
            head: ptr::null_mut(),
            tail: ptr::null_mut(),
            count: 0,
        }
    }

    #[cfg(feature = "selftest")]
    pub fn len(&self) -> usize {
        self.count
    }

    /// Append `t` to the tail of the queue.
    ///
    /// SAFETY: caller holds IF=0 and `t` is not currently queued anywhere.
    unsafe fn push(&mut self, t: *mut Thread) {
        (*t).wait_next = ptr::null_mut();
        if self.tail.is_null() {
            self.head = t;
        } else {
            (*self.tail).wait_next = t;
        }
        self.tail = t;
        self.count += 1;
    }

    /// Append the calling thread to the queue. Must be called with IF=0.
    pub fn push_current(&mut self) {
        let t = current_ptr();
        // SAFETY: current TCB is live, running and not on any wait queue
        // (callers remove themselves before re-enqueueing).
        unsafe { self.push(t) };
    }

    /// Unlink `t` if it is queued (O(n), used by timeout / spurious-wake
    /// paths only). Returns true when it was removed.
    ///
    /// SAFETY: caller holds IF=0 and `t` points at a live TCB.
    unsafe fn remove(&mut self, t: *mut Thread) -> bool {
        let mut prev: *mut Thread = ptr::null_mut();
        let mut p = self.head;
        while !p.is_null() {
            if p == t {
                let next = (*p).wait_next;
                if prev.is_null() {
                    self.head = next;
                } else {
                    (*prev).wait_next = next;
                }
                if self.tail == p {
                    self.tail = prev;
                }
                (*p).wait_next = ptr::null_mut();
                self.count -= 1;
                return true;
            }
            prev = p;
            p = (*p).wait_next;
        }
        false
    }

    /// Unlink the calling thread if it is still queued. Must be called with
    /// IF=0.
    pub fn remove_current(&mut self) -> bool {
        let t = current_ptr();
        // SAFETY: current TCB is live and IF=0 is held.
        unsafe { self.remove(t) }
    }

    /// Thread id of the front waiter, without dequeuing it (used by the mutex
    /// to hand ownership to the waiter before waking it).
    pub fn front_tid(&self) -> Option<u64> {
        if self.head.is_null() {
            None
        } else {
            // SAFETY: head points at a live queued TCB.
            Some(unsafe { (*self.head).tid })
        }
    }

    /// Pop the front waiter (if any) and make it runnable. Returns true when a
    /// waiter was popped. Allocation-free and safe in IRQ context.
    pub fn wake_front(&mut self) -> bool {
        let t = self.head;
        if t.is_null() {
            return false;
        }
        let next = unsafe { (*t).wait_next };
        self.head = next;
        if next.is_null() {
            self.tail = ptr::null_mut();
        }
        unsafe {
            (*t).wait_next = ptr::null_mut();
        }
        self.count -= 1;
        with_sched(|s| unsafe { wake_ref(s, t) });
        true
    }

    /// Pop and wake every waiter in FIFO order. Allocation-free and safe in
    /// IRQ context.
    #[cfg(feature = "selftest")]
    pub fn wake_all(&mut self) {
        while self.wake_front() {}
    }
}
