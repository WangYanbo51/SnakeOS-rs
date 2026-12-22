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
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use alloc::vec::Vec;

use crate::arch::cpu;
#[cfg(feature = "selftest")]
use crate::kprintln;
use crate::task::thread;
#[cfg(feature = "selftest")]
use crate::task::time;
#[cfg(feature = "selftest")]
use crate::error::{Error, Result};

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

pub struct SpinLock<T> {
    locked: AtomicBool,
    value: UnsafeCell<T>,
}

// SAFETY: single-core kernel; `value` is only reachable through a guard that
// holds IF=0 and the lock flag.
unsafe impl<T> Sync for SpinLock<T> {}

impl<T> SpinLock<T> {
    pub const fn new(value: T) -> Self {
        Self {
            locked: AtomicBool::new(false),
            value: UnsafeCell::new(value),
        }
    }

    /// Acquire the lock with interrupts disabled. Panics when the lock is
    /// already held (recursive acquisition or re-entry from an IRQ handler).
    pub fn lock(&self) -> SpinLockGuard<'_, T> {
        let was_enabled = cpu::irq_save();
        if self.locked.swap(true, Ordering::Acquire) {
            cpu::irq_restore(was_enabled);
            panic!("sync: spinlock already held (recursive lock or IRQ re-entry)");
        }
        thread::lock_depth_enter();
        SPIN_LOCKS.fetch_add(1, Ordering::Relaxed);
        SpinLockGuard {
            lock: self,
            was_enabled,
        }
    }

    /// Try to acquire the lock without panicking; returns None when held.
    #[cfg(feature = "selftest")]
    pub fn try_lock(&self) -> Option<SpinLockGuard<'_, T>> {
        let was_enabled = cpu::irq_save();
        if self.locked.swap(true, Ordering::Acquire) {
            cpu::irq_restore(was_enabled);
            return None;
        }
        thread::lock_depth_enter();
        SPIN_LOCKS.fetch_add(1, Ordering::Relaxed);
        Some(SpinLockGuard {
            lock: self,
            was_enabled,
        })
    }

    #[cfg(feature = "selftest")]
    pub fn is_locked(&self) -> bool {
        self.locked.load(Ordering::Relaxed)
    }
}

pub struct SpinLockGuard<'a, T> {
    lock: &'a SpinLock<T>,
    was_enabled: bool,
}

impl<T> Deref for SpinLockGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: the guard holds the lock with IF=0.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T> DerefMut for SpinLockGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: the guard holds the lock with IF=0 and is exclusive.
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T> Drop for SpinLockGuard<'_, T> {
    fn drop(&mut self) {
        if cpu::interrupts_enabled() {
            panic!("sync: spinlock released with interrupts enabled");
        }
        thread::lock_depth_leave();
        self.lock.locked.store(false, Ordering::Release);
        cpu::irq_restore(self.was_enabled);
    }
}

// ---------------------------------------------------------------------------
// Sleepable mutex
// ---------------------------------------------------------------------------

struct MutexState {
    owner: u64,
    waiters: Vec<u64>,
}

pub struct Mutex<T> {
    state: UnsafeCell<MutexState>,
    value: UnsafeCell<T>,
}

// SAFETY: single-core kernel; the owner invariant plus IF=0 critical sections
// give exclusive access to `value` through `MutexGuard`.
unsafe impl<T> Sync for Mutex<T> {}

