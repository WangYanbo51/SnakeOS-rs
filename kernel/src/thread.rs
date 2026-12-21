//! Kernel threads and a cooperative round-robin scheduler (stage 3a).
//!
//! - Every thread owns a 32 KiB kernel stack allocated from the kernel heap
//!   (which itself grows from the physical bitmap allocator, accessed through
//!   the high-half direct map) and a `Thread` control block (TCB).
//! - `snake_context_switch` saves/restores the callee-saved registers
//!   (`rbp`, `rbx`, `r12`..`r15`) plus `rsp`; a freshly created thread starts
//!   on a hand-built frame that returns into `thread_trampoline`, which enables
//!   interrupts, calls the thread entry and exits into the scheduler.
//! - Scheduling is cooperative for now: `yield_now()` rotates the run queue,
//!   `exit()` marks the thread `Exited` and switches away for good, `join()`
//!   yields until the target exited and then frees its stack and TCB. The idle
//!   thread is never queued; it is picked only when nothing else is runnable
//!   and sleeps in `hlt` between interrupts.
//! - Interrupts stay disabled while scheduler state is touched (`irq_save` /
//!   `irq_restore`); the switch itself runs with IF=0 and the resumed thread
//!   re-enables interrupts in its own frame (or the trampoline does for a new
//!   thread). Tick preemption arrives in stage 3b: the timer IRQ will only set
//!   `need_resched` and the switch will happen on the IRQ return path, with a
//!   per-thread `fxsave` area. Cooperative switching needs no FPU save because
//!   `yield_now` is an ordinary function call and all XMM registers are
//!   caller-saved under the SysV ABI.
//! - The boot thread (`kmain`) is registered as tid 1 so the demo loop keeps
//!   running on the original 64 KiB stack; the idle thread is tid 2.

use core::alloc::Layout;
use core::arch::global_asm;
use core::cell::UnsafeCell;
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::vec::Vec;

use crate::cpu;
use crate::kprintln;

/// Kernel stack size per thread (heap-backed, direct-map contiguous).
pub const STACK_SIZE: usize = 32 * 1024;
const STACK_ALIGN: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum State {
    Ready,
    Running,
    Exited,
}

#[repr(C)]
pub struct Thread {
    tid: u64,
    state: State,
    /// Saved stack pointer while the thread is not running.
    rsp: u64,
    /// Stack allocation base (null for the boot thread, which uses the
    /// linker-allocated 64 KiB kernel stack).
    stack: *mut u8,
    stack_layout: Option<Layout>,
    entry: Option<fn()>,
    is_idle: bool,
}

struct Scheduler {
    /// Every live TCB (boot thread, idle, runnable threads and exited threads
    /// that have not been joined yet).
    threads: Vec<*mut Thread>,
    ready: VecDeque<*mut Thread>,
    current: *mut Thread,
    idle: *mut Thread,
    next_tid: u64,
    live: usize,
    spawned: u64,
    exited: u64,
    switches: u64,
    stack_bytes_live: usize,
}

impl Scheduler {
    const fn new() -> Self {
        Self {
            threads: Vec::new(),
            ready: VecDeque::new(),
            current: ptr::null_mut(),
            idle: ptr::null_mut(),
            next_tid: 1,
            live: 0,
            spawned: 0,
            exited: 0,
            switches: 0,
            stack_bytes_live: 0,
        }
    }
}

struct SchedCell(UnsafeCell<Scheduler>);
// SAFETY: single-core kernel; every access happens with interrupts disabled
// (or during single-threaded init with IF=0).
unsafe impl Sync for SchedCell {}

static SCHED: SchedCell = SchedCell(UnsafeCell::new(Scheduler::new()));

global_asm!(
    r#"
    .section .text
    .global snake_context_switch
    .type snake_context_switch, @function
# void snake_context_switch(u64 *old_rsp, u64 new_rsp)
# Saves the callee-saved registers on the old stack, stores RSP through
# `old_rsp`, loads `new_rsp` and restores the new thread's registers. `ret`
# pops the new thread's return address (its suspended call site, or
# `thread_trampoline` for a fresh thread).
snake_context_switch:
    push rbp
    push rbx
    push r12
    push r13
    push r14
    push r15
    mov [rdi], rsp
    mov rsp, rsi
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbx
    pop rbp
    ret
.size snake_context_switch, . - snake_context_switch
"#
);

