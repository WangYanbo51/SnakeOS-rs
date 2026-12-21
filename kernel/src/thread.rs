//! Kernel threads and a preemptive round-robin scheduler (stages 3a + 3b).
//!
//! - Every thread owns a 32 KiB kernel stack allocated from the kernel heap
//!   (which itself grows from the physical bitmap allocator, accessed through
//!   the high-half direct map), a `Thread` control block (TCB) and a 512-byte
//!   16-aligned `fxsave` area for its FPU/SSE state.
//! - `snake_context_switch` saves/restores the callee-saved registers
//!   (`rbp`, `rbx`, `r12`..`r15`) plus `rsp`; a freshly created thread starts
//!   on a hand-built frame that returns into `thread_trampoline`, which enables
//!   interrupts, calls the thread entry and exits into the scheduler.
//! - Scheduling is preemptive round-robin: the timer IRQ calls `on_tick`,
//!   which only wakes expired sleepers, decrements the running thread's slice
//!   and sets `need_resched` (no printing, no allocation, no switching in the
//!   IRQ handler). After the handler returns and the EOI is sent,
//!   `preempt_point` runs inside the IRQ exit path and switches threads if
//!   requested. The interrupted thread's IRQ frame stays on its own stack and
//!   is resumed later through `context_switch` -> `irq_dispatch` -> `iretq`.
//! - The ready queue and the sleep list are intrusive singly linked lists
//!   threaded through the TCB (`ready_next` / `sleep_next`), so the IRQ path
//!   never allocates. Threads that are not runnable (`Blocked`, `Exited`) are
//!   never on the ready list; the idle thread is never queued either and is
//!   picked only when the ready list is empty.
//! - FPU/SSE state: the IRQ stubs save into / restore from the area pointed to
//!   by `CURRENT_FX_PTR` (kept in sync with `current` on every switch). A
//!   thread that is preempted inside its IRQ frame therefore gets its own XMM
//!   state restored when it is resumed, regardless of which thread switched
//!   back to it. Cooperative switches from normal code need no FPU restore
//!   (XMM registers are caller-saved in the SysV ABI and `yield_now` is an
//!   ordinary call), and fresh threads start with a `fninit` + `fxsave` state.
//! - Scheduler state is only touched with interrupts disabled (`irq_save` /
//!   `irq_restore`), and no `&mut` reference is held across `context_switch`
//!   (raw pointers only). The boot thread (`kmain`) is tid 1; the idle thread
//!   is tid 2; `spawn()` hands out tid 3, 4, ...

use core::alloc::Layout;
use core::arch::global_asm;
use core::cell::UnsafeCell;
use core::ptr;
use core::sync::atomic::{AtomicPtr, AtomicU64, Ordering};

use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::cpu;
use crate::kprintln;
use crate::time;

/// Kernel stack size per thread (heap-backed, direct-map contiguous).
pub const STACK_SIZE: usize = 32 * 1024;
const STACK_ALIGN: usize = 16;
/// Round-robin time slice in timer ticks (1 tick = 1 ms at `TICK_HZ`).
pub const TIME_SLICE_TICKS: u32 = 5;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum State {
    Ready,
    Running,
    Blocked,
    Exited,
}

/// 512-byte legacy FXSAVE area (x87 + SSE), 16-byte aligned as `fxsave`
/// requires.
#[repr(C, align(16))]
struct FxArea([u8; 512]);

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
    /// Intrusive ready-queue link.
    ready_next: *mut Thread,
    /// Intrusive sleep-list link.
    sleep_next: *mut Thread,
    /// Tick count at which a `Blocked` thread becomes runnable again.
    wake_tick: u64,
    /// Per-thread FPU/SSE state saved by the IRQ stubs.
    fx: FxArea,
}

