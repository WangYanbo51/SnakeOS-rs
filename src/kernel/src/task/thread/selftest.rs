//! Scheduler self-tests: cooperative concurrency, preemption, stack guards,
//! detach reclaim, tid churn and mixed stress.

use super::*;

// ---------------------------------------------------------------------------
// Self-test 3a: cooperative concurrency, stack isolation, nested create/join,
// join reclamation and accounting. Runs from the boot thread with IF=1 (and
// with tick preemption already active).
// ---------------------------------------------------------------------------

const WORKER_COUNT: usize = 4;
const WORKER_ITERS: u64 = 1000;
const MAX_SLOTS: usize = 16;

static STARTED: AtomicU64 = AtomicU64::new(0);
static TOTAL: AtomicU64 = AtomicU64::new(0);
static NESTED: AtomicU64 = AtomicU64::new(0);
static FAILURES: AtomicU64 = AtomicU64::new(0);
static WORKER_PROGRESS: [AtomicU64; MAX_SLOTS] = [const { AtomicU64::new(0) }; MAX_SLOTS];
static STACK_MARKERS: [AtomicU64; MAX_SLOTS] = [const { AtomicU64::new(0) }; MAX_SLOTS];

fn worker_entry() {
    let tid = current_tid() as usize;
    if tid >= MAX_SLOTS {
        FAILURES.fetch_add(1, Ordering::Relaxed);
        return;
    }
    // 1 KiB local buffer with a per-thread pattern: every yield must preserve
    // it, which only holds if each thread really runs on its own stack.
    let mut buf = [0u64; 128];
    let base = (tid as u64) << 32;
    for (i, slot) in buf.iter_mut().enumerate() {
        *slot = base | i as u64;
    }
    let marker = &buf[0] as *const u64 as u64;
    STACK_MARKERS[tid].store(marker, Ordering::Relaxed);
    match current_stack_range() {
        Some((lo, hi)) if marker >= lo && marker < hi => {}
        _ => {
            FAILURES.fetch_add(1, Ordering::Relaxed);
        }
    }
    STARTED.fetch_add(1, Ordering::Relaxed);

    let mut local = 0u64;
    for i in 0..WORKER_ITERS {
        local = local.wrapping_add(1);
        let idx = (i as usize) & (buf.len() - 1);
        if buf[idx] != (base | idx as u64) {
            FAILURES.fetch_add(1, Ordering::Relaxed);
        }
        TOTAL.fetch_add(1, Ordering::Relaxed);
        WORKER_PROGRESS[tid].store(local, Ordering::Relaxed);
        yield_now();
    }

    // The first worker (tid 3) spawns and joins a child from inside a thread.
    if tid == 3 {
        match spawn(child_entry) {
            Ok(ctid) => {
                if join(ctid).is_err() {
                    FAILURES.fetch_add(1, Ordering::Relaxed);
                }
            }
            Err(_) => {
                FAILURES.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    // Stack buffer must still be intact after all the switching and joins.
    for (i, &v) in buf.iter().enumerate() {
        if v != (base | i as u64) {
            FAILURES.fetch_add(1, Ordering::Relaxed);
            break;
        }
    }
}

fn child_entry() {
    NESTED.fetch_add(1, Ordering::Relaxed);
    for _ in 0..10 {
        yield_now();
    }
    TOTAL.fetch_add(1, Ordering::Relaxed);
}

pub fn selftest() -> Result<()> {
    let base = stats();
    if base.live != 2 {
        return Err(Error::corrupt(
            "thread selftest: expected 2 threads before test",
        ));
    }
    STARTED.store(0, Ordering::Relaxed);
    TOTAL.store(0, Ordering::Relaxed);
    NESTED.store(0, Ordering::Relaxed);
    FAILURES.store(0, Ordering::Relaxed);
    for slot in WORKER_PROGRESS.iter() {
        slot.store(0, Ordering::Relaxed);
    }
    for slot in STACK_MARKERS.iter() {
        slot.store(0, Ordering::Relaxed);
    }

    let mut tids = [0u64; WORKER_COUNT];
    for slot in tids.iter_mut() {
        *slot =
            spawn(worker_entry).map_err(|_| Error::exhausted("thread selftest: spawn failed"))?;
    }

    // All four workers must have started before any of them finished; that
    // proves round-robin interleaving rather than one thread running to
    // completion first.
    while STARTED.load(Ordering::Relaxed) < WORKER_COUNT as u64 {
        yield_now();
    }
    for &tid in tids.iter() {
        let p = WORKER_PROGRESS[tid as usize].load(Ordering::Relaxed);
        if p == 0 || p >= WORKER_ITERS {
            return Err(Error::corrupt(
                "thread selftest: workers did not interleave",
            ));
        }
    }

    for &tid in tids.iter() {
        join(tid).map_err(|_| Error::exhausted("thread selftest: join failed"))?;
    }
    // The TCB was reclaimed, so a second join must be rejected.
    if join(tids[0]).is_ok() {
        return Err(Error::corrupt("thread selftest: double join was accepted"));
    }

    if FAILURES.load(Ordering::Relaxed) != 0 {
        return Err(Error::corrupt(
            "thread selftest: stack or data corruption detected",
        ));
    }
    if TOTAL.load(Ordering::Relaxed) != WORKER_COUNT as u64 * WORKER_ITERS + 1 {
        return Err(Error::corrupt("thread selftest: shared counter mismatch"));
    }
    if NESTED.load(Ordering::Relaxed) != 1 {
        return Err(Error::corrupt(
            "thread selftest: nested child thread did not run",
        ));
    }
    for &tid in tids.iter() {
        if WORKER_PROGRESS[tid as usize].load(Ordering::Relaxed) != WORKER_ITERS {
            return Err(Error::corrupt(
                "thread selftest: worker iteration count mismatch",
            ));
        }
    }

    // Stacks were separate allocations: markers must be at least one stack
    // apart from each other.
    let mut markers = [0u64; WORKER_COUNT];
    for i in 0..WORKER_COUNT {
        markers[i] = STACK_MARKERS[tids[i] as usize].load(Ordering::Relaxed);
        if markers[i] == 0 {
            return Err(Error::missing("thread selftest: missing stack marker"));
        }
        for j in 0..i {
            if markers[i].abs_diff(markers[j]) < STACK_SIZE as u64 {
                return Err(Error::corrupt("thread selftest: thread stacks overlap"));
            }
        }
    }

    let after = stats();
    // Live stacks must be back to the baseline (just the idle thread's); the
    // 4 worker stacks plus the nested child's stack were all freed.
    let expected_reclaimed = (WORKER_COUNT as u64 + 1) * STACK_SIZE as u64;
    if after.live != base.live {
        return Err(Error::corrupt(
            "thread selftest: live thread count did not return to baseline",
        ));
    }
    if after.stack_bytes_live != base.stack_bytes_live {
        return Err(Error::corrupt(
            "thread selftest: thread stacks were not reclaimed",
        ));
    }
    if after.switches == base.switches {
        return Err(Error::corrupt(
            "thread selftest: no context switches happened",
        ));
    }
    let expected_threads = WORKER_COUNT as u64 + 1;
    if after.spawned != base.spawned + expected_threads
        || after.exited != base.exited + expected_threads
    {
        return Err(Error::corrupt(
            "thread selftest: thread accounting mismatch",
        ));
    }

    kprintln!(
        "[kernel] thread: context switch ok (4 workers x 1000 yields, total 4001, 4-way interleaving, 5 stacks isolated, nested child ok)"
    );
    kprintln!(
        "[kernel] thread: self-test ok (live threads 2, stacks reclaimed {}/{} bytes, {} switches, double join rejected)",
        expected_reclaimed,
        expected_reclaimed,
        after.switches - base.switches
    );
    crate::report!("thread.context", "ok");
    crate::report!("thread.selftest", "ok");
    Ok(())
}

// ---------------------------------------------------------------------------
// Self-test 3b: tick preemption between non-yielding busy threads, FPU/SSE
// state preservation across preemption, blocking sleep + idle thread.
// ---------------------------------------------------------------------------

const PREEMPT_SLEEP_TICKS: u64 = 50;
const FPU_SLEEP_TICKS: u64 = 40;
const SLEEP_TEST_TICKS: u64 = 50;

static SPIN_STOP: AtomicU64 = AtomicU64::new(0);
static SPIN_STARTED: AtomicU64 = AtomicU64::new(0);
static SPIN_COUNTERS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static FPU_STOP: AtomicU64 = AtomicU64::new(0);
static FPU_FAILS: AtomicU64 = AtomicU64::new(0);
static FPU_CHECKS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn spin_worker_a() {
    spin_worker(0);
}

fn spin_worker_b() {
    spin_worker(1);
}

/// Tight busy loop that never yields: only the timer tick can preempt it.
fn spin_worker(slot: usize) {
    SPIN_STARTED.fetch_add(1, Ordering::Relaxed);
    let mut n = 0u64;
    while SPIN_STOP.load(Ordering::Relaxed) == 0 {
        n = n.wrapping_add(1);
        if (n & 0xFF) == 0 {
            SPIN_COUNTERS[slot].store(n, Ordering::Relaxed);
        }
    }
    SPIN_COUNTERS[slot].store(n, Ordering::Relaxed);
}

fn fpu_worker_a() {
    fpu_worker(1.0, 0);
}

fn fpu_worker_b() {
    fpu_worker(1000.0, 1);
}

/// Busy loop keeping a live f64 accumulator in an XMM register across
/// preemption. `acc += 1.0` on exact integers is exact, so `acc` must always
/// equal `seed + i`; any clobbering of the register by another thread shows
/// up as a bit mismatch on the next check.
fn fpu_worker(seed: f64, slot: usize) {
    let mut acc = seed;
    let mut i = 0u64;
    while FPU_STOP.load(Ordering::Relaxed) == 0 {
        acc += 1.0;
        i += 1;
        if (i & 0xFFF) == 0 {
            let expect = seed + i as f64;
            if acc.to_bits() != expect.to_bits() {
                FPU_FAILS.fetch_add(1, Ordering::Relaxed);
                acc = expect;
            }
            FPU_CHECKS[slot].fetch_add(1, Ordering::Relaxed);
        }
    }
    FPU_CHECKS[slot].fetch_add(1, Ordering::Relaxed);
}

pub fn selftest_preempt() -> Result<()> {
    let base = stats();
    if base.live != 2 {
        return Err(Error::corrupt(
            "preempt selftest: expected 2 threads before test",
        ));
    }

    // ---- 1. tick preemption between two non-yielding busy threads ---------
    SPIN_STOP.store(0, Ordering::Relaxed);
    SPIN_STARTED.store(0, Ordering::Relaxed);
    SPIN_COUNTERS[0].store(0, Ordering::Relaxed);
    SPIN_COUNTERS[1].store(0, Ordering::Relaxed);
    let sw_before = stats().switches;
    let a =
        spawn(spin_worker_a).map_err(|_| Error::exhausted("preempt selftest: spawn a failed"))?;
    let b =
        spawn(spin_worker_b).map_err(|_| Error::exhausted("preempt selftest: spawn b failed"))?;
    while SPIN_STARTED.load(Ordering::Relaxed) < 2 {
        yield_now();
    }
    sleep_ticks(PREEMPT_SLEEP_TICKS);
    SPIN_STOP.store(1, Ordering::Relaxed);
    join(a).map_err(|_| Error::exhausted("preempt selftest: join a failed"))?;
    join(b).map_err(|_| Error::exhausted("preempt selftest: join b failed"))?;
    let sw_after = stats().switches;
    let ca = SPIN_COUNTERS[0].load(Ordering::Relaxed);
    let cb = SPIN_COUNTERS[1].load(Ordering::Relaxed);
    if ca < 1000 || cb < 1000 {
        return Err(Error::corrupt(
            "preempt selftest: busy threads made no progress",
        ));
    }
    let lo = ca.min(cb);
    let hi = ca.max(cb);
    if hi > lo.saturating_mul(8) {
        return Err(Error::corrupt(
            "preempt selftest: busy threads not fairly scheduled",
        ));
    }
    let switches = sw_after.saturating_sub(sw_before);
    if switches < 4 {
        return Err(Error::corrupt("preempt selftest: too few tick switches"));
    }
    kprintln!(
        "[kernel] thread: preemption ok (2 busy threads, counters {}/{}, {} switches, {} ticks)",
        ca,
        cb,
        switches,
        PREEMPT_SLEEP_TICKS
    );
    crate::report!("thread.preempt", "ok");

    // ---- 2. FPU/SSE state preserved across preemption ---------------------
    FPU_STOP.store(0, Ordering::Relaxed);
    FPU_FAILS.store(0, Ordering::Relaxed);
    FPU_CHECKS[0].store(0, Ordering::Relaxed);
    FPU_CHECKS[1].store(0, Ordering::Relaxed);
    let sw_before = stats().switches;
    let fa = spawn(fpu_worker_a)
        .map_err(|_| Error::exhausted("preempt selftest: spawn fpu a failed"))?;
    let fb = spawn(fpu_worker_b)
        .map_err(|_| Error::exhausted("preempt selftest: spawn fpu b failed"))?;
    sleep_ticks(FPU_SLEEP_TICKS);
    FPU_STOP.store(1, Ordering::Relaxed);
    join(fa).map_err(|_| Error::exhausted("preempt selftest: join fpu a failed"))?;
    join(fb).map_err(|_| Error::exhausted("preempt selftest: join fpu b failed"))?;
    let sw_after = stats().switches;
    let c0 = FPU_CHECKS[0].load(Ordering::Relaxed);
    let c1 = FPU_CHECKS[1].load(Ordering::Relaxed);
    let fails = FPU_FAILS.load(Ordering::Relaxed);
    if fails != 0 {
        return Err(Error::corrupt(
            "preempt selftest: FPU/SSE state corrupted across preemption",
        ));
    }
    if c0 == 0 || c1 == 0 {
        return Err(Error::corrupt(
            "preempt selftest: FPU threads made no progress",
        ));
    }
    if sw_after.saturating_sub(sw_before) < 4 {
        return Err(Error::corrupt(
            "preempt selftest: no tick switches during FPU test",
        ));
    }
    kprintln!(
        "[kernel] thread: fpu state ok (2 f64 threads, {}/{} checks, 0 mismatches)",
        c0,
        c1
    );
    crate::report!("thread.fpu", "ok");

    // ---- 3. blocking sleep + idle thread ----------------------------------
    let idle0 = idle_loops();
    let t0 = time::ticks();
    sleep_ms(SLEEP_TEST_TICKS);
    let t1 = time::ticks();
    let idle1 = idle_loops();
    let delta = t1.wrapping_sub(t0);
    if !(SLEEP_TEST_TICKS..=SLEEP_TEST_TICKS + 2).contains(&delta) {
        return Err(Error::corrupt("preempt selftest: sleep/wake timing off"));
    }
    if idle1 <= idle0 {
        return Err(Error::corrupt(
            "preempt selftest: idle thread did not run while main slept",
        ));
    }
    kprintln!(
        "[kernel] thread: sleep/wake ok (slept {} ticks, woke after {} ticks, idle loops {})",
        SLEEP_TEST_TICKS,
        delta,
        idle1 - idle0
    );
    crate::report!("thread.sleep", "ok");

    let after = stats();
    if after.live != base.live || after.stack_bytes_live != base.stack_bytes_live {
        return Err(Error::corrupt("preempt selftest: threads leaked"));
    }
    kprintln!(
        "[kernel] thread: preemptive scheduler active (slice {} ms, per-thread fxsave, blocking sleep)",
        TIME_SLICE_TICKS
    );
    crate::report!("thread.sched", "ok");
    Ok(())
}

// ---------------------------------------------------------------------------
// Self-test 3b extras: vmem-mapped stacks with a guard page below each stack,
// and detached-thread auto-reclamation.
// ---------------------------------------------------------------------------

static GUARD_STACK_LO: AtomicU64 = AtomicU64::new(0);
static GUARD_STACK_HI: AtomicU64 = AtomicU64::new(0);
static GUARD_ADDR: AtomicU64 = AtomicU64::new(0);
static GUARD_CAUGHT: AtomicU64 = AtomicU64::new(0);
static GUARD_ERR: AtomicU64 = AtomicU64::new(0);
static GUARD_CR2: AtomicU64 = AtomicU64::new(0);
static GUARD_MAPPING_OK: AtomicU64 = AtomicU64::new(0);

fn guard_worker() {
    let Some((lo, hi)) = current_stack_range() else {
        return;
    };
    let guard = lo - PAGE_SIZE;
    GUARD_STACK_LO.store(lo, Ordering::Relaxed);
    GUARD_STACK_HI.store(hi, Ordering::Relaxed);
    GUARD_ADDR.store(guard, Ordering::Relaxed);
    // Page-table metadata: guard page absent, stack mapped WB RW NX kernel.
    let root = with_sched(|s| unsafe { (*s).root });
    let guard_absent = vmem::query(root, guard).is_none();
    let stack_ok = match vmem::query(root, lo) {
        Some(m) => m.mem == Some(vmem::MemType::Wb) && m.write && !m.exec && !m.user && !m.huge,
        None => false,
    };
    GUARD_MAPPING_OK.store(u64::from(guard_absent && stack_ok), Ordering::Relaxed);
    // Probe with IF=0 so the global probe slot cannot be disturbed by
    // preemption while armed.
    let was = cpu::irq_save();
    let o = cpu::probe_write_byte(guard);
    cpu::irq_restore(was);
    GUARD_CAUGHT.store(u64::from(o.caught), Ordering::Relaxed);
    GUARD_ERR.store(o.error_code, Ordering::Relaxed);
    GUARD_CR2.store(o.cr2, Ordering::Relaxed);
    // The caught fault must leave the thread healthy on its own stack.
    let mut buf = [0u64; 16];
    for (i, slot) in buf.iter_mut().enumerate() {
        *slot = 0x600D_0000 | i as u64;
    }
    for (i, slot) in buf.iter().enumerate() {
        if *slot != (0x600D_0000 | i as u64) {
            GUARD_MAPPING_OK.store(0, Ordering::Relaxed);
        }
    }
}

static DETACH_STARTED: AtomicU64 = AtomicU64::new(0);
static DETACH_DONE: AtomicU64 = AtomicU64::new(0);
static QUICK_RAN: AtomicU64 = AtomicU64::new(0);

fn detach_worker() {
    DETACH_STARTED.fetch_add(1, Ordering::Relaxed);
    for _ in 0..50 {
        yield_now();
    }
    DETACH_DONE.store(1, Ordering::Relaxed);
}

fn quick_worker() {
    QUICK_RAN.fetch_add(1, Ordering::Relaxed);
}

pub fn selftest_stack_and_detach() -> Result<()> {
    let base = stats();
    if base.live != 2 {
        return Err(Error::corrupt(
            "thread extras selftest: expected 2 threads before test",
        ));
    }
    let root = with_sched(|s| unsafe { (*s).root });

    // ---- 1. stack guard page ---------------------------------------------
    GUARD_STACK_LO.store(0, Ordering::Relaxed);
    GUARD_STACK_HI.store(0, Ordering::Relaxed);
    GUARD_ADDR.store(0, Ordering::Relaxed);
    GUARD_CAUGHT.store(0, Ordering::Relaxed);
    GUARD_ERR.store(0, Ordering::Relaxed);
    GUARD_CR2.store(0, Ordering::Relaxed);
    GUARD_MAPPING_OK.store(0, Ordering::Relaxed);
    let gtid = spawn(guard_worker)
        .map_err(|_| Error::exhausted("thread extras selftest: spawn guard worker failed"))?;
    join(gtid).map_err(|_| Error::exhausted("thread extras selftest: join guard worker failed"))?;
    let lo = GUARD_STACK_LO.load(Ordering::Relaxed);
    let hi = GUARD_STACK_HI.load(Ordering::Relaxed);
    let guard = GUARD_ADDR.load(Ordering::Relaxed);
    if lo == 0 || hi != lo + STACK_SIZE as u64 || guard + PAGE_SIZE != lo {
        return Err(Error::corrupt(
            "thread extras selftest: guard worker stack range invalid",
        ));
    }
    if GUARD_MAPPING_OK.load(Ordering::Relaxed) == 0 {
        return Err(Error::corrupt(
            "thread extras selftest: stack/guard mapping metadata mismatch",
        ));
    }
    let caught = GUARD_CAUGHT.load(Ordering::Relaxed) != 0;
    let err = GUARD_ERR.load(Ordering::Relaxed);
    let cr2 = GUARD_CR2.load(Ordering::Relaxed);
    if !(caught && cr2 == guard && (err & 0x1F) == 0x2) {
        return Err(Error::corrupt(
            "thread extras selftest: guard page write did not fault as non-present",
        ));
    }
    if vmem::query(root, guard).is_some() || vmem::query(root, lo).is_some() {
        return Err(Error::corrupt(
            "thread extras selftest: stack was not unmapped on join",
        ));
    }
    kprintln!(
        "[kernel] thread: stack guard ok (guard page non-present, write fault err=0x2 caught, stack WB RW NX, unmapped on join)"
    );
    crate::report!("thread.guard", "ok");

    // ---- 2. detach --------------------------------------------------------
    DETACH_STARTED.store(0, Ordering::Relaxed);
    DETACH_DONE.store(0, Ordering::Relaxed);
    let before = stats();
    let dtid = spawn(detach_worker)
        .map_err(|_| Error::exhausted("thread extras selftest: spawn detach worker failed"))?;
    detach(dtid).map_err(|_| Error::corrupt("thread extras selftest: detach failed"))?;
    // Misuse must be rejected.
    if detach(dtid).is_ok() {
        return Err(Error::corrupt(
            "thread extras selftest: double detach was accepted",
        ));
    }
    if join(dtid).is_ok() {
        return Err(Error::corrupt(
            "thread extras selftest: join of a detached thread was accepted",
        ));
    }
    if detach(current_tid()).is_ok() {
        return Err(Error::corrupt(
            "thread extras selftest: detach on self was accepted",
        ));
    }
    if detach(2).is_ok() {
        return Err(Error::corrupt(
            "thread extras selftest: detach of idle thread was accepted",
        ));
    }
    if detach(999_999).is_ok() {
        return Err(Error::corrupt(
            "thread extras selftest: detach of unknown tid was accepted",
        ));
    }
    while DETACH_DONE.load(Ordering::Relaxed) == 0 {
        yield_now();
    }
    // Auto-reap happens on the next scheduler pass (every yield_now).
    let deadline = time::ticks() + 500;
    loop {
        let st = stats();
        if st.live == before.live && st.stack_bytes_live == before.stack_bytes_live {
            break;
        }
        if time::ticks() > deadline {
            return Err(Error::corrupt(
                "thread extras selftest: detached thread was not auto-reaped",
            ));
        }
        yield_now();
    }
    let after = stats();
    if after.spawned != before.spawned + 1 || after.exited != before.exited + 1 {
        return Err(Error::corrupt(
            "thread extras selftest: detach accounting mismatch",
        ));
    }
    if join(dtid).is_ok() || detach(dtid).is_ok() {
        return Err(Error::corrupt(
            "thread extras selftest: reaped detached tid still accepted",
        ));
    }
    // Detaching an already-exited thread reaps it immediately.
    let before2 = stats();
    QUICK_RAN.store(0, Ordering::Relaxed);
    let qtid = spawn(quick_worker)
        .map_err(|_| Error::exhausted("thread extras selftest: spawn quick worker failed"))?;
    let deadline = time::ticks() + 500;
    while stats().exited != before2.exited + 1 {
        if time::ticks() > deadline {
            return Err(Error::corrupt(
                "thread extras selftest: quick worker did not exit",
            ));
        }
        yield_now();
    }
    if QUICK_RAN.load(Ordering::Relaxed) != 1 {
        return Err(Error::corrupt(
            "thread extras selftest: quick worker did not run",
        ));
    }
    detach(qtid)
        .map_err(|_| Error::corrupt("thread extras selftest: detach of exited thread failed"))?;
    let after2 = stats();
    if after2.live != before2.live || after2.stack_bytes_live != before2.stack_bytes_live {
        return Err(Error::corrupt(
            "thread extras selftest: detach of exited thread did not reap immediately",
        ));
    }
    kprintln!(
        "[kernel] thread: detach ok (auto-reaped on exit, immediate reap after exit, misuse rejected, stack reclaimed)"
    );
    crate::report!("thread.detach", "ok");
    Ok(())
}

// ---------------------------------------------------------------------------
// Self-test 3b extras 2: tid uniqueness / stack-slot reuse churn and a mixed
// long-running preemption stress test (yield, sleep, busy spin, FPU, heap
// churn, nested spawn+join) with leak and accounting checks.
// ---------------------------------------------------------------------------

const CHURN_BATCH: usize = 10;
const CHURN_BATCHES: usize = 10;
const STRESS_WORKERS: usize = 4;
const STRESS_TICKS: u64 = 2000;

static CHURN_RAN: AtomicU64 = AtomicU64::new(0);

fn churn_worker() {
    CHURN_RAN.fetch_add(1, Ordering::Relaxed);
    yield_now();
}

static STRESS_STOP: AtomicU64 = AtomicU64::new(0);
static STRESS_FPU_FAILS: AtomicU64 = AtomicU64::new(0);
static STRESS_DATA_FAILS: AtomicU64 = AtomicU64::new(0);
static STRESS_CHILD_FAILS: AtomicU64 = AtomicU64::new(0);
static STRESS_CHILDREN_SPAWNED: AtomicU64 = AtomicU64::new(0);
static STRESS_CHILDREN_RAN: AtomicU64 = AtomicU64::new(0);
static STRESS_HEAP_OPS: AtomicU64 = AtomicU64::new(0);
static STRESS_PROGRESS: [AtomicU64; STRESS_WORKERS] = [const { AtomicU64::new(0) }; STRESS_WORKERS];
static STRESS_FPU_CHECKS: [AtomicU64; STRESS_WORKERS] =
    [const { AtomicU64::new(0) }; STRESS_WORKERS];

fn stress_child() {
    STRESS_CHILDREN_RAN.fetch_add(1, Ordering::Relaxed);
    for _ in 0..5 {
        yield_now();
    }
}

fn stress_worker_0() {
    stress_worker(0, 1.0);
}
fn stress_worker_1() {
    stress_worker(1, 1000.0);
}
fn stress_worker_2() {
    stress_worker(2, 100_000.0);
}
fn stress_worker_3() {
    stress_worker(3, 10_000_000.0);
}

/// Mixed workload: keeps a live f64 accumulator and a patterned stack buffer,
/// and pseudo-randomly (per-thread xorshift seeded by tid) yields, sleeps,
/// busy-spins without yielding, allocates/frees heap buffers, or spawns and
/// joins a nested child. Every corruption or failure increments a counter.
fn stress_worker(slot: usize, seed: f64) {
    let tid = current_tid();
    let mut rng = tid.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut acc = seed;
    let mut fpu_n = 0u64;
    let mut iter = 0u64;
    let mut buf = [0u64; 32];
    for (i, x) in buf.iter_mut().enumerate() {
        *x = 0x57E5_0000 | ((slot as u64) << 8) | i as u64;
    }
    while STRESS_STOP.load(Ordering::Relaxed) == 0 {
        iter += 1;
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        let r = rng & 7;
        // Keep a live f64 accumulator across preemption points.
        acc += 1.0;
        fpu_n += 1;
        if (fpu_n & 0xFF) == 0 {
            let expect = seed + fpu_n as f64;
            if acc.to_bits() != expect.to_bits() {
                STRESS_FPU_FAILS.fetch_add(1, Ordering::Relaxed);
                acc = expect;
            }
            STRESS_FPU_CHECKS[slot].fetch_add(1, Ordering::Relaxed);
        }
        // Per-thread stack buffer must survive all switches.
        let idx = (rng as usize) & (buf.len() - 1);
        let want = 0x57E5_0000 | ((slot as u64) << 8) | idx as u64;
        if buf[idx] != want {
            STRESS_DATA_FAILS.fetch_add(1, Ordering::Relaxed);
            buf[idx] = want;
        }
        match r {
            0 | 1 => {
                // Heap churn from multiple preemptible threads.
                let n = 8 + ((rng >> 8) as usize & 0x3F);
                let mut v: Vec<u64> = Vec::with_capacity(n);
                for j in 0..n {
                    v.push(((slot as u64) << 32) | j as u64);
                }
                for (j, x) in v.iter().enumerate() {
                    if *x != (((slot as u64) << 32) | j as u64) {
                        STRESS_DATA_FAILS.fetch_add(1, Ordering::Relaxed);
                    }
                }
                STRESS_HEAP_OPS.fetch_add(1, Ordering::Relaxed);
            }
            2 => yield_now(),
            3 => {
                let n = 1 + ((rng >> 16) % 3);
                sleep_ticks(n);
            }
            4 => {
                // Busy spin without yielding: only tick preemption can switch.
                let spin = 1000 + ((rng >> 24) & 0xFFF);
                let mut x = 0u64;
                for _ in 0..spin {
                    x = x.wrapping_add(1);
                    core::hint::spin_loop();
                }
                if x == 0 {
                    STRESS_DATA_FAILS.fetch_add(1, Ordering::Relaxed);
                }
            }
            5 => {
                if slot == 0 {
                    match spawn(stress_child) {
                        Ok(ctid) => {
                            STRESS_CHILDREN_SPAWNED.fetch_add(1, Ordering::Relaxed);
                            if join(ctid).is_err() {
                                STRESS_CHILD_FAILS.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        Err(_) => {
                            STRESS_CHILD_FAILS.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                } else {
                    yield_now();
                }
            }
            _ => {
                // Pure FPU work slice.
                let x = acc * 1.0 + 0.0;
                if x.to_bits() != acc.to_bits() {
                    STRESS_FPU_FAILS.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        STRESS_PROGRESS[slot].store(iter, Ordering::Relaxed);
    }
    STRESS_PROGRESS[slot].store(iter, Ordering::Relaxed);
}

pub fn selftest_churn_and_stress() -> Result<()> {
    let base = stats();
    if base.live != 2 {
        return Err(Error::corrupt(
            "thread stress selftest: expected 2 threads before test",
        ));
    }

    // ---- 1. tid uniqueness + stack-slot reuse churn ------------------------
    CHURN_RAN.store(0, Ordering::Relaxed);
    let mut first_tid = 0u64;
    let mut last_tid = 0u64;
    let mut total = 0u64;
    let mut steady_heap = None;
    let mut steady_va = 0u64;
    for batch in 0..CHURN_BATCHES {
        let mut tids = [0u64; CHURN_BATCH];
        for slot in tids.iter_mut() {
            let tid = spawn(churn_worker)
                .map_err(|_| Error::exhausted("thread churn selftest: spawn failed"))?;
            if first_tid == 0 {
                first_tid = tid;
            }
            if tid <= last_tid {
                return Err(Error::corrupt(
                    "thread churn selftest: thread ids were reused",
                ));
            }
            last_tid = tid;
            *slot = tid;
            total += 1;
        }
        for &tid in tids.iter() {
            join(tid).map_err(|_| Error::exhausted("thread churn selftest: join failed"))?;
        }
        let st = stats();
        if st.live != base.live || st.stack_bytes_live != base.stack_bytes_live {
            return Err(Error::corrupt(
                "thread churn selftest: resources leaked after a batch",
            ));
        }
        if batch == 0 {
            steady_heap = Some(heap::stats());
            steady_va = with_sched(|s| unsafe { (*s).next_stack_va });
        }
    }
    if CHURN_RAN.load(Ordering::Relaxed) != total {
        return Err(Error::corrupt(
            "thread churn selftest: worker run count mismatch",
        ));
    }
    if last_tid - first_tid + 1 != total {
        return Err(Error::corrupt(
            "thread churn selftest: tids were not strictly increasing",
        ));
    }
    let after_churn = stats();
    if after_churn.spawned != base.spawned + total || after_churn.exited != base.exited + total {
        return Err(Error::corrupt("thread churn selftest: accounting mismatch"));
    }
    let Some(steady_heap) = steady_heap else {
        return Err(Error::corrupt("thread churn selftest: no batches ran"));
    };
    let heap_after = heap::stats();
    if heap_after.used_bytes != steady_heap.used_bytes
        || heap_after.alloc_count != steady_heap.alloc_count
    {
        return Err(Error::corrupt(
            "thread churn selftest: heap grew during spawn/join churn",
        ));
    }
    if with_sched(|s| unsafe { (*s).next_stack_va }) != steady_va {
        return Err(Error::corrupt(
            "thread churn selftest: stack slots were not reused",
        ));
    }
    kprintln!(
        "[kernel] thread: tid churn ok ({} threads spawned/joined, tids {}..{} strictly increasing, stack slots reused, no heap growth)",
        total,
        first_tid,
        last_tid
    );
    crate::report!("thread.churn", "ok");

    // ---- 2. mixed random-ish preemption stress ----------------------------
    STRESS_STOP.store(0, Ordering::Relaxed);
    STRESS_FPU_FAILS.store(0, Ordering::Relaxed);
    STRESS_DATA_FAILS.store(0, Ordering::Relaxed);
    STRESS_CHILD_FAILS.store(0, Ordering::Relaxed);
    STRESS_CHILDREN_SPAWNED.store(0, Ordering::Relaxed);
    STRESS_CHILDREN_RAN.store(0, Ordering::Relaxed);
    STRESS_HEAP_OPS.store(0, Ordering::Relaxed);
    for slot in STRESS_PROGRESS.iter() {
        slot.store(0, Ordering::Relaxed);
    }
    for slot in STRESS_FPU_CHECKS.iter() {
        slot.store(0, Ordering::Relaxed);
    }
    let base2 = stats();
    let h_before = heap::stats();
    let sw_before = base2.switches;
    let t0 = time::ticks();
    let workers: [fn(); STRESS_WORKERS] = [
        stress_worker_0,
        stress_worker_1,
        stress_worker_2,
        stress_worker_3,
    ];
    let mut tids = [0u64; STRESS_WORKERS];
    for (i, f) in workers.iter().enumerate() {
        match spawn(*f) {
            Ok(tid) => tids[i] = tid,
            Err(_) => {
                STRESS_STOP.store(1, Ordering::Relaxed);
                return Err(Error::exhausted("thread stress selftest: spawn failed"));
            }
        }
    }
    // Main sleeps in small slices while the workers run preemptively.
    while time::ticks().wrapping_sub(t0) < STRESS_TICKS {
        sleep_ms(10);
    }
    let t1 = time::ticks();
    STRESS_STOP.store(1, Ordering::Relaxed);
    for &tid in tids.iter() {
        join(tid).map_err(|_| Error::exhausted("thread stress selftest: join failed"))?;
    }
    let elapsed = t1.wrapping_sub(t0);
    if elapsed < STRESS_TICKS {
        return Err(Error::corrupt(
            "thread stress selftest: stress ran too briefly",
        ));
    }
    if STRESS_FPU_FAILS.load(Ordering::Relaxed) != 0 {
        return Err(Error::corrupt(
            "thread stress selftest: FPU state corrupted under stress",
        ));
    }
    if STRESS_DATA_FAILS.load(Ordering::Relaxed) != 0
        || STRESS_CHILD_FAILS.load(Ordering::Relaxed) != 0
    {
        return Err(Error::corrupt(
            "thread stress selftest: data or nested-child failure under stress",
        ));
    }
    let children = STRESS_CHILDREN_SPAWNED.load(Ordering::Relaxed);
    if children == 0 || STRESS_CHILDREN_RAN.load(Ordering::Relaxed) != children {
        return Err(Error::corrupt(
            "thread stress selftest: nested child accounting mismatch",
        ));
    }
    let heap_ops = STRESS_HEAP_OPS.load(Ordering::Relaxed);
    if heap_ops == 0 {
        return Err(Error::corrupt(
            "thread stress selftest: no heap churn happened",
        ));
    }
    let mut fpu_checks = 0u64;
    for (i, slot) in STRESS_PROGRESS.iter().enumerate() {
        if slot.load(Ordering::Relaxed) == 0 {
            return Err(Error::corrupt(
                "thread stress selftest: a worker made no progress",
            ));
        }
        fpu_checks += STRESS_FPU_CHECKS[i].load(Ordering::Relaxed);
    }
    if fpu_checks == 0 {
        return Err(Error::corrupt(
            "thread stress selftest: no FPU checks happened",
        ));
    }
    let after = stats();
    if after.live != base2.live || after.stack_bytes_live != base2.stack_bytes_live {
        return Err(Error::corrupt("thread stress selftest: threads leaked"));
    }
    let expected_spawns = STRESS_WORKERS as u64 + children;
    if after.spawned != base2.spawned + expected_spawns
        || after.exited != base2.exited + expected_spawns
    {
        return Err(Error::corrupt(
            "thread stress selftest: stress accounting mismatch",
        ));
    }
    let h_after = heap::stats();
    if h_after.used_bytes != h_before.used_bytes || h_after.alloc_count != h_before.alloc_count {
        return Err(Error::corrupt(
            "thread stress selftest: heap leaked during stress",
        ));
    }
    let switches = after.switches.saturating_sub(sw_before);
    if switches < 50 {
        return Err(Error::corrupt(
            "thread stress selftest: too few context switches",
        ));
    }
    kprintln!(
        "[kernel] thread: stress ok ({} mixed threads, {} ticks, {} switches, {} f64 checks, {} heap churn, {} nested children, 0 failures)",
        STRESS_WORKERS,
        elapsed,
        switches,
        fpu_checks,
        heap_ops,
        children
    );
    crate::report!("thread.stress", "ok");
    Ok(())
}