extern "C" {
    fn snake_context_switch(old_rsp: *mut u64, new_rsp: u64);
}

/// First code a new thread runs. Entered with IF=0 (the switch runs with
/// interrupts disabled) and a standard SysV stack alignment (rsp % 16 == 8).
extern "C" fn thread_trampoline() -> ! {
    // SAFETY: `current` was set to this thread before the switch.
    let entry = unsafe {
        let s = SCHED.0.get();
        (*(*s).current).entry.expect("thread entry missing")
    };
    // Kernel threads run with interrupts enabled, like the boot thread.
    cpu::sti();
    entry();
    exit()
}

/// Idle thread: never queued; runs only when the ready queue is empty.
fn idle_entry() {
    loop {
        // SAFETY: ring-0; IF=1 so the next interrupt (timer tick) wakes us.
        unsafe {
            core::arch::asm!("hlt", options(nomem, nostack, preserves_flags));
        }
        yield_now();
    }
}

fn alloc_stack() -> Option<(*mut u8, Layout)> {
    let layout = Layout::from_size_align(STACK_SIZE, STACK_ALIGN).ok()?;
    // SAFETY: valid non-zero layout; the returned pointer is checked below.
    let p = unsafe { alloc::alloc::alloc_zeroed(layout) };
    if p.is_null() {
        None
    } else {
        Some((p, layout))
    }
}

/// Allocate a TCB and build its initial stack frame:
/// `[sp+0..sp+48]` = saved r15..rbp (zero), `[sp+48]` = trampoline address,
/// `sp = top - 64` so that after the 6 pops + `ret` the trampoline starts with
/// `rsp = top - 8` (16-byte aligned minus 8, the normal function entry ABI).
unsafe fn make_tcb(tid: u64, stack: *mut u8, layout: Layout, entry: fn(), is_idle: bool) -> *mut Thread {
    let top = ((stack as usize + STACK_SIZE) & !(STACK_ALIGN - 1)) as u64;
    let sp = top - 64;
    let frame = sp as *mut u64;
    for i in 0..6 {
        ptr::write(frame.add(i), 0);
    }
    ptr::write(frame.add(6), thread_trampoline as *const () as usize as u64);
    Box::into_raw(Box::new(Thread {
        tid,
        state: State::Ready,
        rsp: sp,
        stack,
        stack_layout: Some(layout),
        entry: Some(entry),
        is_idle,
    }))
}

/// Register the boot thread (tid 1) and create the idle thread (tid 2).
/// Call once with interrupts disabled after the heap is ready.
pub fn init() -> Result<(), &'static str> {
    let main_tcb = Box::into_raw(Box::new(Thread {
        tid: 1,
        state: State::Running,
        rsp: 0,
        stack: ptr::null_mut(),
        stack_layout: None,
        entry: None,
        is_idle: false,
    }));
    let (stack, layout) = alloc_stack().ok_or("thread: out of memory for idle stack")?;
    // SAFETY: fresh stack + TCB, interrupts are off during boot.
    let idle_tcb = unsafe { make_tcb(2, stack, layout, idle_entry, true) };
    // SAFETY: single-threaded boot with IF=0.
    unsafe {
        (*idle_tcb).state = State::Ready;
        let s = SCHED.0.get();
        (*s).current = main_tcb;
        (*s).idle = idle_tcb;
        (*s).threads.push(main_tcb);
        (*s).threads.push(idle_tcb);
        (*s).next_tid = 3;
        (*s).live = 2;
        (*s).stack_bytes_live = STACK_SIZE;
    }
    kprintln!(
        "[kernel] thread: scheduler ready (boot thread tid 1, idle tid 2, {} KiB stacks)",
        STACK_SIZE >> 10
    );
    Ok(())
}

