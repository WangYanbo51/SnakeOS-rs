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
type Runner = alloc::boxed::Box<dyn FnOnce(i64) -> i32 + Send>;

/// Bounded display name from the executable path, never from user argv.
#[derive(Clone, Copy)]
pub(crate) struct Name([u8; 48]);

impl Name {
    pub(crate) fn new(path: &str) -> Self {
        let stem = path.trim_end_matches('/').rsplit('/').next().unwrap_or("");
        let mut name = Self([0; 48]);
        let mut pos = 0;
        for c in stem.chars() {
            let c = if c.is_control() { '?' } else { c };
            if pos + c.len_utf8() > name.0.len() {
                break;
            }
            pos += c.encode_utf8(&mut name.0[pos..]).len();
        }
        name
    }
}
impl core::fmt::Display for Name {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let name = core::str::from_utf8(&self.0)
            .unwrap_or("")
            .trim_end_matches('\0');
        f.write_str(if name.is_empty() { "-" } else { name })
    }
}

pub(crate) fn set_name(pid: i64, name: Name) {
    TABLE
        .lock()
        .as_mut()
        .unwrap()
        .live_mut(pid)
        .expect("running process")
        .name = name;
}

mod event;
pub(crate) use event::{Event, POLL};
mod jobs;
mod signals;
pub(crate) use jobs::*;
pub(crate) use signals::{
    child_mask, exchange_mask, finish_handler, reset_handlers, sigaction, sigmask, Delivery,
    ThreadMask,
};
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Account {
    Root,
    Guest,
}

impl Account {
    pub(crate) fn id(self) -> u32 {
        match self {
            Self::Root => snake_user_abi::types::UID_ROOT,
            Self::Guest => snake_user_abi::types::UID_GUEST,
        }
    }

    fn can_signal(self, other: Self) -> bool {
        self == Self::Root || self == other
    }
}

pub(crate) fn account(pid: i64) -> Account {
    TABLE
        .lock()
        .as_mut()
        .unwrap()
        .live_mut(pid)
        .unwrap()
        .account
}

/// Return true only for a real transition. No saved privileged identity.
pub(crate) fn set_uid(pid: i64, uid: u32) -> Result<bool, Errno> {
    use snake_user_abi::{
        errno::EPERM,
        types::{UID_GUEST, UID_ROOT},
    };
    let mut guard = TABLE.lock();
    let owner = guard.as_mut().unwrap().live_mut(pid)?;
    if uid == owner.account.id() {
        return Ok(false);
    }
    match uid {
        UID_GUEST if pid > INIT => {
            owner.account = Account::Guest;
            Ok(true)
        }
        UID_ROOT | UID_GUEST => Err(EPERM),
        _ => Err(EINVAL),
    }
}

struct Process {
    account: Account,
    job: jobs::Job,
    signals: signals::Signals,
    name: Name,
    killed: bool,
    reaping: bool,
    leader: ThreadBinding,
}

// The scheduler owns the actual kernel thread. This record holds only
// its process membership, per-thread signal state and one-shot entry.
struct ThreadBinding {
    tid: u64,
    mask: signals::ThreadMask,
    interruptible: bool,
    // The worker takes exclusive ownership on first dispatch.
    pending: Option<Runner>,
}

impl ThreadBinding {
    fn wake_if_interruptible(&self) {
        if self.interruptible {
            thread::wake(self.tid);
        }
    }
}

impl Process {
    fn new(tid: u64, pending: Option<Runner>) -> Self {
        Self {
            account: Account::Root,
            job: jobs::Job::default(),
            signals: signals::Signals::default(),
            name: Name([0; 48]),
            killed: false,
            reaping: false,
            leader: ThreadBinding {
                tid,
                mask: Default::default(),
                interruptible: false,
                pending,
            },
        }
    }

    // Called under TABLE with IF=0. Never wake a worker out of a mutex or
    // an uninterruptible I/O operation. Its owner will release those resources.
    fn terminate(&mut self) {
        self.killed = true;
        self.leader.wake_if_interruptible();
    }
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
        .is_ok_and(|b| b.leader.interruptible)
}

fn mark_interruptible(pid: i64, value: bool) {
    debug_assert!(!cpu::interrupts_enabled());
    let mut guard = TABLE.lock();
    let owner = guard
        .as_mut()
        .unwrap()
        .live_mut(pid)
        .expect("active process");
    owner.leader.interruptible = value;
}

// One CPU: the kill check, publication as interruptible and switch must be
// atomic. Never retain a binding reference or table guard across the switch.
fn park(pid: i64, deadline: Option<u64>) {
    assert!(!cpu::interrupts_enabled());
    mark_interruptible(pid, true);
    if let Some(tick) = deadline {
        thread::block_until_or_wake(tick);
    } else {
        WAITERS.lock().push_current();
        thread::block_current();
        WAITERS.lock().remove_current();
    }
    mark_interruptible(pid, false);
}

