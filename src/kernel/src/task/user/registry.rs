//! On the single CPU, IF=0 covers checking for a zombie, registering
//! a waiter and blocking. No table lock or reference spans a switch.
use super::{cpu, thread, Image};
use crate::arch::sync::IrqLock;
use snake_logic::process::ProcessTable;
use snake_user_abi::{errno::ENOMEM, Errno};

struct Binding {
    tid: u64,
    // The worker takes exclusive ownership on first dispatch.
    pending: Option<Image>,
}

static TABLE: IrqLock<Option<ProcessTable<Binding>>> = IrqLock::new(None);
static WAITERS: IrqLock<thread::WaitQueue> = IrqLock::new(thread::WaitQueue::new());

/// Initialize lazily and keep the PID counter across boot tests and disk
/// execution. The supervisor never becomes a zombie.
pub(super) fn ensure_supervisor() -> Result<(), Errno> {
    let mut slot = TABLE.lock();
    if slot.is_none() {
        *slot = Some(ProcessTable::new(Binding {
            tid: thread::current_tid(),
            pending: None,
        })?);
    }
    assert_eq!(
        slot.as_mut().unwrap().live_mut(1)?.tid,
        thread::current_tid()
    );
    Ok(())
}

pub(super) fn assert_idle() {
    // Only the kernel supervisor (PID 1) remains after draining its children.
    assert!(WAITERS.lock().front_tid().is_none());
    let mut guard = TABLE.lock();
    let table = guard.as_mut().unwrap();
    assert_eq!(table.live_mut(1).unwrap().tid, thread::current_tid());
    assert_eq!(
        table.try_wait(1, -1, |_, _| unreachable!()),
        Err(snake_user_abi::errno::ECHILD)
    );
}

pub(super) fn spawn(parent: i64, image: Image) -> Result<i64, Errno> {
    // The table guard keeps IF clear until both the TID and image are
    // published. A failed stack allocation consumes neither PID nor slot.
    TABLE.lock().as_mut().unwrap().spawn(parent, || {
        let tid = thread::spawn(super::worker).map_err(|_| ENOMEM)?;
        thread::detach(tid).expect("new worker cannot have a joiner");
        Ok(Binding {
            tid,
            pending: Some(image),
        })
    })
}

pub(super) fn take_image() -> (i64, Image) {
    let tid = thread::current_tid();
    let mut guard = TABLE.lock();
    let (pid, binding) = guard
        .as_mut()
        .unwrap()
        .find_live_mut(|b| b.tid == tid)
        .unwrap();
    (pid, binding.pending.take().expect("first dispatch"))
}

pub(super) fn exit(pid: i64, raw: i32) -> ! {
    assert!(!cpu::interrupts_enabled());
    let binding = TABLE.lock().as_mut().unwrap().exit(pid, raw).unwrap();
    assert_eq!(binding.tid, thread::current_tid());
    assert!(binding.pending.is_none());
    // Reparenting may also make an orphan immediately waitable by PID 1.
    WAITERS.lock().wake_all();
    // Still IF=0. Waiters cannot run until this stack has been switched out.
    thread::exit()
}

pub(super) fn wait(
    parent: i64,
    target: i64,
    mut deliver: impl FnMut(i32) -> Result<(), Errno>,
) -> Result<i64, Errno> {
    let was = cpu::irq_save();
    let result = loop {
        let attempt = TABLE
            .lock()
            .as_mut()
            .unwrap()
            .try_wait(parent, target, |binding, raw| {
                assert_eq!(binding.tid, thread::current_tid());
                deliver(raw)
            });
        match attempt {
            Ok(Some(pid)) => break Ok(pid),
            Err(error) => break Err(error),
            Ok(None) => {
                #[cfg(feature = "selftest")]
                if parent != 1 {
                    super::fixtures::blocked();
                }
                WAITERS.lock().push_current();
                thread::block_current();
                WAITERS.lock().remove_current();
            }
        }
    };
    thread::collect_exited();
    cpu::irq_restore(was);
    result
}
