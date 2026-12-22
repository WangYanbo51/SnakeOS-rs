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
//! - Threads are joinable by default: `join(tid)` waits for exit and reclaims
//!   the TCB and stack. `detach(tid)` marks a thread detached instead; when it
//!   exits its resources are reclaimed automatically on the next scheduler
//!   pass (or immediately by `detach` itself if it already exited), and
//!   `join` on a detached thread is rejected.

use core::arch::global_asm;
use core::cell::UnsafeCell;
use core::ptr;
use core::sync::atomic::{AtomicPtr, AtomicU64, Ordering};

use alloc::boxed::Box;
use alloc::vec::Vec;

use boot_abi::PAGE_SIZE;

use crate::arch::cpu;
use crate::mm::heap;
use crate::kprintln;
use crate::arch::paging;
use crate::task::time;
use crate::arch::vmem;
use crate::error::{Error, Result};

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
    /// Number of IRQ-safe spinlocks currently held by this thread. Must be 0
    /// whenever the thread blocks or switches away (a spinlock keeps IF=0,
    /// which is CPU-wide state and would leak into the next thread).
    lock_depth: u32,
    /// True while this thread is linked into `Scheduler.sleep_head` (timed
    /// waits); cleared by the timer expiry path and by `wake`.
    in_sleep_list: bool,
    /// Set by `wake` when a blocked thread is made runnable externally; a
    /// timed wait uses this to distinguish a signal from a timeout.
    woken_externally: bool,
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

/// Allocate a fresh stack: pick a stack slot (recycled or bumped), allocate
/// 8 contiguous physical pages, zero them through the direct map and map them
/// WB/RW/NX at `slot + PAGE_SIZE` through `vmem`. The guard page at `slot`
/// stays non-present. Caller holds IF=0.
///
/// SAFETY: `s` is the scheduler and `s.root` is the live kernel PML4.
unsafe fn alloc_stack(s: *mut Scheduler) -> Option<(*mut u8, u64, u64)> {
    let from_free = (*s).free_stack_count > 0;
    let slot = if from_free {
        let c = (*s).free_stack_count - 1;
        (*s).free_stack_count = c;
        (*s).free_stack_slots[c]
    } else {
        let slot = (*s).next_stack_va;
        let window_end = STACK_WINDOW_BASE + STACK_WINDOW_SIZE;
        match slot.checked_add(STACK_SLOT_BYTES) {
            Some(end) if slot >= STACK_WINDOW_BASE && end <= window_end => {}
            _ => return None,
        }
        (*s).next_stack_va = slot + STACK_SLOT_BYTES;
        slot
    };
    let stack_va = slot + PAGE_SIZE;
    let root = (*s).root;
    // The closure runs with IF=0 and must not allocate from the heap (it only
    // touches the physical allocator and page tables).
    let mapped = heap::with_phys(|phys| -> Result<u64> {
        let paddr = phys
            .allocate(STACK_PAGES)
            .ok_or(Error::exhausted("thread: out of memory for stack"))?;
        // Zero the pages through the direct map (they may hold stale data).
        // SAFETY: fresh pages reachable via the direct map.
        unsafe {
            ptr::write_bytes(paging::phys_to_virt(paddr) as *mut u8, 0, STACK_SIZE);
        }
        if let Err(e) = vmem::map_at(
            phys,
            root,
            stack_va,
            paddr,
            STACK_SIZE as u64,
            vmem::MapFlags::new(vmem::MemType::Wb).write(true),
        ) {
            let _ = phys.deallocate(paddr, STACK_PAGES);
            return Err(e);
        }
        Ok(paddr)
    });
    match mapped {
        Some(Ok(paddr)) => Some((stack_va as *mut u8, slot, paddr)),
        _ => {
            // Roll back the slot selection so a failed spawn leaks nothing.
            if from_free {
                if (*s).free_stack_count < MAX_FREE_STACK_SLOTS {
                    let c = (*s).free_stack_count;
                    (*s).free_stack_slots[c] = slot;
                    (*s).free_stack_count = c + 1;
                }
            } else {
                (*s).next_stack_va = slot;
            }
            None
        }
    }
}

