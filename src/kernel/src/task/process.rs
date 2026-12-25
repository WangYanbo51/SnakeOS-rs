//! On the single CPU, IF=0 covers checking for a zombie, registering
//! a waiter and blocking. No table lock or reference spans a switch.
use super::{thread, time, user::Image};
use crate::arch::cpu;
use crate::arch::sync::IrqLock;
use snake_logic::process::ProcessTable;
use snake_user_abi::{
    errno::{ECHILD, EINVAL, ENOMEM},
    Errno,
};

#[cfg(feature = "selftest")]
mod selftest;
#[cfg(feature = "selftest")]
pub(crate) use selftest::selftest;
#[cfg(feature = "selftest")]
static BLOCKED: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

#[cfg(feature = "selftest")]
pub(crate) fn blocked_waits() -> u64 {
    BLOCKED.load(core::sync::atomic::Ordering::SeqCst)
}

pub(crate) const SUPERVISOR: i64 = 0;
const INIT: i64 = 1;
// A fork captures its inherited descriptors in this one-shot runner.
// The scheduler need not know about the sys layer's resource types.
type Runner = alloc::boxed::Box<dyn FnOnce(i64, Image) -> i32 + Send>;

struct Binding {
    tid: u64,
    killed: bool,
    interruptible: bool,
    // The worker takes exclusive ownership on first dispatch.
    pending: Option<(Image, Runner)>,
}

impl Binding {
    fn new(tid: u64, pending: Option<(Image, Runner)>) -> Self {
        Self {
            tid,
            killed: false,
            interruptible: false,
            pending,
        }
    }

    // Called under TABLE with IF=0. Never wake a worker out of a mutex or
    // an uninterruptible I/O operation. Its owner will release those resources.
    fn terminate(&mut self) {
        self.killed = true;
        if self.interruptible {
            thread::wake(self.tid);
        }
    }
}

pub(crate) fn kill(target: i64) -> Result<i64, Errno> {
    if let Some(binding) = TABLE.lock().as_mut().unwrap().kill_target(target)? {
        binding.terminate();
    }
    Ok(0)
}

pub(crate) fn killed(pid: i64) -> bool {
    TABLE
        .lock()
        .as_mut()
        .unwrap()
        .live_mut(pid)
        .expect("running process")
        .killed
}

#[cfg(feature = "selftest")]
pub(crate) fn parked(pid: i64) -> bool {
    TABLE
        .lock()
        .as_mut()
        .unwrap()
        .live_mut(pid)
        .is_ok_and(|b| b.interruptible)
}

// One CPU: the kill check, publication as interruptible and switch must be
// atomic. Never retain a binding reference or table guard across the switch.
fn park(pid: i64, deadline: Option<u64>) {
    assert!(!cpu::interrupts_enabled());
    let mark = |value| {
        TABLE
            .lock()
            .as_mut()
            .unwrap()
            .live_mut(pid)
            .unwrap()
            .interruptible = value;
    };
    mark(true);
    if let Some(tick) = deadline {
        thread::block_until_or_wake(tick);
    } else {
        WAITERS.lock().push_current();
        thread::block_current();
        WAITERS.lock().remove_current();
    }
    mark(false);
}

pub(crate) fn sleep_ms(pid: i64, ms: i64) -> Result<i64, Errno> {
    if !(0..=600_000).contains(&ms) {
        return Err(EINVAL);
    }
    let ticks = (ms as u64 * time::TICK_HZ).div_ceil(1000);
    let was = cpu::irq_save();
    let deadline = time::ticks().saturating_add(ticks);
    while time::ticks() < deadline && !killed(pid) {
        park(pid, Some(deadline));
    }
    cpu::irq_restore(was);
    Ok(0)
}

static TABLE: IrqLock<Option<ProcessTable<Binding>>> = IrqLock::new(None);
static WAITERS: IrqLock<thread::WaitQueue> = IrqLock::new(thread::WaitQueue::new());

