//! Kernel threads and a preemptive round-robin scheduler (stages 3a + 3b).
//!
//! - Every thread owns a 32 KiB kernel stack mapped through `vmem` in a
//!   dedicated stack window (`STACK_WINDOW_BASE`), with the 4 KiB page right
//!   below it left non-present as a guard page: a stack overflow faults
//!   instead of silently corrupting neighbouring heap memory. Stack slots are
//!   recycled once a thread is reaped. Each thread also has a `Thread` control
//!   block (TCB) and a 512-byte 16-aligned `fxsave` area for its FPU/SSE state.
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
//! - The ready queue is an intrusive singly linked list threaded through the
//!   TCB (`ready_next`); the sleep list is doubly linked (`sleep_next` /
//!   `sleep_prev`) so `wake_ref` unlinks a sleeper in O(1); blocking
//!   primitives embed a `WaitQueue` whose intrusive FIFO links live in the
//!   TCB (`wait_next`). None of these paths allocate, so the IRQ path and
//!   IF=0 critical sections never touch the heap. Threads that are not
//!   runnable (`Blocked`, `Exited`) are never on the ready list; the idle
//!   thread is never queued either and is picked only when the ready list is
//!   empty.
//! - FPU/SSE state: the IRQ stubs save into / restore from the area pointed to
//!   by `arch::cpu::set_current_fx_ptr` (kept in sync with `current` on every switch). A
//!   thread that is preempted inside its IRQ frame therefore gets its own XMM
//!   state restored when it is resumed, regardless of which thread switched
//!   back to it. Cooperative switches from normal code need no FPU restore
//!   (XMM registers are caller-saved in the SysV ABI and `yield_now` is an
//!   ordinary call), and fresh threads start with a `fninit` + `fxsave` state.
//! - Scheduler state is only touched with interrupts disabled (`irq_save` /
//!   `irq_restore`), and no `&mut` reference is held across `context_switch`
//!   (raw pointers only). The boot thread (`kmain`) is tid 1; the idle thread
//!   is tid 2; `spawn()` hands out tid 3, 4, ...
//! - Threads are joinable by default: `join(tid)` waits for exit and reclaims
//!   the TCB and stack. `detach(tid)` marks a thread detached instead; when it
//!   exits its resources are reclaimed automatically on the next scheduler
//!   pass (or immediately by `detach` itself if it already exited), and
//!   `join` on a detached thread is rejected.

mod lifecycle;
mod scheduler;
mod stack;
mod wait_queue;

pub use lifecycle::detach;
pub use lifecycle::exit;
pub(crate) use lifecycle::join;
use lifecycle::reap_detached;

/// Collect exited detached workers after a waiter has switched back in.
pub(super) fn collect_exited() {
    // SAFETY: with_sched masks interrupts and holds the scheduler cell.
    with_sched(|s| unsafe { reap_detached(s) });
}
pub use scheduler::{on_tick, preempt_point};
use scheduler::{ready_push_back, schedule_locked};
use stack::{alloc_stack, free_stack};
pub use wait_queue::WaitQueue;

use core::arch::global_asm;
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};

use alloc::boxed::Box;
use alloc::vec::Vec;

use boot_abi::PAGE_SIZE;

use crate::arch::cpu;
use crate::arch::paging;
use crate::arch::sync::IrqLock;
use crate::arch::vmem;
use crate::error::{Error, Result};
use crate::kprintln;
use crate::mm::heap;
use crate::task::time;