/// Unmap a stack, return its physical pages to the allocator and recycle its
/// virtual slot. Runs with IF=0; performs no heap allocation.
///
/// SAFETY: `s` is the scheduler; `slot`/`stack_phys` describe a live stack
/// that is no longer in use by any thread.
unsafe fn free_stack(s: *mut Scheduler, slot: u64, stack_phys: u64) {
    if slot == 0 || stack_phys == 0 {
        return;
    }
    let stack_va = slot + PAGE_SIZE;
    let root = (*s).root;
    heap::with_phys(|phys| {
        if let Ok(unmapped) = vmem::unmap(phys, root, stack_va, STACK_SIZE as u64) {
            if unmapped == STACK_PAGES {
                let _ = phys.deallocate(stack_phys, STACK_PAGES);
            }
        }
    });
    if (*s).free_stack_count < MAX_FREE_STACK_SLOTS {
        let c = (*s).free_stack_count;
        (*s).free_stack_slots[c] = slot;
        (*s).free_stack_count = c + 1;
    }
}

/// Allocate a TCB and build its initial stack frame:
/// `[sp+0..sp+48]` = saved r15..rbp (zero), `[sp+48]` = trampoline address,
/// `sp = top - 64` so that after the 6 pops + `ret` the trampoline starts with
/// `rsp = top - 8` (16-byte aligned minus 8, the normal function entry ABI).
unsafe fn make_tcb(
    tid: u64,
    stack: *mut u8,
    stack_slot: u64,
    stack_phys: u64,
    entry: fn(),
    is_idle: bool,
) -> *mut Thread {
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
        stack_slot,
        stack_phys,
        entry: Some(entry),
        is_idle,
        detached: false,
        lock_depth: 0,
        in_sleep_list: false,
        woken_externally: false,
        ready_next: ptr::null_mut(),
        sleep_next: ptr::null_mut(),
        wake_tick: 0,
        fx: FxArea([0; 512]),
    }));
    init_fx(fx_ptr(tcb));
    tcb
}

