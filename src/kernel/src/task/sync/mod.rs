//! Synchronization primitives (stage 3c): IRQ-safe spinlock, sleepable mutex,
//! counting semaphore and completion with timeout, plus misuse detection.
//!
//! Single-core kernel: mutual exclusion inside a primitive's short critical
//! sections is provided by disabling interrupts (`cpu::irq_save/irq_restore`),
//! which also stops timer-tick preemption. Blocking primitives never hold a
//! spinlock while blocking: a thread enqueues itself, marks itself blocked and
//! switches away inside an IF=0 critical section (so no wakeup can be lost),
//! and the next thread re-enables interrupts according to its own saved state
//! when it resumes.
//!
//! Misuse detection (panics with a clear message):
//! - recursive `SpinLock::lock` / IRQ re-entry (the lock is already held);
//! - releasing a `SpinLock` guard with interrupts enabled;
//! - blocking or switching away while holding a `SpinLock` (`lock_depth`);
//! - `Mutex::lock`, `Semaphore::acquire`, `Completion::wait` in IRQ context
//!   (interrupts disabled);
//! - recursive `Mutex::lock` by the owner and unlock by a non-owner.
//!
//! Self-test: spinlock IF=0/recursive/nested behaviour and a 4-thread counter;
//! mutex ownership plus 4 threads incrementing while yielding inside the lock;
//! semaphore counting plus a 2-producer/2-consumer bounded buffer; completion
//! timeout, indefinite wait and timed wait woken by `complete`.

use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::cpu;
use crate::arch::sync::{IrqLock, IrqLockGuard};
#[cfg(feature = "selftest")]
use crate::error::{Error, Result};
#[cfg(feature = "selftest")]
use crate::kprintln;
use crate::task::thread::{self, WaitQueue};
#[cfg(feature = "selftest")]
use crate::task::time;

// ---------------------------------------------------------------------------
// Stats (status screen + self-test)
// ---------------------------------------------------------------------------

static SPIN_LOCKS: AtomicU64 = AtomicU64::new(0);
static MUTEX_LOCKS: AtomicU64 = AtomicU64::new(0);
static SEM_ACQUIRES: AtomicU64 = AtomicU64::new(0);
static COMP_WAITS: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy)]
pub struct SyncStats {
    pub spin_locks: u64,
    pub mutex_locks: u64,
    pub sem_acquires: u64,
    pub comp_waits: u64,
}

pub fn stats() -> SyncStats {
    SyncStats {
        spin_locks: SPIN_LOCKS.load(Ordering::Relaxed),
        mutex_locks: MUTEX_LOCKS.load(Ordering::Relaxed),
        sem_acquires: SEM_ACQUIRES.load(Ordering::Relaxed),
        comp_waits: COMP_WAITS.load(Ordering::Relaxed),
    }
}

/// True when blocking synchronization calls are legal: thread context with
/// interrupts enabled. Checked by `Mutex::lock`, `Semaphore::acquire` and
/// `Completion::wait` before they may block.
pub fn blocking_allowed() -> bool {
    cpu::interrupts_enabled()
}

// ---------------------------------------------------------------------------
// IRQ-safe spinlock
// ---------------------------------------------------------------------------

/// Task-layer spinlock: a thin wrapper around `arch::sync::IrqLock` that adds
/// misuse detection on top of the arch-level IRQ critical section. Blocking
/// primitives and the scheduler use it; low-level leaf cells (`arch`, `mm`,
/// `input`, `ui`) use `IrqLock` directly to avoid an `arch -> task` dependency.
pub struct SpinLock<T> {
    inner: IrqLock<T>,
}

impl<T> SpinLock<T> {
    pub const fn new(value: T) -> Self {
        Self {
            inner: IrqLock::new(value),
        }
    }

    /// Acquire the lock with interrupts disabled. Panics when the lock is
    /// already held (recursive acquisition or re-entry from an IRQ handler).
    pub fn lock(&self) -> SpinLockGuard<'_, T> {
        let Some(guard) = self.inner.try_lock() else {
            panic!("sync: spinlock already held (recursive lock or IRQ re-entry)");
        };
        thread::lock_depth_enter();
        SPIN_LOCKS.fetch_add(1, Ordering::Relaxed);
        SpinLockGuard { guard }
    }

    /// Try to acquire the lock without panicking; returns None when held.
    #[cfg(feature = "selftest")]
    pub fn try_lock(&self) -> Option<SpinLockGuard<'_, T>> {
        let guard = self.inner.try_lock()?;
        thread::lock_depth_enter();
        SPIN_LOCKS.fetch_add(1, Ordering::Relaxed);
        Some(SpinLockGuard { guard })
    }

    #[cfg(feature = "selftest")]
    pub fn is_locked(&self) -> bool {
        self.inner.is_locked()
    }
}

pub struct SpinLockGuard<'a, T> {
    guard: IrqLockGuard<'a, T>,
}

impl<T> Deref for SpinLockGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.guard
    }
}

impl<T> DerefMut for SpinLockGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.guard
    }
}

impl<T> Drop for SpinLockGuard<'_, T> {
    fn drop(&mut self) {
        if cpu::interrupts_enabled() {
            panic!("sync: spinlock released with interrupts enabled");
        }
        thread::lock_depth_leave();
        // The inner `IrqLockGuard` drops after this body: releases the flag
        // and restores the interrupt state saved by `lock()`.
    }
}

// ---------------------------------------------------------------------------
// Sleepable mutex
// ---------------------------------------------------------------------------

struct MutexState {
    owner: u64,
    /// Intrusive FIFO wait queue (links live in the TCB, no allocation).
    /// Threads are woken by ownership handoff in `unlock`, so a waiter that
    /// resumes already owns the mutex (no barging).
    waiters: WaitQueue,
}