/// Kernel stack size per thread (vmem-mapped, 8 pages).
pub const STACK_SIZE: usize = 32 * 1024;
const STACK_ALIGN: usize = 16;
const STACK_PAGES: usize = STACK_SIZE / PAGE_SIZE as usize;
/// One guard page below each stack plus the stack pages themselves.
const STACK_SLOT_PAGES: usize = STACK_PAGES + 1;
const STACK_SLOT_BYTES: u64 = STACK_SLOT_PAGES as u64 * PAGE_SIZE;
/// Fixed virtual window for kernel stacks (PML4 slot 384). Each slot is
/// `STACK_SLOT_BYTES`: an unmapped guard page followed by the mapped stack.
const STACK_WINDOW_BASE: u64 = 0xFFFF_C000_0000_0000;
const STACK_WINDOW_SIZE: u64 = 8 * 1024 * 1024 * 1024; // 8 GiB
/// Fixed-size recycled stack-slot list so reaping stays allocation-free.
const MAX_FREE_STACK_SLOTS: usize = 64;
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
    /// Stack base (lowest mapped address) for threads that own a stack; null
    /// for the boot thread (which uses the linker-allocated 64 KiB kernel
    /// stack).
    stack: *mut u8,
    /// Guard-page address (slot base, `stack - PAGE_SIZE`); 0 for boot.
    stack_slot: u64,
    /// Physical base of the 8 contiguous stack pages; 0 for boot.
    stack_phys: u64,
    entry: Option<fn()>,
    is_idle: bool,
    /// Set by `detach`: reclaim automatically on exit instead of waiting for
    /// `join`.
    detached: bool,
    /// Thread blocked in `join` on this TCB (null = none). `exit` wakes it
    /// directly after the state becomes `Exited`, so joining never spins.
    joiner: *mut Thread,
    /// Number of IRQ-safe spinlocks currently held by this thread. Must be 0
    /// whenever the thread blocks or switches away (a spinlock keeps IF=0,
    /// which is CPU-wide state and would leak into the next thread).
    lock_depth: u32,
    /// True while this thread is linked into `Scheduler.sleep_head` (timed
    /// waits); cleared by the timer expiry path and by `wake_ref`.
    in_sleep_list: bool,
    /// Set by `wake_ref` when a blocked thread is made runnable externally; a
    /// timed wait uses this to distinguish a signal from a timeout.
    woken_externally: bool,
    /// Intrusive ready-queue link.
    ready_next: *mut Thread,
    /// Intrusive sleep-list links (doubly linked for O(1) unlink).
    sleep_prev: *mut Thread,
    sleep_next: *mut Thread,
    /// Intrusive FIFO wait-queue link (Mutex / Semaphore / Completion).
    wait_next: *mut Thread,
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
    /// Kernel PML4 physical address, used to map/unmap thread stacks.
    root: u64,
    /// Next never-used stack slot virtual address.
    next_stack_va: u64,
    /// Recycled stack slot virtual addresses (fixed array: no allocation).
    free_stack_slots: [u64; MAX_FREE_STACK_SLOTS],
    free_stack_count: usize,
    /// Set when a detached thread exits; drives the reap pass in
    /// `schedule_locked`.
    has_detached_exited: bool,
}

// SAFETY: TCBs are pinned in kernel allocations. The scheduler owns their
// links and only accesses them under the single-core IRQ-off protocol.
unsafe impl Send for Scheduler {}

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
            root: 0,
            next_stack_va: STACK_WINDOW_BASE,
            free_stack_slots: [0; MAX_FREE_STACK_SLOTS],
            free_stack_count: 0,
            has_detached_exited: false,
        }
    }
}

/// Scheduler state, guarded by the shared IRQ-safe cell. Non-switching paths
/// hold a guard (`with_sched`); paths that call `schedule_locked` use
/// `lock_irq_off`/`release_irq_off` so the flag is cleared while the CPU is
/// switched away and interrupts stay disabled throughout.
static SCHED: IrqLock<Scheduler> = IrqLock::new(Scheduler::new());

