//! Process-private synchronization. Do not unmap a word while it has waiters.
use super::{call, errno, syscall::*, Errno};
use core::{
    cell::UnsafeCell,
    marker::PhantomData,
    ops::{Deref, DerefMut},
    sync::atomic::{
        AtomicU32,
        Ordering::{Acquire, Relaxed, Release},
    },
};

/// Sleep only if the word still equals expected. -1 means no deadline.
/// Recheck the predicate after wakeup. This call does not supply memory ordering.
pub fn futex_wait(word: &AtomicU32, expected: u32, timeout_ms: i64) -> Result<(), Errno> {
    // SAFETY: the aligned word is live for the entire wait.
    unsafe {
        call(
            SYS_FUTEX_WAIT,
            word.as_ptr() as u64,
            expected as u64,
            timeout_ms as u64,
        )
    }
    .map(|_| ())
}

pub fn futex_wake(word: &AtomicU32, count: u32) -> Result<u32, Errno> {
    // SAFETY: the kernel only reads the word during this call.
    unsafe { call(SYS_FUTEX_WAKE, word.as_ptr() as u64, count as u64, 0) }.map(|n| n as u32)
}

/// Interrupt an existing wait with EINTR. No cancellation is queued.
pub fn futex_cancel(tid: u64) -> Result<(), Errno> {
    // SAFETY: scalar arguments only.
    unsafe { call(SYS_FUTEX_CANCEL, tid, 0, 0) }.map(|_| ())
}

pub struct Mutex<T> {
    // 0 free, 1 held, 2 held with possible sleepers.
    state: AtomicU32,
    value: UnsafeCell<T>,
}

// SAFETY: only the holder of the acquire/release lock accesses the cell.
unsafe impl<T: Send> Sync for Mutex<T> {}

impl<T> Mutex<T> {
    pub const fn new(value: T) -> Self {
        Self {
            state: AtomicU32::new(0),
            value: UnsafeCell::new(value),
        }
    }

    pub fn try_lock(&self) -> Option<MutexGuard<'_, T>> {
        self.state
            .compare_exchange(0, 1, Acquire, Relaxed)
            .ok()
            .map(|_| MutexGuard(self, PhantomData))
    }

    /// Non-recursive and uninterruptible. Release the guard before thread exit.
    pub fn lock(&self) -> MutexGuard<'_, T> {
        if let Some(guard) = self.try_lock() {
            return guard;
        }
        while self.state.swap(2, Acquire) != 0 {
            match futex_wait(&self.state, 2, -1) {
                Ok(()) | Err(errno::EAGAIN | errno::EINTR) => {}
                Err(_) => panic!("mutex wait failed"),
            }
        }
        MutexGuard(self, PhantomData)
    }
}

#[must_use]
pub struct MutexGuard<'a, T>(&'a Mutex<T>, PhantomData<*mut ()>);

impl<T> Deref for MutexGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: the guard holds the lock.
        unsafe { &*self.0.value.get() }
    }
}

impl<T> DerefMut for MutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: unique guard borrow with the lock held.
        unsafe { &mut *self.0.value.get() }
    }
}

impl<T> Drop for MutexGuard<'_, T> {
    fn drop(&mut self) {
        if self.0.state.swap(0, Release) == 2 {
            futex_wake(&self.0.state, 1).expect("mutex wake failed");
        }
    }
}

#[derive(Default)]
pub struct Condvar(AtomicU32);

impl Condvar {
    pub const fn new() -> Self {
        Self(AtomicU32::new(0))
    }

    /// Always reacquires the mutex, including after timeout or cancellation.
    /// Check the predicate in a loop with the same mutex.
    pub fn wait<'a, T>(
        &self,
        guard: MutexGuard<'a, T>,
        timeout_ms: i64,
    ) -> (MutexGuard<'a, T>, Result<(), Errno>) {
        let mutex = guard.0;
        // Snapshot before unlocking so a notification in the gap causes EAGAIN.
        let seq = self.0.load(Relaxed);
        drop(guard);
        let result = match futex_wait(&self.0, seq, timeout_ms) {
            Err(errno::EAGAIN) => Ok(()),
            other => other,
        };
        (mutex.lock(), result)
    }

    fn notify(&self, count: u32) {
        self.0.fetch_add(1, Release);
        futex_wake(&self.0, count).expect("condvar wake failed");
    }

    pub fn notify_one(&self) {
        self.notify(1);
    }
    pub fn notify_all(&self) {
        self.notify(u32::MAX);
    }
}