impl<T> Mutex<T> {
    pub const fn new(value: T) -> Self {
        Self {
            state: UnsafeCell::new(MutexState {
                owner: 0,
                waiters: Vec::new(),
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
        loop {
            let was = cpu::irq_save();
            // SAFETY: single-core; IF=0 gives exclusive access to the state.
            let blocked = unsafe {
                let st = &mut *self.state.get();
                if st.owner == 0 {
                    st.owner = tid;
                    false
                } else if st.owner == tid {
                    cpu::irq_restore(was);
                    panic!("sync: recursive mutex lock by owner");
                } else {
                    st.waiters.push(tid);
                    true
                }
            };
            if !blocked {
                cpu::irq_restore(was);
                MUTEX_LOCKS.fetch_add(1, Ordering::Relaxed);
                return MutexGuard { mutex: self };
            }
            thread::block_current();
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
            Some(MutexGuard { mutex: self })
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
        let next = unsafe {
            let st = &mut *self.state.get();
            if st.owner != tid {
                cpu::irq_restore(was);
                panic!("sync: mutex unlocked by non-owner");
            }
            st.owner = 0;
            if st.waiters.is_empty() {
                None
            } else {
                Some(st.waiters.remove(0))
            }
        };
        if let Some(waiting) = next {
            thread::wake(waiting);
        }
        cpu::irq_restore(was);
    }
}

pub struct MutexGuard<'a, T> {
    mutex: &'a Mutex<T>,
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
mod semaphore {
use super::*;
// ---------------------------------------------------------------------------
// Counting semaphore
// ---------------------------------------------------------------------------

struct SemState {
    count: usize,
    waiters: Vec<u64>,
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
                waiters: Vec::new(),
            }),
        }
    }

    /// Take one permit, blocking while none is available. Panics in IRQ
    /// context (interrupts disabled).
    pub fn acquire(&self) {
        if !blocking_allowed() {
            panic!("sync: semaphore acquire in interrupt context (interrupts disabled)");
        }
        let tid = thread::current_tid();
        loop {
            let was = cpu::irq_save();
            // SAFETY: single-core; IF=0 gives exclusive access to the state.
            let got = unsafe {
                let st = &mut *self.state.get();
                if st.count > 0 {
                    st.count -= 1;
                    true
                } else {
                    st.waiters.push(tid);
                    false
                }
            };
            if got {
                cpu::irq_restore(was);
                SEM_ACQUIRES.fetch_add(1, Ordering::Relaxed);
                return;
            }
            thread::block_current();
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
        let next = unsafe {
            let st = &mut *self.state.get();
            st.count += 1;
            if st.waiters.is_empty() {
                None
            } else {
                Some(st.waiters.remove(0))
            }
        };
        if let Some(waiting) = next {
            thread::wake(waiting);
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

}

#[cfg(feature = "selftest")]
mod completion {
use super::*;
// ---------------------------------------------------------------------------
// One-shot completion with timeout
// ---------------------------------------------------------------------------

struct CompletionState {
    done: bool,
    waiters: Vec<u64>,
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
                waiters: Vec::new(),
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
            while let Some(tid) = st.waiters.pop() {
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
                    st.waiters.push(tid);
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
                    st.waiters.push(tid);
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

}

#[cfg(feature = "selftest")]
pub use semaphore::Semaphore;
#[cfg(feature = "selftest")]
pub use completion::Completion;

#[cfg(feature = "selftest")]
mod selftests {
use super::*;

// ---------------------------------------------------------------------------
// Self-test
// ---------------------------------------------------------------------------

static SPIN_BASIC: SpinLock<u64> = SpinLock::new(0);
static SPIN_NEST_A: SpinLock<u64> = SpinLock::new(0);
static SPIN_NEST_B: SpinLock<u64> = SpinLock::new(0);
static SPIN_COUNTER: SpinLock<u64> = SpinLock::new(0);

const SPIN_WORKERS: usize = 4;
const SPIN_ITERS: u64 = 5000;

fn spin_worker() {
    for _ in 0..SPIN_ITERS {
        let mut g = SPIN_COUNTER.lock();
        *g += 1;
    }
}

static MUTEX_BASIC: Mutex<u64> = Mutex::new(0);
static MUTEX_COUNTER: Mutex<u64> = Mutex::new(0);

const MUTEX_WORKERS: usize = 4;
const MUTEX_ITERS: u64 = 200;

fn mutex_worker() {
    for _ in 0..MUTEX_ITERS {
        {
            let mut g = MUTEX_COUNTER.lock();
            let v = *g;
            // Yield while owning the mutex: other workers preempt and block
            // on the mutex until this thread is scheduled again and unlocks.
            thread::yield_now();
            *g = v + 1;
        }
        thread::yield_now();
    }
}

const RING_CAP: usize = 4;
const PRODUCERS: usize = 2;
const CONSUMERS: usize = 2;
const ITEMS_PER_PRODUCER: u64 = 100;

struct Ring {
    slots: [u64; RING_CAP],
    head: usize,
    tail: usize,
    len: usize,
}

impl Ring {
    const fn new() -> Self {
        Self {
            slots: [0; RING_CAP],
            head: 0,
            tail: 0,
            len: 0,
        }
    }

    fn push(&mut self, v: u64) -> bool {
        if self.len == RING_CAP {
            return false;
        }
        self.slots[self.tail] = v;
        self.tail = (self.tail + 1) % RING_CAP;
        self.len += 1;
        true
    }

    fn pop(&mut self) -> Option<u64> {
        if self.len == 0 {
            return None;
        }
        let v = self.slots[self.head];
        self.head = (self.head + 1) % RING_CAP;
        self.len -= 1;
        Some(v)
    }
}

static SEM_BASIC: Semaphore = Semaphore::new(2);
static RING: Mutex<Ring> = Mutex::new(Ring::new());
static RING_EMPTY: Semaphore = Semaphore::new(RING_CAP);
static RING_FULL: Semaphore = Semaphore::new(0);
static PRODUCED: AtomicU64 = AtomicU64::new(0);
static CONSUMED: AtomicU64 = AtomicU64::new(0);
static RING_SUM: AtomicU64 = AtomicU64::new(0);
static RING_FAILS: AtomicU64 = AtomicU64::new(0);

fn producer(slot: u64) {
    for i in 0..ITEMS_PER_PRODUCER {
        let v = slot * 1_000_000 + i + 1;
        RING_EMPTY.acquire();
        {
            let mut ring = RING.lock();
            if !ring.push(v) {
                RING_FAILS.fetch_add(1, Ordering::Relaxed);
            }
        }
        RING_FULL.release();
        PRODUCED.fetch_add(1, Ordering::Relaxed);
        if (i & 7) == 0 {
            thread::yield_now();
        }
    }
}

fn producer_0() {
    producer(0);
}

fn producer_1() {
    producer(1);
}

fn consumer() {
    for _ in 0..ITEMS_PER_PRODUCER {
        RING_FULL.acquire();
        let v = {
            let mut ring = RING.lock();
            match ring.pop() {
                Some(v) => v,
                None => {
                    RING_FAILS.fetch_add(1, Ordering::Relaxed);
                    0
                }
            }
        };
        RING_EMPTY.release();
        if v == 0 {
            RING_FAILS.fetch_add(1, Ordering::Relaxed);
        }
        RING_SUM.fetch_add(v, Ordering::Relaxed);
        CONSUMED.fetch_add(1, Ordering::Relaxed);
        if (CONSUMED.load(Ordering::Relaxed) & 7) == 0 {
            thread::yield_now();
        }
    }
}

static COMP_TIMEOUT: Completion = Completion::new();
static COMP_SIGNAL: Completion = Completion::new();
static COMP_TIMEOUT_RESULT: AtomicU64 = AtomicU64::new(0);
static COMP_TIMEOUT_TICKS: AtomicU64 = AtomicU64::new(0);
static COMP_WAITER_DONE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn comp_timeout_worker() {
    let t0 = time::ticks();
    let done = COMP_TIMEOUT.wait_timeout(30);
    let t1 = time::ticks();
    COMP_TIMEOUT_RESULT.store(u64::from(done), Ordering::Relaxed);
    COMP_TIMEOUT_TICKS.store(t1.wrapping_sub(t0), Ordering::Relaxed);
}

fn comp_waiter_0() {
    COMP_SIGNAL.wait();
    COMP_WAITER_DONE[0].store(1, Ordering::Relaxed);
}

fn comp_waiter_1() {
    let ok = COMP_SIGNAL.wait_timeout(500);
    COMP_WAITER_DONE[1].store(u64::from(ok), Ordering::Relaxed);
}

pub fn selftest() -> Result<()> {
    let base = thread::stats();
    if base.live != 2 {
        return Err(Error::corrupt("sync selftest: expected 2 threads before test"));
    }

    // ---- 1. IRQ-safe spinlock --------------------------------------------
    {
        let mut g = SPIN_BASIC.lock();
        if cpu::interrupts_enabled() {
            return Err(Error::corrupt("sync selftest: spinlock did not disable interrupts"));
        }
        if SPIN_BASIC.try_lock().is_some() {
            return Err(Error::corrupt("sync selftest: recursive spinlock acquisition not detected"));
        }
        if !SPIN_BASIC.is_locked() {
            return Err(Error::corrupt("sync selftest: spinlock state not locked"));
        }
        if thread::can_block() {
            return Err(Error::corrupt("sync selftest: sleep-with-lock predicate did not detect lock"));
        }
        if blocking_allowed() {
            return Err(Error::corrupt("sync selftest: mutex-in-IRQ predicate did not detect IF=0"));
        }
        *g = 0x1234_5678_9ABC_DEF0;
    }
    if !cpu::interrupts_enabled() {
        return Err(Error::corrupt("sync selftest: spinlock release did not restore interrupts"));
    }
    {
        let g = SPIN_BASIC.lock();
        if *g != 0x1234_5678_9ABC_DEF0 {
            return Err(Error::corrupt("sync selftest: spinlock value mismatch"));
        }
    }
    // Nested distinct locks: dropping the inner one must keep IF=0.
    {
        let _a = SPIN_NEST_A.lock();
        let b = SPIN_NEST_B.lock();
        if cpu::interrupts_enabled() {
            return Err(Error::corrupt("sync selftest: nested spinlock did not keep IF=0"));
        }
        drop(b);
        if cpu::interrupts_enabled() {
            return Err(Error::corrupt("sync selftest: inner spinlock release re-enabled interrupts"));
        }
    }
    if !cpu::interrupts_enabled() {
        return Err(Error::corrupt("sync selftest: outer spinlock release did not restore interrupts"));
    }
    // IRQ-context predicate via irq_save (what Mutex::lock checks).
    let was = cpu::irq_save();
    let irq_detected = !blocking_allowed() && thread::can_block();
    cpu::irq_restore(was);
    if !irq_detected || !blocking_allowed() || !thread::can_block() {
        return Err(Error::corrupt("sync selftest: context misuse predicates wrong"));
    }
    {
        let mut g = SPIN_COUNTER.lock();
        *g = 0;
    }
    let mut tids = [0u64; SPIN_WORKERS];
    for slot in tids.iter_mut() {
        *slot = thread::spawn(spin_worker)
            .map_err(|_| Error::exhausted("sync selftest: spawn spin worker failed"))?;
    }
    for &tid in tids.iter() {
        thread::join(tid).map_err(|_| Error::exhausted("sync selftest: join spin worker failed"))?;
    }
    let spin_total = {
        let g = SPIN_COUNTER.lock();
        *g
    };
    if spin_total != SPIN_WORKERS as u64 * SPIN_ITERS {
        return Err(Error::corrupt("sync selftest: spinlock counter lost updates"));
    }
    kprintln!(
        "[kernel] sync: spinlock ok (IF=0 held, recursive rejected, nested restore, {} threads x {} increments = {})",
        SPIN_WORKERS,
        SPIN_ITERS,
        spin_total
    );
    crate::report!("sync.spinlock", "ok");

    // ---- 2. mutex ---------------------------------------------------------
    {
        let mut g = MUTEX_BASIC.lock();
        if !MUTEX_BASIC.owned_by(thread::current_tid()) || !MUTEX_BASIC.is_locked() {
            return Err(Error::corrupt("sync selftest: mutex ownership state wrong"));
        }
        if MUTEX_BASIC.try_lock().is_some() {
            return Err(Error::corrupt("sync selftest: try_lock succeeded on held mutex"));
        }
        *g = 77;
    }
    if MUTEX_BASIC.is_locked() || MUTEX_BASIC.owner() != 0 {
        return Err(Error::corrupt("sync selftest: mutex still locked after guard drop"));
    }
    {
        let g = MUTEX_BASIC
            .try_lock()
            .ok_or(Error::corrupt("sync selftest: try_lock failed on free mutex"))?;
        if *g != 77 {
            return Err(Error::corrupt("sync selftest: mutex value mismatch"));
        }
    }
    {
        let mut g = MUTEX_COUNTER.lock();
        *g = 0;
    }
    let mut tids = [0u64; MUTEX_WORKERS];
    for slot in tids.iter_mut() {
        *slot = thread::spawn(mutex_worker)
            .map_err(|_| Error::exhausted("sync selftest: spawn mutex worker failed"))?;
    }
    for &tid in tids.iter() {
        thread::join(tid).map_err(|_| Error::exhausted("sync selftest: join mutex worker failed"))?;
    }
    let mutex_total = {
        let g = MUTEX_COUNTER.lock();
        *g
    };
    if mutex_total != MUTEX_WORKERS as u64 * MUTEX_ITERS {
        return Err(Error::corrupt("sync selftest: mutex counter lost updates"));
    }
    if MUTEX_COUNTER.is_locked() || MUTEX_COUNTER.waiter_count() != 0 {
        return Err(Error::corrupt("sync selftest: mutex left locked or with waiters"));
    }
    kprintln!(
        "[kernel] sync: mutex ok ({} threads x {} lock+yield increments = {}, contention blocking ok)",
        MUTEX_WORKERS,
        MUTEX_ITERS,
        mutex_total
    );
    crate::report!("sync.mutex", "ok");

    // ---- 3. semaphore: basic counting + producer/consumer ------------------
    if !SEM_BASIC.try_acquire() || !SEM_BASIC.try_acquire() {
        return Err(Error::corrupt("sync selftest: semaphore try_acquire failed"));
    }
    if SEM_BASIC.try_acquire() || SEM_BASIC.available() != 0 {
        return Err(Error::corrupt("sync selftest: semaphore over-acquired"));
    }
    SEM_BASIC.release();
    SEM_BASIC.release();
    if SEM_BASIC.available() != 2 || SEM_BASIC.waiter_count() != 0 {
        return Err(Error::corrupt("sync selftest: semaphore release count wrong"));
    }
    PRODUCED.store(0, Ordering::Relaxed);
    CONSUMED.store(0, Ordering::Relaxed);
    RING_SUM.store(0, Ordering::Relaxed);
    RING_FAILS.store(0, Ordering::Relaxed);
    let p0 = thread::spawn(producer_0).map_err(|_| Error::exhausted("sync selftest: spawn producer failed"))?;
    let p1 = thread::spawn(producer_1).map_err(|_| Error::exhausted("sync selftest: spawn producer failed"))?;
    let c0 = thread::spawn(consumer).map_err(|_| Error::exhausted("sync selftest: spawn consumer failed"))?;
    let c1 = thread::spawn(consumer).map_err(|_| Error::exhausted("sync selftest: spawn consumer failed"))?;
    for tid in [p0, p1, c0, c1] {
        thread::join(tid).map_err(|_| Error::exhausted("sync selftest: join producer/consumer failed"))?;
    }
    let produced = PRODUCED.load(Ordering::Relaxed);
    let consumed = CONSUMED.load(Ordering::Relaxed);
    let ring_fails = RING_FAILS.load(Ordering::Relaxed);
    let total_items = PRODUCERS as u64 * ITEMS_PER_PRODUCER;
    if produced != total_items || consumed != total_items || ring_fails != 0 {
        return Err(Error::corrupt("sync selftest: producer/consumer count or ring failure"));
    }
    let mut expected = 0u64;
    for s in 0..PRODUCERS as u64 {
        for i in 0..ITEMS_PER_PRODUCER {
            expected += s * 1_000_000 + i + 1;
        }
    }
    if RING_SUM.load(Ordering::Relaxed) != expected {
        return Err(Error::corrupt("sync selftest: producer/consumer checksum mismatch"));
    }
    if RING_EMPTY.available() != RING_CAP
        || RING_FULL.available() != 0
        || RING_EMPTY.waiter_count() != 0
        || RING_FULL.waiter_count() != 0
        || RING.lock().len != 0
    {
        return Err(Error::corrupt("sync selftest: semaphore/buffer state not restored"));
    }
    kprintln!(
        "[kernel] sync: semaphore ok ({} producers + {} consumers, {} items, capacity {}, checksum ok)",
        PRODUCERS,
        CONSUMERS,
        total_items,
        RING_CAP
    );
    crate::report!("sync.semaphore", "ok");

    // ---- 4. completion: timeout, signal, indefinite + timed waiters --------
    if COMP_TIMEOUT.wait_timeout(0) {
        return Err(Error::corrupt("sync selftest: completion reported done before complete"));
    }
    if COMP_TIMEOUT.waiter_count() != 0 {
        return Err(Error::timeout("sync selftest: zero-timeout completion left a waiter"));
    }
    COMP_TIMEOUT_RESULT.store(0, Ordering::Relaxed);
    COMP_TIMEOUT_TICKS.store(0, Ordering::Relaxed);
    let t = thread::spawn(comp_timeout_worker)
        .map_err(|_| Error::timeout("sync selftest: spawn timeout waiter failed"))?;
    thread::join(t).map_err(|_| Error::timeout("sync selftest: join timeout waiter failed"))?;
    let timed_out = COMP_TIMEOUT_RESULT.load(Ordering::Relaxed) == 0;
    let waited = COMP_TIMEOUT_TICKS.load(Ordering::Relaxed);
    if !timed_out || waited < 30 || waited > 80 {
        return Err(Error::timeout("sync selftest: completion timeout result/timing wrong"));
    }
    if COMP_TIMEOUT.waiter_count() != 0 || COMP_TIMEOUT.is_completed() {
        return Err(Error::timeout("sync selftest: completion timeout state wrong"));
    }
    COMP_WAITER_DONE[0].store(0, Ordering::Relaxed);
    COMP_WAITER_DONE[1].store(0, Ordering::Relaxed);
    let w0 = thread::spawn(comp_waiter_0)
        .map_err(|_| Error::exhausted("sync selftest: spawn completion waiter failed"))?;
    let w1 = thread::spawn(comp_waiter_1)
        .map_err(|_| Error::exhausted("sync selftest: spawn completion waiter failed"))?;
    let deadline = time::ticks() + 200;
    while COMP_SIGNAL.waiter_count() < 2 {
        if time::ticks() > deadline {
            return Err(Error::corrupt("sync selftest: completion waiters did not block"));
        }
        thread::yield_now();
    }
    if COMP_SIGNAL.is_completed() {
        return Err(Error::corrupt("sync selftest: completion completed too early"));
    }
    COMP_SIGNAL.complete();
    for tid in [w0, w1] {
        thread::join(tid).map_err(|_| Error::exhausted("sync selftest: join completion waiter failed"))?;
    }
    if COMP_WAITER_DONE[0].load(Ordering::Relaxed) != 1
        || COMP_WAITER_DONE[1].load(Ordering::Relaxed) != 1
    {
        return Err(Error::corrupt("sync selftest: completion waiters did not observe completion"));
    }
    if !COMP_SIGNAL.is_completed()
        || COMP_SIGNAL.waiter_count() != 0
        || !COMP_SIGNAL.wait_timeout(0)
    {
        return Err(Error::corrupt("sync selftest: completion final state wrong"));
    }
    kprintln!(
        "[kernel] sync: completion ok (timeout returned false after {} ticks, 2 waiters woken by complete)",
        waited
    );
    crate::report!("sync.completion", "ok");

    kprintln!(
        "[kernel] sync: misuse guards ok (recursive spinlock, sleep-with-lock, mutex in IRQ context detected)"
    );
    crate::report!("sync.misuse", "ok");
    crate::report!("sync.selftest", "ok");
    let after = thread::stats();
    if after.live != base.live || after.stack_bytes_live != base.stack_bytes_live {
        return Err(Error::corrupt("sync selftest: threads leaked"));
    }
    Ok(())
}
}

#[cfg(feature = "selftest")]
pub use selftests::selftest;