/// With IF clear, claim one callback or apply a newly unmasked default
/// action before resuming. No guard survives a stop or a user transition.
pub(crate) fn prepare_user(pid: i64) -> Result<Option<Delivery>, ()> {
    debug_assert!(!cpu::interrupts_enabled());
    loop {
        {
            let mut guard = TABLE.lock();
            let b = guard.as_mut().unwrap().live_mut(pid).unwrap();
            if b.killed {
                return Err(());
            }
            if !b.job.stopped {
                let delivery = signals::take(b);
                if !b.job.stopped && !b.killed {
                    return Ok(delivery);
                }
                continue;
            }
        }
        park(pid, None);
    }
}

pub(crate) fn sleep_ms(pid: i64, ms: i64) -> Result<i64, Errno> {
    if !(0..=600_000).contains(&ms) {
        return Err(EINVAL);
    }
    let ticks = (ms as u64 * time::TICK_HZ).div_ceil(1000);
    let was = cpu::irq_save();
    let deadline = time::ticks().saturating_add(ticks);
    while time::ticks() < deadline && !killed(pid) {
        suspend_point(pid);
        if signals::interrupted(pid) {
            cpu::irq_restore(was);
            return Err(snake_user_abi::errno::EINTR);
        }
        if !killed(pid) && time::ticks() < deadline {
            park(pid, Some(deadline));
        }
    }
    cpu::irq_restore(was);
    Ok(0)
}

#[derive(Clone, Copy)]
pub(crate) struct ProcessInfo {
    pub(crate) name: Name,
    pub(crate) pid: i64,
    pub(crate) parent: i64,
    pub(crate) tid: Option<u64>,
    pub(crate) state: &'static str,
}

/// Reserve before disabling interrupts. No table reference escapes this call.
pub(crate) fn snapshot() -> crate::error::Result<alloc::vec::Vec<ProcessInfo>> {
    let mut rows = alloc::vec::Vec::new();
    rows.try_reserve_exact(snake_user_abi::layout::MAX_PROCS)
        .map_err(|_| crate::error::Error::exhausted("process snapshot"))?;
    if let Some(table) = TABLE.lock().as_ref() {
        for (pid, parent, binding) in table.processes() {
            rows.push(ProcessInfo {
                name: binding.map_or(Name([0; 48]), |b| b.name),
                pid,
                parent,
                tid: binding.map(|b| b.leader.tid),
                state: match binding {
                    None => "zombie",
                    Some(b) if b.killed => "killed",
                    Some(b) if b.job.stopped => "stopped",
                    Some(b) if b.leader.interruptible => "waiting",
                    Some(_) => "live",
                },
            });
        }
    }
    Ok(rows)
}

static TABLE: IrqLock<Option<ProcessTable<Process>>> = IrqLock::new(None);
static WAITERS: IrqLock<thread::WaitQueue> = IrqLock::new(thread::WaitQueue::new());