/// Run `f` with the scheduler cell locked and IF=0. The closure must not
/// switch threads.
fn with_sched<R>(f: impl FnOnce(*mut Scheduler) -> R) -> R {
    let mut guard = SCHED.lock();
    let s: *mut Scheduler = &mut *guard;
    f(s)
}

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
    // SAFETY: `current` was set to this thread before the switch; the
    // scheduler lock flag is free because the switching-out thread released it
    // before `snake_context_switch`.
    let entry = unsafe {
        let s = SCHED.lock_irq_off();
        let entry = (*(*s).current).entry.expect("thread entry missing");
        SCHED.release_irq_off();
        entry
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

/// Allocate without invoking the infallible heap error handler. The Box
/// owns this exact allocation until publication in the scheduler.
fn allocate_tcb(value: Thread) -> Result<Box<Thread>> {
    #[cfg(feature = "selftest")]
    if FAIL_TCB.swap(false, Ordering::SeqCst) {
        return Err(Error::exhausted("thread: injected TCB allocation failure"));
    }
    // SAFETY: nonzero Thread layout, initialized once before Box takes ownership.
    unsafe {
        let raw = alloc::alloc::alloc(core::alloc::Layout::new::<Thread>()).cast::<Thread>();
        if raw.is_null() {
            return Err(Error::exhausted("thread: out of memory for TCB"));
        }
        raw.write(value);
        Ok(Box::from_raw(raw))
    }
}

#[cfg(feature = "selftest")]
static FAIL_TCB: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

#[cfg(feature = "selftest")]
pub(crate) fn fail_next_tcb() {
    assert!(!cpu::interrupts_enabled());
    FAIL_TCB.store(true, Ordering::SeqCst);
}

/// Allocate a TCB and build its initial stack frame:
/// `[sp+0..sp+48]` = saved r15..rbp (zero), `[sp+48]` = trampoline address,
/// `sp = top - 64` so that after the 6 pops + `ret` the trampoline starts with
/// `rsp = top - 8` (16-byte aligned minus 8, the normal function entry ABI).
unsafe fn make_tcb(tid: u64, s: *mut Scheduler, entry: fn(), is_idle: bool) -> Result<*mut Thread> {
    let (stack, stack_slot, stack_phys) =
        alloc_stack(s).ok_or(Error::exhausted("thread: out of memory for stack"))?;
    let top = ((stack as usize + STACK_SIZE) & !(STACK_ALIGN - 1)) as u64;
    let sp = top - 64;
    let frame = sp as *mut u64;
    for i in 0..6 {
        ptr::write(frame.add(i), 0);
    }
    ptr::write(frame.add(6), thread_trampoline as *const () as usize as u64);
    let allocation = allocate_tcb(Thread {
        tid,
        state: State::Ready,
        rsp: sp,
        stack,
        stack_slot,
        stack_phys,
        entry: Some(entry),
        is_idle,
        detached: false,
        joiner: ptr::null_mut(),
        lock_depth: 0,
        in_sleep_list: false,
        woken_externally: false,
        ready_next: ptr::null_mut(),
        sleep_prev: ptr::null_mut(),
        sleep_next: ptr::null_mut(),
        wait_next: ptr::null_mut(),
        wake_tick: 0,
        fx: FxArea([0; 512]),
    });
    let tcb = match allocation {
        Ok(tcb) => Box::into_raw(tcb),
        Err(error) => {
            free_stack(s, stack_slot, stack_phys);
            return Err(error);
        }
    };
    init_fx(fx_ptr(tcb));
    Ok(tcb)
}

/// Register the boot thread (tid 1) and create the idle thread (tid 2).
/// Call once with interrupts disabled after the heap is ready; `root` is the
/// live kernel PML4 physical address used to map thread stacks.
pub fn init(root: u64) -> Result<()> {
    let main = allocate_tcb(Thread {
        tid: 1,
        state: State::Running,
        rsp: 0,
        stack: ptr::null_mut(),
        stack_slot: 0,
        stack_phys: 0,
        entry: None,
        is_idle: false,
        detached: false,
        joiner: ptr::null_mut(),
        lock_depth: 0,
        in_sleep_list: false,
        woken_externally: false,
        ready_next: ptr::null_mut(),
        sleep_prev: ptr::null_mut(),
        sleep_next: ptr::null_mut(),
        wait_next: ptr::null_mut(),
        wake_tick: 0,
        fx: FxArea([0; 512]),
    })?;
    // SAFETY: single-threaded boot with IF=0; the closure never switches.
    with_sched(|s| unsafe {
        (*s).root = root;
        (*s).threads
            .try_reserve(2)
            .map_err(|_| Error::exhausted("thread: initial table"))?;
        let idle_tcb = make_tcb(2, s, idle_entry, true)?;
        let main_tcb = Box::into_raw(main);
        init_fx(fx_ptr(main_tcb));
        (*s).current = main_tcb;
        (*s).idle = idle_tcb;
        (*s).threads.push(main_tcb);
        (*s).threads.push(idle_tcb);
        (*s).next_tid = 3;
        (*s).live = 2;
        (*s).stack_bytes_live = STACK_SIZE;
        cpu::set_current_fx_ptr(fx_ptr(main_tcb));
        Ok::<(), Error>(())
    })?;
    kprintln!(
        "[kernel] thread: scheduler ready (boot thread tid 1, idle tid 2, {} KiB stacks, guard pages)",
        STACK_SIZE >> 10
    );
    Ok(())
}

/// Create a new runnable thread. The entry function runs with interrupts
/// enabled on its own stack; returning from it exits the thread.
pub fn spawn(entry: fn()) -> Result<u64> {
    // The new TCB is not linked until fully built; the guard keeps IF=0.
    with_sched(|s| unsafe {
        let tid = (*s).next_tid;
        let next = tid
            .checked_add(1)
            .ok_or(Error::exhausted("thread: TID exhausted"))?;
        (*s).threads
            .try_reserve(1)
            .map_err(|_| Error::exhausted("thread: scheduler table"))?;
        let tcb = make_tcb(tid, s, entry, false)?;
        (*s).next_tid = next;
        (*s).threads.push(tcb);
        ready_push_back(s, tcb);
        (*s).live += 1;
        (*s).spawned += 1;
        (*s).stack_bytes_live += STACK_SIZE;
        Ok(tid)
    })
}

/// Cooperatively give up the CPU: move the current thread to the back of the
/// ready queue, switch to the next runnable thread (or the idle thread when
/// none is ready) and return when this thread is scheduled again.
pub fn yield_now() {
    let was = cpu::irq_save();
    // Raw pointer access keeps no `&mut` alive across the switch; the lock
    // flag is released around the switch and reclaimed on resume.
    unsafe {
        let s = SCHED.lock_irq_off();
        if !(*s).current.is_null() {
            schedule_locked(s);
        }
        SCHED.release_irq_off();
    }
    cpu::irq_restore(was);
}

/// Block the current thread until the monotonic tick counter reaches
/// `wake_tick`; the timer IRQ moves the thread back to the ready queue
/// (`on_tick`).
pub fn block_until_tick(wake_tick: u64) {
    let was = cpu::irq_save();
    // SAFETY: the thread is not linked anywhere else while running; the lock
    // flag is released around the switch and reclaimed on resume.
    unsafe {
        let s = SCHED.lock_irq_off();
        if !(*s).current.is_null() {
            // External wake and tick expiry both just return here.
            let _ = block_locked(s, Some(wake_tick));
        }
        SCHED.release_irq_off();
    }
    cpu::irq_restore(was);
}

/// Block the calling thread until the monotonic clock reaches
/// `deadline_us`. Scheduler-side sleep primitive: other runnable threads and
/// the idle thread run while it sleeps.
pub fn wait_until_us(deadline_us: u64) {
    loop {
        if time::uptime_us() >= deadline_us {
            return;
        }
        let wake_tick = deadline_us.saturating_add(999) / 1000;
        block_until_tick(wake_tick);
    }
}

/// Block the calling thread for `n` timer ticks (1 tick = 1 ms).
pub fn sleep_ticks(n: u64) {
    if n == 0 {
        return;
    }
    let wake = time::ticks().saturating_add(n);
    block_until_tick(wake);
}

/// Block the calling thread for `ms` milliseconds.
pub fn sleep_ms(ms: u64) {
    sleep_ticks(ms);
}

/// Block the current thread indefinitely until `wake(tid)` is called. Used
/// by sleepable synchronization primitives (mutex, semaphore, completion).
pub fn block_current() {
    let was = cpu::irq_save();
    // SAFETY: the lock flag is released around the switch and reclaimed on
    // resume.
    unsafe {
        let s = SCHED.lock_irq_off();
        if !(*s).current.is_null() {
            // Woken by wake()/wake_ref(); the signaled flag is not needed.
            let _ = block_locked(s, None);
        }
        SCHED.release_irq_off();
    }
    cpu::irq_restore(was);
}

/// Block the current thread until `wake(tid)` is called (returns `true`) or
/// until `wake_tick` is reached (returns `false`). Must be called with
/// interrupts disabled (it is used inside synchronization critical sections);
/// returns with interrupts still disabled. The caller's lock-free critical
/// section remains atomic because no other thread can run before the switch.
pub fn block_until_or_wake(wake_tick: u64) -> bool {
    if cpu::interrupts_enabled() {
        panic!("thread: block_until_or_wake requires interrupts disabled");
    }
    // SAFETY: called with IF=0; the current thread is running. IF stays 0
    // across the switch and on return.
    unsafe {
        let s = SCHED.lock_irq_off();
        let woken = block_locked(s, Some(wake_tick));
        SCHED.release_irq_off();
        woken
    }
}

/// Core blocking step. `deadline = None` blocks indefinitely; `Some(tick)`
/// wakes on `wake(tid)` or when `tick` arrives. Returns true when woken
/// externally (signal), false on timeout or when the deadline already passed.
/// Caller holds IF=0; returns with IF=0.
///
/// SAFETY: `s` is the scheduler and `s.current` is non-null.
unsafe fn block_locked(s: *mut Scheduler, deadline: Option<u64>) -> bool {
    let cur = (*s).current;
    if let Some(t) = deadline {
        if t <= time::ticks() {
            return false;
        }
    }
    (*cur).state = State::Blocked;
    (*cur).wake_tick = deadline.unwrap_or(u64::MAX);
    (*cur).woken_externally = false;
    (*cur).in_sleep_list = false;
    if deadline.is_some() {
        // Push at the head of the doubly linked sleep list.
        (*cur).sleep_prev = ptr::null_mut();
        (*cur).sleep_next = (*s).sleep_head;
        if !(*s).sleep_head.is_null() {
            (*(*s).sleep_head).sleep_prev = cur;
        }
        (*s).sleep_head = cur;
        (*cur).in_sleep_list = true;
    }
    schedule_locked(s);
    (*cur).woken_externally
}

/// Remove `t` from the scheduler sleep list in O(1).
///
/// SAFETY: caller holds the scheduler cell and IF=0; `t` is a live TCB.
unsafe fn sleep_unlink(s: *mut Scheduler, t: *mut Thread) {
    let prev = (*t).sleep_prev;
    let next = (*t).sleep_next;
    if prev.is_null() {
        (*s).sleep_head = next;
    } else {
        (*prev).sleep_next = next;
    }
    if !next.is_null() {
        (*next).sleep_prev = prev;
    }
    (*t).sleep_prev = ptr::null_mut();
    (*t).sleep_next = ptr::null_mut();
    (*t).in_sleep_list = false;
}

/// Make the specific thread `t` runnable again, unlinking it from the sleep
/// list in O(1) if it had a deadline. Returns true when `t` was blocked.
/// Performs no allocation and is safe from IRQ context.
///
/// SAFETY: `s` is the scheduler, the scheduler cell is held with IF=0, and `t`
/// points at a live TCB.
unsafe fn wake_ref(s: *mut Scheduler, t: *mut Thread) -> bool {
    if (*t).state != State::Blocked {
        return false;
    }
    if (*t).in_sleep_list {
        sleep_unlink(s, t);
    }
    (*t).state = State::Ready;
    (*t).woken_externally = true;
    ready_push_back(s, t);
    true
}

/// Make a `Blocked` thread runnable again, removing it from the sleep list if
/// it was waiting with a deadline. Returns true when the thread was blocked.
/// Performs no allocation and is safe from IRQ context.
pub fn wake(tid: u64) -> bool {
    with_sched(|s| unsafe {
        let pos = {
            let threads = &(*s).threads;
            threads.iter().position(|&t| (*t).tid == tid)
        };
        match pos {
            None => false,
            Some(pos) => {
                let t = (&(*s).threads)[pos];
                wake_ref(s, t)
            }
        }
    })
}

/// Raw pointer to the calling thread's TCB.
fn current_ptr() -> *mut Thread {
    with_sched(|s| unsafe { (*s).current })
}

/// Increment the calling thread's held-spinlock count (used by `sync`).
pub fn lock_depth_enter() {
    with_sched(|s| unsafe {
        if !(*s).current.is_null() {
            (*(*s).current).lock_depth += 1;
        }
    });
}

/// Decrement the calling thread's held-spinlock count (used by `sync`).
pub fn lock_depth_leave() {
    with_sched(|s| unsafe {
        if !(*s).current.is_null() {
            let cur = (*s).current;
            if (*cur).lock_depth > 0 {
                (*cur).lock_depth -= 1;
            }
        }
    });
}

/// Number of IRQ-safe spinlocks currently held by the calling thread.
#[cfg(feature = "selftest")]
pub fn lock_depth() -> u32 {
    with_sched(|s| unsafe {
        if (*s).current.is_null() {
            0
        } else {
            (*(*s).current).lock_depth
        }
    })
}

/// True when the calling thread holds no spinlock and may therefore block
/// (sleep, wait on a mutex/semaphore/completion) safely.
#[cfg(feature = "selftest")]
pub fn can_block() -> bool {
    lock_depth() == 0
}

/// Identifier of the calling thread.
pub fn current_tid() -> u64 {
    with_sched(|s| unsafe { (*(*s).current).tid })
}

/// `[base, base + STACK_SIZE)` of the calling thread's stack, or `None` for
/// the boot thread (which uses the static kernel stack).
#[cfg(feature = "selftest")]
pub fn current_stack_range() -> Option<(u64, u64)> {
    with_sched(|s| unsafe {
        let t = &*(*s).current;
        if t.stack.is_null() {
            None
        } else {
            let lo = t.stack as u64;
            Some((lo, lo + STACK_SIZE as u64))
        }
    })
}

/// How many times the idle thread has woken from `hlt`.
#[cfg(feature = "selftest")]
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
    with_sched(|s| unsafe {
        let s = &*s;
        ThreadStats {
            live: s.live,
            spawned: s.spawned,
            exited: s.exited,
            switches: s.switches,
            stack_bytes_live: s.stack_bytes_live,
        }
    })
}

#[cfg(feature = "selftest")]
mod selftest;
#[cfg(feature = "selftest")]
pub use selftest::{
    selftest, selftest_churn_and_stress, selftest_preempt, selftest_stack_and_detach,
};