/// Initialize lazily and keep the PID counter across boot tests and disk
/// execution. The supervisor never becomes a zombie.
pub(crate) fn ensure_supervisor() -> Result<(), Errno> {
    let mut slot = TABLE.lock();
    if slot.is_none() {
        *slot = Some(ProcessTable::supervised(Binding::new(
            thread::current_tid(),
            None,
        ))?);
    }
    assert_eq!(
        slot.as_mut().unwrap().live_mut(SUPERVISOR)?.tid,
        thread::current_tid()
    );
    Ok(())
}

#[cfg(feature = "selftest")]
pub(crate) fn unreaped() -> usize {
    TABLE.lock().as_ref().unwrap().unreaped()
}

#[cfg(feature = "selftest")]
pub(crate) fn assert_idle() {
    assert_eq!(unreaped(), 0);
    // Only the kernel supervisor remains after draining its children.
    assert!(WAITERS.lock().front_tid().is_none());
    let mut guard = TABLE.lock();
    let table = guard.as_mut().unwrap();
    assert_eq!(
        table.live_mut(SUPERVISOR).unwrap().tid,
        thread::current_tid()
    );
    assert_eq!(
        table.try_wait(SUPERVISOR, -1, |_, _| unreachable!()),
        Err(snake_user_abi::errno::ECHILD)
    );
}

pub(crate) fn spawn(
    parent: i64,
    image: Image,
    run: impl FnOnce(i64, Image) -> i32 + Send + 'static,
) -> Result<i64, Errno> {
    let run: Runner = crate::mm::heap::try_box(run).ok_or(ENOMEM)?;
    // The table guard keeps IF clear until both the TID and image are
    // published. A failed stack allocation consumes neither PID nor slot.
    TABLE.lock().as_mut().unwrap().spawn(parent, || {
        let tid = thread::spawn(worker).map_err(|_| ENOMEM)?;
        thread::detach(tid).expect("new worker cannot have a joiner");
        Ok(Binding::new(tid, Some((image, run))))
    })
}

// PID 1 has no parent. Its boot joiner collects the status and powers
// off, even when the exiting init had children. Never wait on PID 1.
pub(crate) fn run_init(
    image: Image,
    run: impl FnOnce(i64, Image) -> i32 + Send + 'static,
) -> Result<i32, Errno> {
    let run: Runner = crate::mm::heap::try_box(run).ok_or(ENOMEM)?;
    let tid = {
        let mut guard = TABLE.lock();
        let table = guard.as_mut().unwrap();
        table.start_init(|| {
            Ok(Binding::new(
                thread::spawn(worker).map_err(|_| ENOMEM)?,
                Some((image, run)),
            ))
        })?;
        table.live_mut(INIT)?.tid
    };
    thread::join(tid).expect("boot is the sole init joiner");
    // No more spawns are permitted after finish_init. Drain adopted children
    // before returning the original init status to the ACPI shutdown path.
    let drained = drain_children(|_, _| {})?;
    crate::report!("proc.init_drained", "{}", drained);
    let mut guard = TABLE.lock();
    let table = guard.as_mut().unwrap();
    let raw = table
        .take_init_status()
        .ok_or(snake_user_abi::errno::ESRCH)?;
    #[cfg(feature = "selftest")]
    {
        assert!(table.live_mut(INIT).is_err());
        assert!(table.find_live_mut(|b| b.tid == tid).is_none());
        assert_eq!(table.take_init_status(), None);
        drop(guard);
        ensure_supervisor()?;
        assert_idle();
        crate::report!("proc.init_reaped", "ok");
    }
    Ok(raw)
}

fn worker() {
    let (pid, (image, run)) = take_image();
    let raw = run(pid, image);
    cpu::irq_save();
    if pid == INIT {
        let mut guard = TABLE.lock();
        let table = guard.as_mut().unwrap();
        let owner = table.finish_init(raw).unwrap();
        for survivor in table.survivors() {
            survivor.terminate();
        }
        drop(guard);
        assert_eq!(owner.tid, thread::current_tid());
        thread::exit()
    }
    exit(pid, raw)
}