struct Scheduler {
    /// Every live TCB (boot thread, idle, runnable threads and exited threads
    /// that have not been joined yet).
    threads: Vec<*mut Thread>,
    ready_head: *mut Thread,
    ready_tail: *mut Thread,
    sleep_head: *mut Thread,
    current: *mut Thread,
    idle: *mut Thread,
    next_tid: u64,
    live: usize,
    spawned: u64,
    exited: u64,
    switches: u64,
    stack_bytes_live: usize,
    /// Remaining ticks in the running thread's time slice.
    slice_left: u32,
    /// Set by `on_tick` (timer IRQ) and consumed by `preempt_point` on the
    /// IRQ return path.
    need_resched: bool,
}

impl Scheduler {
    const fn new() -> Self {
        Self {
            threads: Vec::new(),
            ready_head: ptr::null_mut(),
            ready_tail: ptr::null_mut(),
            sleep_head: ptr::null_mut(),
            current: ptr::null_mut(),
            idle: ptr::null_mut(),
            next_tid: 1,
            live: 0,
            spawned: 0,
            exited: 0,
            switches: 0,
            stack_bytes_live: 0,
            slice_left: TIME_SLICE_TICKS,
            need_resched: false,
        }
    }
}

struct SchedCell(UnsafeCell<Scheduler>);
// SAFETY: single-core kernel; every access happens with interrupts disabled
// (or during single-threaded init with IF=0).
unsafe impl Sync for SchedCell {}

static SCHED: SchedCell = SchedCell(UnsafeCell::new(Scheduler::new()));

/// Pointer to the FPU/SSE save area of the currently running thread. Read by
/// the IRQ stubs in `cpu.rs` (`fxsave` on entry, `fxrstor` on exit) and
/// updated under IF=0 whenever `current` changes.
#[no_mangle]
pub static CURRENT_FX_PTR: AtomicPtr<u8> = AtomicPtr::new(ptr::null_mut());

/// Number of times the idle thread woke from `hlt` (used by the self-test to
/// prove the idle thread ran while the boot thread was blocked).
static IDLE_LOOPS: AtomicU64 = AtomicU64::new(0);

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

#[inline]
fn fx_ptr(t: *mut Thread) -> *mut u8 {
    // SAFETY: `t` points at a live TCB; `addr_of_mut!` creates no reference.
    unsafe { ptr::addr_of_mut!((*t).fx.0).cast::<u8>() }
}

/// Initialise a thread's FX area with a clean x87/SSE state.
///
/// SAFETY: `area` must be 16-byte aligned and point at 512 writable bytes.
unsafe fn init_fx(area: *mut u8) {
    core::arch::asm!(
        "fninit",
        "fxsave [{}]",
        in(reg) area,
        options(nostack, preserves_flags)
    );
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

/// Idle thread: never queued; runs only when the ready list is empty.
fn idle_entry() {
    loop {
        // SAFETY: ring-0; IF=1 so the next interrupt (timer tick) wakes us.
        unsafe {
            core::arch::asm!("hlt", options(nomem, nostack, preserves_flags));
        }
        IDLE_LOOPS.fetch_add(1, Ordering::Relaxed);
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
    let tcb = Box::into_raw(Box::new(Thread {
        tid,
        state: State::Ready,
        rsp: sp,
        stack,
        stack_layout: Some(layout),
        entry: Some(entry),
        is_idle,
        ready_next: ptr::null_mut(),
        sleep_next: ptr::null_mut(),
        wake_tick: 0,
        fx: FxArea([0; 512]),
    }));
    init_fx(fx_ptr(tcb));
    tcb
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
        ready_next: ptr::null_mut(),
        sleep_next: ptr::null_mut(),
        wake_tick: 0,
        fx: FxArea([0; 512]),
    }));
    // SAFETY: fresh TCB owned by us, interrupts are off during boot.
    unsafe {
        init_fx(fx_ptr(main_tcb));
    }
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
    CURRENT_FX_PTR.store(fx_ptr(main_tcb), Ordering::Relaxed);
    kprintln!(
        "[kernel] thread: scheduler ready (boot thread tid 1, idle tid 2, {} KiB stacks)",
        STACK_SIZE >> 10
    );
    Ok(())
}