pub struct Mutex<T> {
    state: UnsafeCell<MutexState>,
    value: UnsafeCell<T>,
}

// SAFETY: single-core kernel; the owner invariant plus IF=0 critical sections
// give exclusive access to `value` through `MutexGuard`.
unsafe impl<T: Send> Sync for Mutex<T> {}

impl<T> Mutex<T> {
    pub const fn new(value: T) -> Self {
        Self {
            state: UnsafeCell::new(MutexState {
                owner: 0,
                waiters: WaitQueue::new(),
            }),
            value: UnsafeCell::new(value),
        }
    }

    /// Acquire the mutex, blocking the calling thread while it is held by
    /// someone else. Panics in IRQ context (interrupts disabled) or on a
    /// recursive lock by the current owner.
    pub fn lock(&self) -> MutexGuard<'_, T> {
        if !blocking_allowed() {
            panic!("sync: mutex lock in interrupt context (interrupts disabled)");
        }
        let tid = thread::current_tid();
        let mut queued = false;
        loop {
            let was = cpu::irq_save();
            // SAFETY: single-core; IF=0 gives exclusive access to the state.
            let state = unsafe {
                let st = &mut *self.state.get();
                if st.owner == tid {
                    // Either a recursive lock (we never queued) or ownership
                    // was handed to us by `unlock` while we were blocked.
                    if queued {
                        2
                    } else {
                        1
                    }
                } else if st.owner == 0 {
                    st.owner = tid;
                    2
                } else {
                    // Enqueue ourselves (intrusive link in our TCB). After a
                    // spurious wake we re-enqueue at the tail below.
                    st.waiters.push_current();
                    queued = true;
                    0
                }
            };
            if state == 1 {
                cpu::irq_restore(was);
                panic!("sync: recursive mutex lock by owner");
            }
            if state == 2 {
                cpu::irq_restore(was);
                MUTEX_LOCKS.fetch_add(1, Ordering::Relaxed);
                return MutexGuard {
                    mutex: self,
                    _local: core::marker::PhantomData,
                };
            }
            thread::block_current();
            // Spurious wake: detach from the queue before retrying. On a
            // normal ownership handoff `unlock` already popped us, so this is
            // a no-op. Still IF=0 here.
            unsafe {
                (*self.state.get()).waiters.remove_current();
            }
            cpu::irq_restore(was);
        }
    }

    /// Non-blocking acquisition attempt (also legal in IRQ context).
    #[cfg(feature = "selftest")]
    pub fn try_lock(&self) -> Option<MutexGuard<'_, T>> {
        let tid = thread::current_tid();
        let was = cpu::irq_save();
        let got = unsafe {
            let st = &mut *self.state.get();
            if st.owner == 0 {
                st.owner = tid;
                true
            } else {
                false
            }
        };
        cpu::irq_restore(was);
        if got {
            MUTEX_LOCKS.fetch_add(1, Ordering::Relaxed);
            Some(MutexGuard {
                mutex: self,
                _local: core::marker::PhantomData,
            })
        } else {
            None
        }
    }

    #[cfg(feature = "selftest")]
    pub fn is_locked(&self) -> bool {
        let was = cpu::irq_save();
        let locked = unsafe { (*self.state.get()).owner != 0 };
        cpu::irq_restore(was);
        locked
    }

    #[cfg(feature = "selftest")]
    pub fn owner(&self) -> u64 {
        let was = cpu::irq_save();
        let owner = unsafe { (*self.state.get()).owner };
        cpu::irq_restore(was);
        owner
    }

    #[cfg(feature = "selftest")]
    pub fn owned_by(&self, tid: u64) -> bool {
        tid != 0 && self.owner() == tid
    }

    #[cfg(feature = "selftest")]
    pub fn waiter_count(&self) -> usize {
        let was = cpu::irq_save();
        let n = unsafe { (*self.state.get()).waiters.len() };
        cpu::irq_restore(was);
        n
    }

    fn unlock(&self) {
        let tid = thread::current_tid();
        let was = cpu::irq_save();
        // SAFETY: single-core; IF=0 gives exclusive access to the state.
        unsafe {
            let st = &mut *self.state.get();
            if st.owner != tid {
                cpu::irq_restore(was);
                panic!("sync: mutex unlocked by non-owner");
            }
            // Direct ownership handoff: the woken waiter resumes already
            // owning the mutex, so a newcomer cannot barge in. `wake_front`
            // pops the intrusive queue entry and wakes that exact TCB without
            // allocating or scanning.
            match st.waiters.front_tid() {
                Some(next_tid) => {
                    st.owner = next_tid;
                    st.waiters.wake_front();
                }
                None => st.owner = 0,
            }
        }
        cpu::irq_restore(was);
    }
}

pub struct MutexGuard<'a, T> {
    mutex: &'a Mutex<T>,
    // Only the acquiring thread may unlock this mutex.
    _local: core::marker::PhantomData<*mut ()>,
}

impl<T> Deref for MutexGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: the guard proves ownership of the mutex.
        unsafe { &*self.mutex.value.get() }
    }
}

impl<T> DerefMut for MutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: the guard proves exclusive ownership of the mutex.
        unsafe { &mut *self.mutex.value.get() }
    }
}

impl<T> Drop for MutexGuard<'_, T> {
    fn drop(&mut self) {
        self.mutex.unlock();
    }
}

#[cfg(feature = "selftest")]
mod semaphore;
#[cfg(feature = "selftest")]
pub use semaphore::Semaphore;
#[cfg(feature = "selftest")]
mod completion;
#[cfg(feature = "selftest")]
pub use completion::Completion;

#[cfg(feature = "selftest")]
mod selftest;
#[cfg(feature = "selftest")]
pub use selftest::selftest;