fn take_image() -> (i64, (Image, Runner)) {
    let tid = thread::current_tid();
    let mut guard = TABLE.lock();
    let (pid, binding) = guard
        .as_mut()
        .unwrap()
        .find_live_mut(|b| b.tid == tid)
        .unwrap();
    (pid, binding.pending.take().expect("first dispatch"))
}

fn exit(pid: i64, raw: i32) -> ! {
    assert!(!cpu::interrupts_enabled());
    let binding = TABLE.lock().as_mut().unwrap().exit(pid, raw).unwrap();
    assert_eq!(binding.tid, thread::current_tid());
    assert!(binding.pending.is_none());
    // Reparenting may also make an orphan immediately waitable by PID 1.
    WAITERS.lock().wake_all();
    // Still IF=0. Waiters cannot run until this stack has been switched out.
    thread::exit()
}

/// None means the caller was killed. Never copy a status or consume a
/// zombie on behalf of a caller interrupted while waiting.
pub(crate) fn wait(
    parent: i64,
    target: i64,
    deliver: impl FnOnce(i32) -> Result<(), Errno>,
) -> Result<Option<i64>, Errno> {
    assert!(cpu::interrupts_enabled());
    let was = cpu::irq_save();
    let result = loop {
        if killed(parent) {
            break Ok(None);
        }
        let attempt = TABLE.lock().as_ref().unwrap().waitable(parent, target);
        match attempt {
            Ok(Some(saved)) => break Ok(Some(saved)),
            Err(error) => break Err(error),
            Ok(None) => {
                #[cfg(feature = "selftest")]
                if parent != SUPERVISOR {
                    BLOCKED.fetch_add(1, core::sync::atomic::Ordering::SeqCst);
                }
                park(parent, None);
            }
        }
    };
    thread::collect_exited();
    cpu::irq_restore(was);
    let Some((child, raw)) = result? else {
        return Ok(None);
    };
    // The process has one owner thread. Other parents can move slots
    // while user memory is materialized, but cannot reap this child.
    let tid = thread::current_tid();
    assert_eq!(TABLE.lock().as_mut().unwrap().live_mut(parent)?.tid, tid);
    deliver(raw)?;
    let mut guard = TABLE.lock();
    let table = guard.as_mut().unwrap();
    if table.live_mut(parent)?.killed {
        return Ok(None);
    }
    let reaped = table.try_wait(parent, child, |_, status| {
        assert_eq!(status, raw);
        Ok(())
    })?;
    Ok(Some(reaped.expect("single reaper lost a zombie")))
}

/// The boot supervisor reaps reparented children as well as the foreground
/// process. Never assert an empty table on a production exit.
pub(crate) fn supervise(
    image: Image,
    run: impl FnOnce(i64, Image) -> i32 + Send + 'static,
) -> Result<i32, Errno> {
    let foreground = spawn(SUPERVISOR, image, run)?;
    let mut result = None;
    drain_children(|pid, raw| {
        if pid == foreground {
            result = Some(raw);
        }
    })?;
    result.ok_or(ECHILD)
}

// Reaping a parent can expose more adopted children. Stop only when no
// live or zombie children remain, including the descendants of init.
fn drain_children(mut reaped: impl FnMut(i64, i32)) -> Result<usize, Errno> {
    let mut count = 0;
    loop {
        let mut raw = 0;
        match wait(SUPERVISOR, -1, |status| {
            raw = status;
            Ok(())
        }) {
            Ok(Some(pid)) => {
                reaped(pid, raw);
                count += 1;
            }
            Ok(None) => unreachable!("supervisor cannot be killed"),
            Err(ECHILD) => return Ok(count),
            Err(e) => return Err(e),
        }
    }
}