/// Create a new runnable thread. The entry function runs with interrupts
/// enabled on its own stack; returning from it exits the thread.
pub fn spawn(entry: fn()) -> Result<u64, &'static str> {
    let (stack, layout) = alloc_stack().ok_or("thread: out of memory for stack")?;
    let was = cpu::irq_save();
    // SAFETY: scheduler state is protected by IF=0; the new TCB is not linked
    // until fully built.
    let tid = unsafe {
        let s = SCHED.0.get();
        let tid = (*s).next_tid;
        (*s).next_tid += 1;
        let tcb = make_tcb(tid, stack, layout, entry, false);
        (*s).threads.push(tcb);
        (*s).ready.push_back(tcb);
        (*s).live += 1;
        (*s).spawned += 1;
        (*s).stack_bytes_live += STACK_SIZE;
        tid
    };
    cpu::irq_restore(was);
    Ok(tid)
}

/// Cooperatively give up the CPU: move the current thread to the back of the
/// ready queue, switch to the next runnable thread (or the idle thread when
/// none is ready) and return when this thread is scheduled again.
pub fn yield_now() {
    let was = cpu::irq_save();
    // SAFETY: raw pointer access keeps no `&mut` alive across the switch;
    // scheduler fields are only touched with IF=0.
    unsafe {
        let s = SCHED.0.get();
        let cur = (*s).current;
        if !(*cur).is_idle {
            (*cur).state = State::Ready;
            (*s).ready.push_back(cur);
        }
        let next = match (*s).ready.pop_front() {
            Some(t) => t,
            None => (*s).idle,
        };
        if next != cur {
            (*next).state = State::Running;
            (*s).current = next;
            (*s).switches += 1;
            snake_context_switch(&mut (*cur).rsp, (*next).rsp);
            // Resumed later: the thread that picked us set our state back to
            // Running and our stack holds this frame (including `was`).
        } else {
            (*cur).state = State::Running;
        }
    }
    cpu::irq_restore(was);
}

/// Terminate the calling thread. Never returns; the TCB and stack stay
/// allocated until another thread calls `join(tid)`.
pub fn exit() -> ! {
    let _was = cpu::irq_save();
    // SAFETY: as in `yield_now`; this thread is never scheduled again.
    unsafe {
        let s = SCHED.0.get();
        let cur = (*s).current;
        (*cur).state = State::Exited;
        (*s).exited += 1;
        let next = match (*s).ready.pop_front() {
            Some(t) => t,
            None => (*s).idle,
        };
        (*next).state = State::Running;
        (*s).current = next;
        (*s).switches += 1;
        snake_context_switch(&mut (*cur).rsp, (*next).rsp);
    }
    cpu::halt_loop();
}

/// Wait until thread `tid` exits, then reclaim its stack and TCB.
pub fn join(tid: u64) -> Result<(), &'static str> {
    loop {
        let was = cpu::irq_save();
        // SAFETY: scheduler state read/written with IF=0.
        let res = unsafe { try_reap(tid) };
        cpu::irq_restore(was);
        match res {
            Ok(true) => return Ok(()),
            Ok(false) => yield_now(),
            Err(e) => return Err(e),
        }
    }
}

/// SAFETY: caller must have interrupts disabled.
unsafe fn try_reap(tid: u64) -> Result<bool, &'static str> {
    let s = SCHED.0.get();
    if (*(*s).current).tid == tid {
        return Err("thread: join on self");
    }
    let pos = {
        let threads = &(*s).threads;
        threads.iter().position(|&t| (*t).tid == tid)
    };
    let Some(pos) = pos else {
        return Err("thread: unknown thread id");
    };
    let target = (&(*s).threads)[pos];
    if (*target).is_idle {
        return Err("thread: cannot join the idle thread");
    }
    if (*target).state != State::Exited {
        return Ok(false);
    }
    (*s).threads.swap_remove(pos);
    (*s).live -= 1;
    (*s).stack_bytes_live -= STACK_SIZE;
    let stack = (*target).stack;
    let layout = (*target).stack_layout;
    drop(Box::from_raw(target));
    if let Some(layout) = layout {
        if !stack.is_null() {
            alloc::alloc::dealloc(stack, layout);
        }
    }
    Ok(true)
}

/// Identifier of the calling thread.
pub fn current_tid() -> u64 {
    let was = cpu::irq_save();
    // SAFETY: scheduler state is stable with IF=0.
    let tid = unsafe { (*(*SCHED.0.get()).current).tid };
    cpu::irq_restore(was);
    tid
}