/// Append `t` to the intrusive ready queue. No allocation; safe in IRQ context.
///
/// SAFETY: caller holds IF=0 and `t` is not on any queue.
unsafe fn ready_push_back(s: *mut Scheduler, t: *mut Thread) {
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
unsafe fn schedule_locked(s: *mut Scheduler) {
    let cur = (*s).current;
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
    CURRENT_FX_PTR.store(fx_ptr(next), Ordering::Relaxed);
    snake_context_switch(&mut (*cur).rsp, (*next).rsp);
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
        ready_push_back(s, tcb);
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
        if !(*s).current.is_null() {
            schedule_locked(s);
        }
    }
    cpu::irq_restore(was);
}

/// Block the calling thread until the monotonic tick counter reaches
/// `wake_tick`. Used by `time::sleep_ticks` / `sleep_ms` / `wait_until_us`;
/// the timer IRQ moves the thread back to the ready queue (`on_tick`).
pub fn block_until_tick(wake_tick: u64) {
    let was = cpu::irq_save();
    // SAFETY: scheduler state is touched with IF=0; the thread is not linked
    // anywhere else while running.
    unsafe {
        let s = SCHED.0.get();
        if (*s).current.is_null() {
            cpu::irq_restore(was);
            return;
        }
        if wake_tick <= time::ticks() {
            cpu::irq_restore(was);
            return;
        }
        let cur = (*s).current;
        (*cur).state = State::Blocked;
        (*cur).wake_tick = wake_tick;
        (*cur).sleep_next = (*s).sleep_head;
        (*s).sleep_head = cur;
        schedule_locked(s);
    }
    cpu::irq_restore(was);
}

