//! On the single CPU, IF=0 covers checking for a zombie, registering
//! a waiter and blocking. No table lock or reference spans a switch.
use super::{thread, user::Image};
use crate::arch::cpu;
use crate::arch::sync::IrqLock;
use snake_logic::process::ProcessTable;
use snake_user_abi::{errno::ENOMEM, Errno};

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
    // The worker takes exclusive ownership on first dispatch.
    pending: Option<(Image, Runner)>,
}

static TABLE: IrqLock<Option<ProcessTable<Binding>>> = IrqLock::new(None);
static WAITERS: IrqLock<thread::WaitQueue> = IrqLock::new(thread::WaitQueue::new());

/// Initialize lazily and keep the PID counter across boot tests and disk
/// execution. The supervisor never becomes a zombie.
pub(crate) fn ensure_supervisor() -> Result<(), Errno> {
    let mut slot = TABLE.lock();
    if slot.is_none() {
        *slot = Some(ProcessTable::supervised(Binding {
            tid: thread::current_tid(),
            pending: None,
        })?);
    }
    assert_eq!(
        slot.as_mut().unwrap().live_mut(SUPERVISOR)?.tid,
        thread::current_tid()
    );
    Ok(())
}

#[cfg(feature = "selftest")]
pub(crate) fn assert_idle() {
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
        Ok(Binding {
            tid,
            pending: Some((image, run)),
        })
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
            Ok(Binding {
                tid: thread::spawn(worker).map_err(|_| ENOMEM)?,
                pending: Some((image, run)),
            })
        })?;
        table.live_mut(INIT)?.tid
    };
    thread::join(tid).expect("boot is the sole init joiner");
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
        crate::report!("proc.init_reaped", "ok");
    }
    Ok(raw)
}

fn worker() {
    let (pid, (image, run)) = take_image();
    let raw = run(pid, image);
    cpu::irq_save();
    if pid == INIT {
        let owner = TABLE.lock().as_mut().unwrap().finish_init(raw).unwrap();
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

pub(crate) fn wait(
    parent: i64,
    target: i64,
    deliver: impl FnOnce(i32) -> Result<(), Errno>,
) -> Result<i64, Errno> {
    assert!(cpu::interrupts_enabled());
    let was = cpu::irq_save();
    let result = loop {
        let attempt = TABLE.lock().as_ref().unwrap().waitable(parent, target);
        match attempt {
            Ok(Some(saved)) => break Ok(saved),
            Err(error) => break Err(error),
            Ok(None) => {
                #[cfg(feature = "selftest")]
                if parent != SUPERVISOR {
                    BLOCKED.fetch_add(1, core::sync::atomic::Ordering::SeqCst);
                }
                WAITERS.lock().push_current();
                thread::block_current();
                WAITERS.lock().remove_current();
            }
        }
    };
    thread::collect_exited();
    cpu::irq_restore(was);
    let (child, raw) = result?;
    // The process has one owner thread. Other parents can move slots
    // while user memory is materialized, but cannot reap this child.
    let tid = thread::current_tid();
    assert_eq!(TABLE.lock().as_mut().unwrap().live_mut(parent)?.tid, tid);
    deliver(raw)?;
    let reaped = TABLE
        .lock()
        .as_mut()
        .unwrap()
        .try_wait(parent, child, |_, status| {
            assert_eq!(status, raw);
            Ok(())
        })?;
    Ok(reaped.expect("single reaper lost a zombie"))
}

/// The boot supervisor reaps reparented children as well as the foreground
/// process. Never assert an empty table on a production exit.
pub(crate) fn supervise(
    image: Image,
    run: impl FnOnce(i64, Image) -> i32 + Send + 'static,
) -> Result<i32, Errno> {
    let foreground = spawn(SUPERVISOR, image, run)?;
    let mut result = None;
    loop {
        let mut raw = 0;
        match wait(SUPERVISOR, -1, |status| {
            raw = status;
            Ok(())
        }) {
            Ok(pid) if pid == foreground => result = Some(raw),
            Ok(_) => (),
            Err(snake_user_abi::errno::ECHILD) => {
                return result.ok_or(snake_user_abi::errno::ECHILD)
            }
            Err(e) => return Err(e),
        }
    }
}