/// Initialize lazily and keep the PID counter across boot tests and disk
/// execution. The supervisor never becomes a zombie.
pub(crate) fn ensure_supervisor() -> Result<(), Errno> {
    let mut slot = TABLE.lock();
    if slot.is_none() {
        *slot = Some(ProcessTable::supervised(Process::new(
            thread::current_tid(),
            None,
        ))?);
    }
    assert_eq!(
        slot.as_mut().unwrap().live_mut(SUPERVISOR)?.leader.tid,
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
        table.live_mut(SUPERVISOR).unwrap().leader.tid,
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
    spawn_in(parent, image, None, run)
}

pub(crate) fn spawn_in(
    parent: i64,
    image: Image,
    group: Option<i64>,
    run: impl FnOnce(i64, Image) -> i32 + Send + 'static,
) -> Result<i64, Errno> {
    // Retain ownership until worker allocation succeeds. On failure
    // the table guard must drop before the captured resources do.
    let mut pending: Option<Runner> =
        Some(crate::mm::heap::try_box(move |pid| run(pid, image)).ok_or(ENOMEM)?);
    // The table guard keeps IF clear until both the TID and image are
    // published. A failed stack allocation consumes neither PID nor slot.
    let mut guard = TABLE.lock();
    let table = guard.as_mut().unwrap();
    let owner = table.live_mut(parent)?;
    let inherited = owner.name;
    let account = owner.account;
    // A group termination can race an in-flight fork before publication.
    let cancelled = owner.killed;
    let signals = owner.signals.inherited();
    let mask = owner.leader.mask;
    let job = jobs::inherit(table, parent, group)?;
    let pid = table.spawn(parent, || {
        let tid = thread::spawn(worker).map_err(|_| ENOMEM)?;
        thread::detach(tid).expect("new worker cannot have a joiner");
        let mut binding = Process::new(tid, pending.take());
        binding.name = inherited;
        binding.account = account;
        binding.killed = cancelled;
        binding.signals = signals;
        binding.leader.mask = mask;
        binding.job = job;
        Ok(binding)
    })?;
    if group == Some(0) {
        table.live_mut(pid).unwrap().job.pgid = pid;
    }
    Ok(pid)
}

// PID 1 has no parent. Its boot joiner collects the status and powers
// off, even when the exiting init had children. Never wait on PID 1.
pub(crate) fn run_init(
    image: Image,
    run: impl FnOnce(i64, Image) -> i32 + Send + 'static,
) -> Result<i32, Errno> {
    // Retain ownership until worker allocation succeeds. On failure
    // the table guard must drop before the captured resources do.
    let mut pending: Option<Runner> =
        Some(crate::mm::heap::try_box(move |pid| run(pid, image)).ok_or(ENOMEM)?);
    let tid = {
        let mut guard = TABLE.lock();
        let table = guard.as_mut().unwrap();
        table.start_init(|| {
            Ok(Process::new(
                thread::spawn(worker).map_err(|_| ENOMEM)?,
                pending.take(),
            ))
        })?;
        table.live_mut(INIT)?.leader.tid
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
        assert!(table.find_live_mut(|b| b.leader.tid == tid).is_none());
        assert_eq!(table.take_init_status(), None);
        drop(guard);
        ensure_supervisor()?;
        assert_idle();
        crate::report!("proc.init_reaped", "ok");
    }
    Ok(raw)
}

fn worker() {
    let (pid, run) = take_runner();
    let raw = run(pid);
    cpu::irq_save();
    if pid == INIT {
        let mut guard = TABLE.lock();
        let table = guard.as_mut().unwrap();
        let owner = table.finish_init(raw).unwrap();
        for survivor in table.survivors() {
            survivor.terminate();
        }
        drop(guard);
        assert_eq!(owner.leader.tid, thread::current_tid());
        thread::exit()
    }
    exit(pid, raw)
}

fn take_runner() -> (i64, Runner) {
    let tid = thread::current_tid();
    let mut guard = TABLE.lock();
    let (pid, binding) = guard
        .as_mut()
        .unwrap()
        .find_live_mut(|b| b.leader.tid == tid)
        .unwrap();
    (pid, binding.leader.pending.take().expect("first dispatch"))
}

fn exit(pid: i64, raw: i32) -> ! {
    assert!(!cpu::interrupts_enabled());
    let binding = TABLE.lock().as_mut().unwrap().exit(pid, raw).unwrap();
    if binding.job.sid == pid {
        for b in TABLE.lock().as_mut().unwrap().survivors() {
            if b.job.sid == pid {
                b.terminate();
            }
        }
    }
    assert_eq!(binding.leader.tid, thread::current_tid());
    assert!(binding.leader.pending.is_none());
    // Reparenting may also make an orphan immediately waitable by PID 1.
    POLL.notify();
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
    wait_inner(parent, target, false, deliver)
}

fn reserve_exit(parent: i64, target: i64) -> Result<Option<(i64, i32)>, Errno> {
    let mut guard = TABLE.lock();
    let table = guard.as_mut().unwrap();
    let Some(saved) = table.waitable(parent, target)? else {
        return Ok(None);
    };
    let owner = table.live_mut(parent)?;
    if owner.reaping {
        return Ok(None);
    }
    owner.reaping = true;
    Ok(Some(saved))
}

// Reserve only after a matching zombie exists. No reference or IRQ lock
// spans the fallible copy. A competing try_wait must never block.
pub(crate) fn wait_inner(
    parent: i64,
    target: i64,
    nonblocking: bool,
    deliver: impl FnOnce(i32) -> Result<(), Errno>,
) -> Result<Option<i64>, Errno> {
    assert!(cpu::interrupts_enabled());
    let was = cpu::irq_save();
    let result = loop {
        if killed(parent) {
            break Ok(None);
        }
        match reserve_exit(parent, target) {
            Ok(Some(saved)) => break Ok(Some(saved)),
            Err(error) => break Err(error),
            Ok(None) if nonblocking => {
                cpu::irq_restore(was);
                return Ok(Some(0));
            }
            Ok(None) if signals::interrupted(parent) => break Err(snake_user_abi::errno::EINTR),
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
    let delivered = deliver(raw);
    let mut guard = TABLE.lock();
    let table = guard.as_mut().unwrap();
    table.live_mut(parent)?.reaping = false;
    WAITERS.lock().wake_all();
    delivered?;
    if table.live_mut(parent)?.killed {
        return Ok(None);
    }
    let reaped = table.try_wait(parent, child, |_, status| {
        assert_eq!(status, raw);
        Ok(())
    })?;
    Ok(Some(reaped.expect("reserved zombie disappeared")))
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