/// Register the boot thread (tid 1) and create the idle thread (tid 2).
/// Call once with interrupts disabled after the heap is ready; `root` is the
/// live kernel PML4 physical address used to map thread stacks.
pub fn init(root: u64) -> Result<()> {
    let main_tcb = Box::into_raw(Box::new(Thread {
        tid: 1,
        state: State::Running,
        rsp: 0,
        stack: ptr::null_mut(),
        stack_slot: 0,
        stack_phys: 0,
        entry: None,
        is_idle: false,
        detached: false,
        lock_depth: 0,
        in_sleep_list: false,
        woken_externally: false,
        ready_next: ptr::null_mut(),
        sleep_next: ptr::null_mut(),
        wake_tick: 0,
        fx: FxArea([0; 512]),
    }));
    // SAFETY: fresh TCB owned by us, interrupts are off during boot.
    unsafe {
        init_fx(fx_ptr(main_tcb));
    }
    let s = SCHED.0.get();
    // SAFETY: single-threaded boot with IF=0.
    unsafe {
        (*s).root = root;
    }
    let (stack, slot, stack_phys) =
        unsafe { alloc_stack(s) }.ok_or(Error::exhausted("thread: out of memory for idle stack"))?;
    // SAFETY: fresh stack + TCB, interrupts are off during boot.
    let idle_tcb = unsafe { make_tcb(2, stack, slot, stack_phys, idle_entry, true) };
    // SAFETY: single-threaded boot with IF=0.
    unsafe {
        (*idle_tcb).state = State::Ready;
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
        "[kernel] thread: scheduler ready (boot thread tid 1, idle tid 2, {} KiB stacks, guard pages)",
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
    // A spinlock keeps interrupts disabled; switching away while holding one
    // would leak IF=0 into the next thread (and the lock would stay locked).
    if !cur.is_null() && (*cur).lock_depth != 0 {
        panic!("sync: context switch while holding a spinlock");
    }
    // Reclaim detached threads that exited earlier; they are no longer on the
    // CPU, so their stacks and TCBs can be freed here. Allocation-free.
    reap_detached(s);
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
#[cfg(feature = "selftest")]
pub fn spawn(entry: fn()) -> Result<u64> {
    let was = cpu::irq_save();
    // SAFETY: scheduler state is protected by IF=0; the new TCB is not linked
    // until fully built.
    let res = unsafe {
        let s = SCHED.0.get();
        match alloc_stack(s) {
            None => Err(Error::exhausted("thread: out of memory for stack")),
            Some((stack, slot, stack_phys)) => {
                let tid = (*s).next_tid;
                (*s).next_tid += 1;
                let tcb = make_tcb(tid, stack, slot, stack_phys, entry, false);
                (*s).threads.push(tcb);
                ready_push_back(s, tcb);
                (*s).live += 1;
                (*s).spawned += 1;
                (*s).stack_bytes_live += STACK_SIZE;
                Ok(tid)
            }
        }
    };
    cpu::irq_restore(was);
    res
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

/// Block the current thread until the monotonic tick counter reaches
/// `wake_tick`; the timer IRQ moves the thread back to the ready queue
/// (`on_tick`).
pub fn block_until_tick(wake_tick: u64) {
    let was = cpu::irq_save();
    // SAFETY: scheduler state is touched with IF=0; the thread is not linked
    // anywhere else while running.
    unsafe {
        let s = SCHED.0.get();
        if !(*s).current.is_null() {
            let _ = block_locked(s, Some(wake_tick));
        }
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
    // SAFETY: scheduler state is touched with IF=0.
    unsafe {
        let s = SCHED.0.get();
        if !(*s).current.is_null() {
            let _ = block_locked(s, None);
        }
    }
    cpu::irq_restore(was);
}

/// Block the current thread until `wake(tid)` is called (returns `true`) or
/// until `wake_tick` is reached (returns `false`). Must be called with
/// interrupts disabled (it is used inside synchronization critical sections);
/// returns with interrupts still disabled. The caller's lock-free critical
/// section remains atomic because no other thread can run before the switch.
#[cfg(feature = "selftest")]
pub fn block_until_or_wake(wake_tick: u64) -> bool {
    if cpu::interrupts_enabled() {
        panic!("thread: block_until_or_wake requires interrupts disabled");
    }
    // SAFETY: called with IF=0; the current thread is running.
    unsafe {
        let s = SCHED.0.get();
        block_locked(s, Some(wake_tick))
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
        (*cur).sleep_next = (*s).sleep_head;
        (*s).sleep_head = cur;
        (*cur).in_sleep_list = true;
    }
    schedule_locked(s);
    (*cur).woken_externally
}

/// Make a `Blocked` thread runnable again, removing it from the sleep list if
/// it was waiting with a deadline. Returns true when the thread was blocked.
/// Performs no allocation and is safe from IRQ context.
pub fn wake(tid: u64) -> bool {
    let was = cpu::irq_save();
    let woke = unsafe {
        let s = SCHED.0.get();
        let pos = {
            let threads = &(*s).threads;
            threads.iter().position(|&t| (*t).tid == tid)
        };
        match pos {
            None => false,
            Some(pos) => {
                let t = (&(*s).threads)[pos];
                if (*t).state != State::Blocked {
                    false
                } else {
                    if (*t).in_sleep_list {
                        let mut prev: *mut Thread = ptr::null_mut();
                        let mut p = (*s).sleep_head;
                        while !p.is_null() {
                            if p == t {
                                if prev.is_null() {
                                    (*s).sleep_head = (*t).sleep_next;
                                } else {
                                    (*prev).sleep_next = (*t).sleep_next;
                                }
                                break;
                            }
                            prev = p;
                            p = (*p).sleep_next;
                        }
                        (*t).sleep_next = ptr::null_mut();
                        (*t).in_sleep_list = false;
                    }
                    (*t).state = State::Ready;
                    (*t).woken_externally = true;
                    ready_push_back(s, t);
                    true
                }
            }
        }
    };
    cpu::irq_restore(was);
    woke
}

/// Increment the calling thread's held-spinlock count (used by `sync`).
pub fn lock_depth_enter() {
    let was = cpu::irq_save();
    // SAFETY: scheduler state is stable with IF=0.
    unsafe {
        let s = SCHED.0.get();
        if !(*s).current.is_null() {
            (*(*s).current).lock_depth += 1;
        }
    }
    cpu::irq_restore(was);
}

/// Decrement the calling thread's held-spinlock count (used by `sync`).
pub fn lock_depth_leave() {
    let was = cpu::irq_save();
    // SAFETY: scheduler state is stable with IF=0.
    unsafe {
        let s = SCHED.0.get();
        if !(*s).current.is_null() {
            let cur = (*s).current;
            if (*cur).lock_depth > 0 {
                (*cur).lock_depth -= 1;
            }
        }
    }
    cpu::irq_restore(was);
}

/// Number of IRQ-safe spinlocks currently held by the calling thread.
#[cfg(feature = "selftest")]
pub fn lock_depth() -> u32 {
    let was = cpu::irq_save();
    // SAFETY: scheduler state is stable with IF=0.
    let d = unsafe {
        let s = SCHED.0.get();
        if (*s).current.is_null() {
            0
        } else {
            (*(*s).current).lock_depth
        }
    };
    cpu::irq_restore(was);
    d
}

/// True when the calling thread holds no spinlock and may therefore block
/// (sleep, wait on a mutex/semaphore/completion) safely.
#[cfg(feature = "selftest")]
pub fn can_block() -> bool {
    lock_depth() == 0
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
                (*t).in_sleep_list = false;
                (*t).woken_externally = false;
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
/// allocated until another thread calls `join(tid)`, or are reclaimed
/// automatically on the next scheduler pass if the thread was detached.
pub fn exit() -> ! {
    let _was = cpu::irq_save();
    // SAFETY: as in `yield_now`; this thread is never scheduled again.
    unsafe {
        let s = SCHED.0.get();
        let cur = (*s).current;
        (*cur).state = State::Exited;
        (*s).exited += 1;
        if (*cur).detached {
            (*s).has_detached_exited = true;
        }
        schedule_locked(s);
    }
    cpu::halt_loop();
}

/// Wait until thread `tid` exits, then reclaim its stack and TCB.
#[cfg(feature = "selftest")]
pub fn join(tid: u64) -> Result<()> {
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

/// Detach thread `tid`: when it exits, its TCB and stack are reclaimed
/// automatically instead of waiting for `join`. If the thread already exited,
/// it is reclaimed immediately. Joining a detached thread is rejected.
#[cfg(feature = "selftest")]
pub fn detach(tid: u64) -> Result<()> {
    let was = cpu::irq_save();
    // SAFETY: scheduler state is touched with IF=0.
    let res = unsafe {
        let s = SCHED.0.get();
        if (*(*s).current).tid == tid {
            Err(Error::invalid("thread: detach on self"))
        } else {
            match find_pos(s, tid) {
                None => Err(Error::missing("thread: unknown thread id")),
                Some(pos) => {
                    let target = (&(*s).threads)[pos];
                    if (*target).is_idle {
                        Err(Error::invalid("thread: cannot detach the idle thread"))
                    } else if (*target).detached {
                        Err(Error::conflict("thread: already detached"))
                    } else {
                        (*target).detached = true;
                        if (*target).state == State::Exited {
                            (*s).has_detached_exited = true;
                            reap_detached(s);
                        }
                        Ok(())
                    }
                }
            }
        }
    };
    cpu::irq_restore(was);
    res
}

/// SAFETY: caller must have interrupts disabled.
#[cfg(feature = "selftest")]
unsafe fn find_pos(s: *mut Scheduler, tid: u64) -> Option<usize> {
    let threads = &(*s).threads;
    threads.iter().position(|&t| (*t).tid == tid)
}

/// Reclaim the thread at `pos` in `s.threads` (must be `Exited` and not the
/// running thread). Frees the TCB, unmaps the stack, returns its physical
/// pages and recycles its virtual slot. Performs no heap allocation.
///
/// SAFETY: caller holds IF=0; `pos` is valid and not `current`.
unsafe fn reap_at(s: *mut Scheduler, pos: usize) {
    let target = (&(*s).threads)[pos];
    (*s).threads.swap_remove(pos);
    (*s).live -= 1;
    (*s).stack_bytes_live -= STACK_SIZE;
    let slot = (*target).stack_slot;
    let stack_phys = (*target).stack_phys;
    drop(Box::from_raw(target));
    free_stack(s, slot, stack_phys);
}

/// Reclaim every exited detached thread that is not currently running.
///
/// SAFETY: caller holds IF=0.
unsafe fn reap_detached(s: *mut Scheduler) {
    if !(*s).has_detached_exited {
        return;
    }
    let cur = (*s).current;
    let mut remaining = false;
    let mut i = 0;
    while i < (*s).threads.len() {
        let t = (&(*s).threads)[i];
        let dead_detached = (*t).detached && (*t).state == State::Exited && !(*t).is_idle;
        if dead_detached && t != cur {
            reap_at(s, i);
        } else {
            if dead_detached {
                // The exiting thread itself is still running on its stack;
                // keep the flag so a later scheduler pass reaps it.
                remaining = true;
            }
            i += 1;
        }
    }
    (*s).has_detached_exited = remaining;
}

/// SAFETY: caller must have interrupts disabled.
#[cfg(feature = "selftest")]
unsafe fn try_reap(tid: u64) -> Result<bool> {
    let s = SCHED.0.get();
    if (*(*s).current).tid == tid {
        return Err(Error::invalid("thread: join on self"));
    }
    let Some(pos) = find_pos(s, tid) else {
        return Err(Error::missing("thread: unknown thread id"));
    };
    let target = (&(*s).threads)[pos];
    if (*target).is_idle {
        return Err(Error::invalid("thread: cannot join the idle thread"));
    }
    if (*target).detached {
        return Err(Error::conflict("thread: cannot join a detached thread"));
    }
    if (*target).state != State::Exited {
        return Ok(false);
    }
    reap_at(s, pos);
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
#[cfg(feature = "selftest")]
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

#[cfg(feature = "selftest")]
mod selftests {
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

pub fn selftest() -> Result<()> {
    let base = stats();
    if base.live != 2 {
        return Err(Error::corrupt("thread selftest: expected 2 threads before test"));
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
        *slot = spawn(worker_entry).map_err(|_| Error::exhausted("thread selftest: spawn failed"))?;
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
            return Err(Error::corrupt("thread selftest: workers did not interleave"));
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
        return Err(Error::corrupt("thread selftest: stack or data corruption detected"));
    }
    if TOTAL.load(Ordering::Relaxed) != WORKER_COUNT as u64 * WORKER_ITERS + 1 {
        return Err(Error::corrupt("thread selftest: shared counter mismatch"));
    }
    if NESTED.load(Ordering::Relaxed) != 1 {
        return Err(Error::corrupt("thread selftest: nested child thread did not run"));
    }
    for &tid in tids.iter() {
        if WORKER_PROGRESS[tid as usize].load(Ordering::Relaxed) != WORKER_ITERS {
            return Err(Error::corrupt("thread selftest: worker iteration count mismatch"));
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
        return Err(Error::corrupt("thread selftest: live thread count did not return to baseline"));
    }
    if after.stack_bytes_live != base.stack_bytes_live {
        return Err(Error::corrupt("thread selftest: thread stacks were not reclaimed"));
    }
    if after.switches == base.switches {
        return Err(Error::corrupt("thread selftest: no context switches happened"));
    }
    let expected_threads = WORKER_COUNT as u64 + 1;
    if after.spawned != base.spawned + expected_threads
        || after.exited != base.exited + expected_threads
    {
        return Err(Error::corrupt("thread selftest: thread accounting mismatch"));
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
        return Err(Error::corrupt("preempt selftest: expected 2 threads before test"));
    }

    // ---- 1. tick preemption between two non-yielding busy threads ---------
    SPIN_STOP.store(0, Ordering::Relaxed);
    SPIN_STARTED.store(0, Ordering::Relaxed);
    SPIN_COUNTERS[0].store(0, Ordering::Relaxed);
    SPIN_COUNTERS[1].store(0, Ordering::Relaxed);
    let sw_before = stats().switches;
    let a = spawn(spin_worker_a).map_err(|_| Error::exhausted("preempt selftest: spawn a failed"))?;
    let b = spawn(spin_worker_b).map_err(|_| Error::exhausted("preempt selftest: spawn b failed"))?;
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
        return Err(Error::corrupt("preempt selftest: busy threads made no progress"));
    }
    let lo = ca.min(cb);
    let hi = ca.max(cb);
    if hi > lo.saturating_mul(8) {
        return Err(Error::corrupt("preempt selftest: busy threads not fairly scheduled"));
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
    let fa = spawn(fpu_worker_a).map_err(|_| Error::exhausted("preempt selftest: spawn fpu a failed"))?;
    let fb = spawn(fpu_worker_b).map_err(|_| Error::exhausted("preempt selftest: spawn fpu b failed"))?;
    sleep_ticks(FPU_SLEEP_TICKS);
    FPU_STOP.store(1, Ordering::Relaxed);
    join(fa).map_err(|_| Error::exhausted("preempt selftest: join fpu a failed"))?;
    join(fb).map_err(|_| Error::exhausted("preempt selftest: join fpu b failed"))?;
    let sw_after = stats().switches;
    let c0 = FPU_CHECKS[0].load(Ordering::Relaxed);
    let c1 = FPU_CHECKS[1].load(Ordering::Relaxed);
    let fails = FPU_FAILS.load(Ordering::Relaxed);
    if fails != 0 {
        return Err(Error::corrupt("preempt selftest: FPU/SSE state corrupted across preemption"));
    }
    if c0 == 0 || c1 == 0 {
        return Err(Error::corrupt("preempt selftest: FPU threads made no progress"));
    }
    if sw_after.saturating_sub(sw_before) < 4 {
        return Err(Error::corrupt("preempt selftest: no tick switches during FPU test"));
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
    if delta < SLEEP_TEST_TICKS || delta > SLEEP_TEST_TICKS + 2 {
        return Err(Error::corrupt("preempt selftest: sleep/wake timing off"));
    }
    if idle1 <= idle0 {
        return Err(Error::corrupt("preempt selftest: idle thread did not run while main slept"));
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
    let guard = lo - PAGE_SIZE as u64;
    GUARD_STACK_LO.store(lo, Ordering::Relaxed);
    GUARD_STACK_HI.store(hi, Ordering::Relaxed);
    GUARD_ADDR.store(guard, Ordering::Relaxed);
    // Page-table metadata: guard page absent, stack mapped WB RW NX kernel.
    let root = unsafe { (*SCHED.0.get()).root };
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
        return Err(Error::corrupt("thread extras selftest: expected 2 threads before test"));
    }
    let root = unsafe { (*SCHED.0.get()).root };

    // ---- 1. stack guard page ---------------------------------------------
    GUARD_STACK_LO.store(0, Ordering::Relaxed);
    GUARD_STACK_HI.store(0, Ordering::Relaxed);
    GUARD_ADDR.store(0, Ordering::Relaxed);
    GUARD_CAUGHT.store(0, Ordering::Relaxed);
    GUARD_ERR.store(0, Ordering::Relaxed);
    GUARD_CR2.store(0, Ordering::Relaxed);
    GUARD_MAPPING_OK.store(0, Ordering::Relaxed);
    let gtid =
        spawn(guard_worker).map_err(|_| Error::exhausted("thread extras selftest: spawn guard worker failed"))?;
    join(gtid).map_err(|_| Error::exhausted("thread extras selftest: join guard worker failed"))?;
    let lo = GUARD_STACK_LO.load(Ordering::Relaxed);
    let hi = GUARD_STACK_HI.load(Ordering::Relaxed);
    let guard = GUARD_ADDR.load(Ordering::Relaxed);
    if lo == 0 || hi != lo + STACK_SIZE as u64 || guard + PAGE_SIZE != lo {
        return Err(Error::corrupt("thread extras selftest: guard worker stack range invalid"));
    }
    if GUARD_MAPPING_OK.load(Ordering::Relaxed) == 0 {
        return Err(Error::corrupt("thread extras selftest: stack/guard mapping metadata mismatch"));
    }
    let caught = GUARD_CAUGHT.load(Ordering::Relaxed) != 0;
    let err = GUARD_ERR.load(Ordering::Relaxed);
    let cr2 = GUARD_CR2.load(Ordering::Relaxed);
    if !(caught && cr2 == guard && (err & 0x1F) == 0x2) {
        return Err(Error::corrupt("thread extras selftest: guard page write did not fault as non-present"));
    }
    if vmem::query(root, guard).is_some() || vmem::query(root, lo).is_some() {
        return Err(Error::corrupt("thread extras selftest: stack was not unmapped on join"));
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
        return Err(Error::corrupt("thread extras selftest: double detach was accepted"));
    }
    if join(dtid).is_ok() {
        return Err(Error::corrupt("thread extras selftest: join of a detached thread was accepted"));
    }
    if detach(current_tid()).is_ok() {
        return Err(Error::corrupt("thread extras selftest: detach on self was accepted"));
    }
    if detach(2).is_ok() {
        return Err(Error::corrupt("thread extras selftest: detach of idle thread was accepted"));
    }
    if detach(999_999).is_ok() {
        return Err(Error::corrupt("thread extras selftest: detach of unknown tid was accepted"));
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
            return Err(Error::corrupt("thread extras selftest: detached thread was not auto-reaped"));
        }
        yield_now();
    }
    let after = stats();
    if after.spawned != before.spawned + 1 || after.exited != before.exited + 1 {
        return Err(Error::corrupt("thread extras selftest: detach accounting mismatch"));
    }
    if join(dtid).is_ok() || detach(dtid).is_ok() {
        return Err(Error::corrupt("thread extras selftest: reaped detached tid still accepted"));
    }
    // Detaching an already-exited thread reaps it immediately.
    let before2 = stats();
    QUICK_RAN.store(0, Ordering::Relaxed);
    let qtid = spawn(quick_worker)
        .map_err(|_| Error::exhausted("thread extras selftest: spawn quick worker failed"))?;
    let deadline = time::ticks() + 500;
    while stats().exited != before2.exited + 1 {
        if time::ticks() > deadline {
            return Err(Error::corrupt("thread extras selftest: quick worker did not exit"));
        }
        yield_now();
    }
    if QUICK_RAN.load(Ordering::Relaxed) != 1 {
        return Err(Error::corrupt("thread extras selftest: quick worker did not run"));
    }
    detach(qtid).map_err(|_| Error::corrupt("thread extras selftest: detach of exited thread failed"))?;
    let after2 = stats();
    if after2.live != before2.live || after2.stack_bytes_live != before2.stack_bytes_live {
        return Err(Error::corrupt("thread extras selftest: detach of exited thread did not reap immediately"));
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
        return Err(Error::corrupt("thread stress selftest: expected 2 threads before test"));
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
            let tid =
                spawn(churn_worker).map_err(|_| Error::exhausted("thread churn selftest: spawn failed"))?;
            if first_tid == 0 {
                first_tid = tid;
            }
            if tid <= last_tid {
                return Err(Error::corrupt("thread churn selftest: thread ids were reused"));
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
            return Err(Error::corrupt("thread churn selftest: resources leaked after a batch"));
        }
        if batch == 0 {
            steady_heap = Some(heap::stats());
            steady_va = unsafe { (*SCHED.0.get()).next_stack_va };
        }
    }
    if CHURN_RAN.load(Ordering::Relaxed) != total {
        return Err(Error::corrupt("thread churn selftest: worker run count mismatch"));
    }
    if last_tid - first_tid + 1 != total {
        return Err(Error::corrupt("thread churn selftest: tids were not strictly increasing"));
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
        return Err(Error::corrupt("thread churn selftest: heap grew during spawn/join churn"));
    }
    if unsafe { (*SCHED.0.get()).next_stack_va } != steady_va {
        return Err(Error::corrupt("thread churn selftest: stack slots were not reused"));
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
        return Err(Error::corrupt("thread stress selftest: stress ran too briefly"));
    }
    if STRESS_FPU_FAILS.load(Ordering::Relaxed) != 0 {
        return Err(Error::corrupt("thread stress selftest: FPU state corrupted under stress"));
    }
    if STRESS_DATA_FAILS.load(Ordering::Relaxed) != 0
        || STRESS_CHILD_FAILS.load(Ordering::Relaxed) != 0
    {
        return Err(Error::corrupt("thread stress selftest: data or nested-child failure under stress"));
    }
    let children = STRESS_CHILDREN_SPAWNED.load(Ordering::Relaxed);
    if children == 0 || STRESS_CHILDREN_RAN.load(Ordering::Relaxed) != children {
        return Err(Error::corrupt("thread stress selftest: nested child accounting mismatch"));
    }
    let heap_ops = STRESS_HEAP_OPS.load(Ordering::Relaxed);
    if heap_ops == 0 {
        return Err(Error::corrupt("thread stress selftest: no heap churn happened"));
    }
    let mut fpu_checks = 0u64;
    for (i, slot) in STRESS_PROGRESS.iter().enumerate() {
        if slot.load(Ordering::Relaxed) == 0 {
            return Err(Error::corrupt("thread stress selftest: a worker made no progress"));
        }
        fpu_checks += STRESS_FPU_CHECKS[i].load(Ordering::Relaxed);
    }
    if fpu_checks == 0 {
        return Err(Error::corrupt("thread stress selftest: no FPU checks happened"));
    }
    let after = stats();
    if after.live != base2.live || after.stack_bytes_live != base2.stack_bytes_live {
        return Err(Error::corrupt("thread stress selftest: threads leaked"));
    }
    let expected_spawns = STRESS_WORKERS as u64 + children;
    if after.spawned != base2.spawned + expected_spawns
        || after.exited != base2.exited + expected_spawns
    {
        return Err(Error::corrupt("thread stress selftest: stress accounting mismatch"));
    }
    let h_after = heap::stats();
    if h_after.used_bytes != h_before.used_bytes || h_after.alloc_count != h_before.alloc_count {
        return Err(Error::corrupt("thread stress selftest: heap leaked during stress"));
    }
    let switches = after.switches.saturating_sub(sw_before);
    if switches < 50 {
        return Err(Error::corrupt("thread stress selftest: too few context switches"));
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
}

#[cfg(feature = "selftest")]
pub use selftests::{
    selftest, selftest_churn_and_stress, selftest_preempt, selftest_stack_and_detach,
};