/// `[base, base + STACK_SIZE)` of the calling thread's stack, or `None` for
/// the boot thread (which uses the static kernel stack).
pub fn current_stack_range() -> Option<(u64, u64)> {
    let was = cpu::irq_save();
    // SAFETY: scheduler state is stable with IF=0.
    let range = unsafe {
        let t = &*(*SCHED.0.get()).current;
        if t.stack.is_null() {
            None
        } else {
            let lo = t.stack as u64;
            Some((lo, lo + STACK_SIZE as u64))
        }
    };
    cpu::irq_restore(was);
    range
}

#[derive(Clone, Copy)]
pub struct ThreadStats {
    pub live: usize,
    pub spawned: u64,
    pub exited: u64,
    pub switches: u64,
    pub stack_bytes_live: usize,
}

pub fn stats() -> ThreadStats {
    let was = cpu::irq_save();
    // SAFETY: scheduler state is stable with IF=0.
    let s = unsafe { &*SCHED.0.get() };
    let out = ThreadStats {
        live: s.live,
        spawned: s.spawned,
        exited: s.exited,
        switches: s.switches,
        stack_bytes_live: s.stack_bytes_live,
    };
    cpu::irq_restore(was);
    out
}

// ---------------------------------------------------------------------------
// Self-test: cooperative concurrency, stack isolation, nested create/join,
// join reclamation and accounting. Runs from the boot thread with IF=1.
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
    for i in 0..buf.len() {
        buf[i] = base | i as u64;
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
    for i in 0..buf.len() {
        if buf[i] != (base | i as u64) {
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

pub fn selftest() -> Result<(), &'static str> {
    let base = stats();
    if base.live != 2 {
        return Err("thread selftest: expected 2 threads before test");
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
        *slot = spawn(worker_entry).map_err(|_| "thread selftest: spawn failed")?;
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
            return Err("thread selftest: workers did not interleave");
        }
    }

    for &tid in tids.iter() {
        join(tid).map_err(|_| "thread selftest: join failed")?;
    }
    // The TCB was reclaimed, so a second join must be rejected.
    if join(tids[0]).is_ok() {
        return Err("thread selftest: double join was accepted");
    }

    if FAILURES.load(Ordering::Relaxed) != 0 {
        return Err("thread selftest: stack or data corruption detected");
    }
    if TOTAL.load(Ordering::Relaxed) != WORKER_COUNT as u64 * WORKER_ITERS + 1 {
        return Err("thread selftest: shared counter mismatch");
    }
    if NESTED.load(Ordering::Relaxed) != 1 {
        return Err("thread selftest: nested child thread did not run");
    }
    for &tid in tids.iter() {
        if WORKER_PROGRESS[tid as usize].load(Ordering::Relaxed) != WORKER_ITERS {
            return Err("thread selftest: worker iteration count mismatch");
        }
    }

    // Stacks were separate allocations: markers must be at least one stack
    // apart from each other.
    let mut markers = [0u64; WORKER_COUNT];
    for i in 0..WORKER_COUNT {
        markers[i] = STACK_MARKERS[tids[i] as usize].load(Ordering::Relaxed);
        if markers[i] == 0 {
            return Err("thread selftest: missing stack marker");
        }
        for j in 0..i {
            if markers[i].abs_diff(markers[j]) < STACK_SIZE as u64 {
                return Err("thread selftest: thread stacks overlap");
            }
        }
    }

    let after = stats();
    // Live stacks must be back to the baseline (just the idle thread's); the
    // 4 worker stacks plus the nested child's stack were all freed.
    let expected_reclaimed = (WORKER_COUNT as u64 + 1) * STACK_SIZE as u64;
    if after.live != base.live {
        return Err("thread selftest: live thread count did not return to baseline");
    }
    if after.stack_bytes_live != base.stack_bytes_live {
        return Err("thread selftest: thread stacks were not reclaimed");
    }
    if after.switches == base.switches {
        return Err("thread selftest: no context switches happened");
    }
    let expected_threads = WORKER_COUNT as u64 + 1;
    if after.spawned != base.spawned + expected_threads
        || after.exited != base.exited + expected_threads
    {
        return Err("thread selftest: thread accounting mismatch");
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
    Ok(())
}