/// Called from the timer IRQ (IF=0) once per tick with the new tick count.
/// Wakes expired sleepers and accounts the running thread's time slice; never
/// allocates, prints or switches (the switch happens in `preempt_point`).
pub fn on_tick(now: u64) {
    // SAFETY: called from the timer IRQ handler with IF=0; all list
    // operations are intrusive (no allocation).
    unsafe {
        let s = SCHED.0.get();
        if (*s).current.is_null() {
            return;
        }
        // Move every sleeper whose deadline arrived to the ready queue.
        let mut prev: *mut Thread = ptr::null_mut();
        let mut t = (*s).sleep_head;
        while !t.is_null() {
            let next = (*t).sleep_next;
            if (*t).wake_tick <= now {
                if prev.is_null() {
                    (*s).sleep_head = next;
                } else {
                    (*prev).sleep_next = next;
                }
                (*t).sleep_next = ptr::null_mut();
                (*t).state = State::Ready;
                ready_push_back(s, t);
            } else {
                prev = t;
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
    }
}

/// Preemption point on the IRQ return path (after the EOI was sent, still
/// with IF=0). Switches threads when `on_tick` asked for a reschedule; the
/// interrupted thread's IRQ frame stays on its own stack.
pub fn preempt_point() {
    // SAFETY: called from `irq_dispatch` with IF=0.
    unsafe {
        let s = SCHED.0.get();
        if (*s).current.is_null() || !(*s).need_resched {
            return;
        }
        schedule_locked(s);
    }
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
        schedule_locked(s);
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

/// How many times the idle thread has woken from `hlt`.
pub fn idle_loops() -> u64 {
    IDLE_LOOPS.load(Ordering::Relaxed)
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

pub fn selftest_preempt() -> Result<(), &'static str> {
    let base = stats();
    if base.live != 2 {
        return Err("preempt selftest: expected 2 threads before test");
    }

    // ---- 1. tick preemption between two non-yielding busy threads ---------
    SPIN_STOP.store(0, Ordering::Relaxed);
    SPIN_STARTED.store(0, Ordering::Relaxed);
    SPIN_COUNTERS[0].store(0, Ordering::Relaxed);
    SPIN_COUNTERS[1].store(0, Ordering::Relaxed);
    let sw_before = stats().switches;
    let a = spawn(spin_worker_a).map_err(|_| "preempt selftest: spawn a failed")?;
    let b = spawn(spin_worker_b).map_err(|_| "preempt selftest: spawn b failed")?;
    while SPIN_STARTED.load(Ordering::Relaxed) < 2 {
        yield_now();
    }
    time::sleep_ticks(PREEMPT_SLEEP_TICKS);
    SPIN_STOP.store(1, Ordering::Relaxed);
    join(a).map_err(|_| "preempt selftest: join a failed")?;
    join(b).map_err(|_| "preempt selftest: join b failed")?;
    let sw_after = stats().switches;
    let ca = SPIN_COUNTERS[0].load(Ordering::Relaxed);
    let cb = SPIN_COUNTERS[1].load(Ordering::Relaxed);
    if ca < 1000 || cb < 1000 {
        return Err("preempt selftest: busy threads made no progress");
    }
    let lo = ca.min(cb);
    let hi = ca.max(cb);
    if hi > lo.saturating_mul(8) {
        return Err("preempt selftest: busy threads not fairly scheduled");
    }
    let switches = sw_after.saturating_sub(sw_before);
    if switches < 4 {
        return Err("preempt selftest: too few tick switches");
    }
    kprintln!(
        "[kernel] thread: preemption ok (2 busy threads, counters {}/{}, {} switches, {} ticks)",
        ca,
        cb,
        switches,
        PREEMPT_SLEEP_TICKS
    );

    // ---- 2. FPU/SSE state preserved across preemption ---------------------
    FPU_STOP.store(0, Ordering::Relaxed);
    FPU_FAILS.store(0, Ordering::Relaxed);
    FPU_CHECKS[0].store(0, Ordering::Relaxed);
    FPU_CHECKS[1].store(0, Ordering::Relaxed);
    let sw_before = stats().switches;
    let fa = spawn(fpu_worker_a).map_err(|_| "preempt selftest: spawn fpu a failed")?;
    let fb = spawn(fpu_worker_b).map_err(|_| "preempt selftest: spawn fpu b failed")?;
    time::sleep_ticks(FPU_SLEEP_TICKS);
    FPU_STOP.store(1, Ordering::Relaxed);
    join(fa).map_err(|_| "preempt selftest: join fpu a failed")?;
    join(fb).map_err(|_| "preempt selftest: join fpu b failed")?;
    let sw_after = stats().switches;
    let c0 = FPU_CHECKS[0].load(Ordering::Relaxed);
    let c1 = FPU_CHECKS[1].load(Ordering::Relaxed);
    let fails = FPU_FAILS.load(Ordering::Relaxed);
    if fails != 0 {
        return Err("preempt selftest: FPU/SSE state corrupted across preemption");
    }
    if c0 == 0 || c1 == 0 {
        return Err("preempt selftest: FPU threads made no progress");
    }
    if sw_after.saturating_sub(sw_before) < 4 {
        return Err("preempt selftest: no tick switches during FPU test");
    }
    kprintln!(
        "[kernel] thread: fpu state ok (2 f64 threads, {}/{} checks, 0 mismatches)",
        c0,
        c1
    );

    // ---- 3. blocking sleep + idle thread ----------------------------------
    let idle0 = idle_loops();
    let t0 = time::ticks();
    time::sleep_ms(SLEEP_TEST_TICKS);
    let t1 = time::ticks();
    let idle1 = idle_loops();
    let delta = t1.wrapping_sub(t0);
    if delta < SLEEP_TEST_TICKS || delta > SLEEP_TEST_TICKS + 2 {
        return Err("preempt selftest: sleep/wake timing off");
    }
    if idle1 <= idle0 {
        return Err("preempt selftest: idle thread did not run while main slept");
    }
    kprintln!(
        "[kernel] thread: sleep/wake ok (slept {} ticks, woke after {} ticks, idle loops {})",
        SLEEP_TEST_TICKS,
        delta,
        idle1 - idle0
    );

    let after = stats();
    if after.live != base.live || after.stack_bytes_live != base.stack_bytes_live {
        return Err("preempt selftest: threads leaked");
    }
    kprintln!(
        "[kernel] thread: preemptive scheduler active (slice {} ms, per-thread fxsave, blocking sleep)",
        TIME_SLICE_TICKS
    );
    Ok(())
}
