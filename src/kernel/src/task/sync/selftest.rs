//! Synchronization self-tests (selftest builds).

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
        return Err(Error::corrupt(
            "sync selftest: expected 2 threads before test",
        ));
    }

    // ---- 1. IRQ-safe spinlock --------------------------------------------
    {
        let mut g = SPIN_BASIC.lock();
        if cpu::interrupts_enabled() {
            return Err(Error::corrupt(
                "sync selftest: spinlock did not disable interrupts",
            ));
        }
        if SPIN_BASIC.try_lock().is_some() {
            return Err(Error::corrupt(
                "sync selftest: recursive spinlock acquisition not detected",
            ));
        }
        if !SPIN_BASIC.is_locked() {
            return Err(Error::corrupt("sync selftest: spinlock state not locked"));
        }
        if thread::can_block() {
            return Err(Error::corrupt(
                "sync selftest: sleep-with-lock predicate did not detect lock",
            ));
        }
        if blocking_allowed() {
            return Err(Error::corrupt(
                "sync selftest: mutex-in-IRQ predicate did not detect IF=0",
            ));
        }
        *g = 0x1234_5678_9ABC_DEF0;
    }
    if !cpu::interrupts_enabled() {
        return Err(Error::corrupt(
            "sync selftest: spinlock release did not restore interrupts",
        ));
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
            return Err(Error::corrupt(
                "sync selftest: nested spinlock did not keep IF=0",
            ));
        }
        drop(b);
        if cpu::interrupts_enabled() {
            return Err(Error::corrupt(
                "sync selftest: inner spinlock release re-enabled interrupts",
            ));
        }
    }
    if !cpu::interrupts_enabled() {
        return Err(Error::corrupt(
            "sync selftest: outer spinlock release did not restore interrupts",
        ));
    }
    // IRQ-context predicate via irq_save (what Mutex::lock checks).
    let was = cpu::irq_save();
    let irq_detected = !blocking_allowed() && thread::can_block();
    cpu::irq_restore(was);
    if !irq_detected || !blocking_allowed() || !thread::can_block() {
        return Err(Error::corrupt(
            "sync selftest: context misuse predicates wrong",
        ));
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
        thread::join(tid)
            .map_err(|_| Error::exhausted("sync selftest: join spin worker failed"))?;
    }
    let spin_total = {
        let g = SPIN_COUNTER.lock();
        *g
    };
    if spin_total != SPIN_WORKERS as u64 * SPIN_ITERS {
        return Err(Error::corrupt(
            "sync selftest: spinlock counter lost updates",
        ));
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
            return Err(Error::corrupt(
                "sync selftest: try_lock succeeded on held mutex",
            ));
        }
        *g = 77;
    }
    if MUTEX_BASIC.is_locked() || MUTEX_BASIC.owner() != 0 {
        return Err(Error::corrupt(
            "sync selftest: mutex still locked after guard drop",
        ));
    }
    {
        let g = MUTEX_BASIC.try_lock().ok_or(Error::corrupt(
            "sync selftest: try_lock failed on free mutex",
        ))?;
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
        thread::join(tid)
            .map_err(|_| Error::exhausted("sync selftest: join mutex worker failed"))?;
    }
    let mutex_total = {
        let g = MUTEX_COUNTER.lock();
        *g
    };
    if mutex_total != MUTEX_WORKERS as u64 * MUTEX_ITERS {
        return Err(Error::corrupt("sync selftest: mutex counter lost updates"));
    }
    if MUTEX_COUNTER.is_locked() || MUTEX_COUNTER.waiter_count() != 0 {
        return Err(Error::corrupt(
            "sync selftest: mutex left locked or with waiters",
        ));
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
        return Err(Error::corrupt(
            "sync selftest: semaphore try_acquire failed",
        ));
    }
    if SEM_BASIC.try_acquire() || SEM_BASIC.available() != 0 {
        return Err(Error::corrupt("sync selftest: semaphore over-acquired"));
    }
    SEM_BASIC.release();
    SEM_BASIC.release();
    if SEM_BASIC.available() != 2 || SEM_BASIC.waiter_count() != 0 {
        return Err(Error::corrupt(
            "sync selftest: semaphore release count wrong",
        ));
    }
    PRODUCED.store(0, Ordering::Relaxed);
    CONSUMED.store(0, Ordering::Relaxed);
    RING_SUM.store(0, Ordering::Relaxed);
    RING_FAILS.store(0, Ordering::Relaxed);
    let p0 = thread::spawn(producer_0)
        .map_err(|_| Error::exhausted("sync selftest: spawn producer failed"))?;
    let p1 = thread::spawn(producer_1)
        .map_err(|_| Error::exhausted("sync selftest: spawn producer failed"))?;
    let c0 = thread::spawn(consumer)
        .map_err(|_| Error::exhausted("sync selftest: spawn consumer failed"))?;
    let c1 = thread::spawn(consumer)
        .map_err(|_| Error::exhausted("sync selftest: spawn consumer failed"))?;
    for tid in [p0, p1, c0, c1] {
        thread::join(tid)
            .map_err(|_| Error::exhausted("sync selftest: join producer/consumer failed"))?;
    }
    let produced = PRODUCED.load(Ordering::Relaxed);
    let consumed = CONSUMED.load(Ordering::Relaxed);
    let ring_fails = RING_FAILS.load(Ordering::Relaxed);
    let total_items = PRODUCERS as u64 * ITEMS_PER_PRODUCER;
    if produced != total_items || consumed != total_items || ring_fails != 0 {
        return Err(Error::corrupt(
            "sync selftest: producer/consumer count or ring failure",
        ));
    }
    let mut expected = 0u64;
    for s in 0..PRODUCERS as u64 {
        for i in 0..ITEMS_PER_PRODUCER {
            expected += s * 1_000_000 + i + 1;
        }
    }
    if RING_SUM.load(Ordering::Relaxed) != expected {
        return Err(Error::corrupt(
            "sync selftest: producer/consumer checksum mismatch",
        ));
    }
    if RING_EMPTY.available() != RING_CAP
        || RING_FULL.available() != 0
        || RING_EMPTY.waiter_count() != 0
        || RING_FULL.waiter_count() != 0
        || RING.lock().len != 0
    {
        return Err(Error::corrupt(
            "sync selftest: semaphore/buffer state not restored",
        ));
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
        return Err(Error::corrupt(
            "sync selftest: completion reported done before complete",
        ));
    }
    if COMP_TIMEOUT.waiter_count() != 0 {
        return Err(Error::timeout(
            "sync selftest: zero-timeout completion left a waiter",
        ));
    }
    COMP_TIMEOUT_RESULT.store(0, Ordering::Relaxed);
    COMP_TIMEOUT_TICKS.store(0, Ordering::Relaxed);
    let t = thread::spawn(comp_timeout_worker)
        .map_err(|_| Error::timeout("sync selftest: spawn timeout waiter failed"))?;
    thread::join(t).map_err(|_| Error::timeout("sync selftest: join timeout waiter failed"))?;
    let timed_out = COMP_TIMEOUT_RESULT.load(Ordering::Relaxed) == 0;
    let waited = COMP_TIMEOUT_TICKS.load(Ordering::Relaxed);
    if !timed_out || !(30..=80).contains(&waited) {
        return Err(Error::timeout(
            "sync selftest: completion timeout result/timing wrong",
        ));
    }
    if COMP_TIMEOUT.waiter_count() != 0 || COMP_TIMEOUT.is_completed() {
        return Err(Error::timeout(
            "sync selftest: completion timeout state wrong",
        ));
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
            return Err(Error::corrupt(
                "sync selftest: completion waiters did not block",
            ));
        }
        thread::yield_now();
    }
    if COMP_SIGNAL.is_completed() {
        return Err(Error::corrupt(
            "sync selftest: completion completed too early",
        ));
    }
    COMP_SIGNAL.complete();
    for tid in [w0, w1] {
        thread::join(tid)
            .map_err(|_| Error::exhausted("sync selftest: join completion waiter failed"))?;
    }
    if COMP_WAITER_DONE[0].load(Ordering::Relaxed) != 1
        || COMP_WAITER_DONE[1].load(Ordering::Relaxed) != 1
    {
        return Err(Error::corrupt(
            "sync selftest: completion waiters did not observe completion",
        ));
    }
    if !COMP_SIGNAL.is_completed()
        || COMP_SIGNAL.waiter_count() != 0
        || !COMP_SIGNAL.wait_timeout(0)
    {
        return Err(Error::corrupt(
            "sync selftest: completion final state wrong",
        ));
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
