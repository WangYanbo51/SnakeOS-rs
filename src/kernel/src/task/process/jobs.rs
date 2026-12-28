//! Process groups are scoped to one controlling terminal. The session
//! leader owns the foreground selection. No table guard spans a switch.
use super::{cpu, killed, park, wait_inner, Errno, Process, ProcessTable, INIT, TABLE};
use snake_user_abi::{
    errno::{EINVAL, EPERM, ESRCH},
    status::*,
};

#[derive(Default, Clone, Copy)]
pub(super) struct Job {
    pub(super) sid: i64,
    pub(super) pgid: i64,
    terminal: usize,
    foreground: i64,
    pub(super) stopped: bool,
    reported: bool,
}

type Table = ProcessTable<Process>;

pub(crate) fn setsid(pid: i64, terminal: usize) -> Result<i64, Errno> {
    let mut guard = TABLE.lock();
    let table = guard.as_mut().unwrap();
    if pid <= INIT
        || table.live_mut(pid)?.job.sid != 0
        || table
            .processes()
            .any(|(id, _, b)| b.is_some_and(|b| b.job.sid == id && b.job.terminal == terminal))
    {
        return Err(EPERM);
    }
    table.live_mut(pid)?.job = Job {
        sid: pid,
        pgid: pid,
        terminal,
        foreground: pid,
        stopped: false,
        reported: false,
    };
    Ok(pid)
}

pub(crate) fn getpgid(pid: i64) -> i64 {
    TABLE
        .lock()
        .as_mut()
        .unwrap()
        .live_mut(pid)
        .unwrap()
        .job
        .pgid
}

fn group_exists(table: &Table, sid: i64, group: i64) -> bool {
    table
        .processes()
        .any(|(_, _, b)| b.is_some_and(|b| b.job.sid == sid && b.job.pgid == group && !b.killed))
}

pub(super) fn inherit(table: &mut Table, parent: i64, group: Option<i64>) -> Result<Job, Errno> {
    let mut job = table.live_mut(parent)?.job;
    job.foreground = 0;
    job.reported = false;
    job.stopped |= group.is_some();
    if let Some(group) = group {
        if group < 0 {
            return Err(EINVAL);
        }
        if parent <= INIT || parent != job.sid || group == parent {
            return Err(EPERM);
        }
        if group != 0 && !group_exists(table, parent, group) {
            return Err(ESRCH);
        }
        job.pgid = group;
    }
    Ok(job)
}

pub(crate) fn foreground(pid: i64, group: i64) -> Result<i64, Errno> {
    if group <= 0 {
        return Err(EINVAL);
    }
    let mut guard = TABLE.lock();
    let table = guard.as_mut().unwrap();
    if table.live_mut(pid)?.job.sid != pid {
        return Err(EPERM);
    }
    if !group_exists(table, pid, group) {
        return Err(ESRCH);
    }
    table.live_mut(pid)?.job.foreground = group;
    Ok(0)
}

impl Job {
    pub(super) fn set_stopped(&mut self, value: bool) {
        if self.stopped != value {
            self.stopped = value;
            self.reported = false;
            super::POLL.notify();
        }
    }
}

pub(crate) fn child_ready(pid: i64) -> bool {
    TABLE
        .lock()
        .as_ref()
        .unwrap()
        .processes()
        .any(|(_, parent, b)| {
            parent == pid && b.is_none_or(|b| b.job.stopped && !b.job.reported && !b.killed)
        })
}

// Legacy kill also accepts self, the supervisor and PID 1 as callers.
// A job can never target its controller or a sibling process group.
fn permitted(pid: i64, from: Job, target: i64, to: Job) -> bool {
    from.sid == to.sid && target != from.sid && (pid == from.sid || from.pgid == to.pgid)
}

pub(crate) fn kill(pid: i64, target: i64) -> Result<i64, Errno> {
    let mut guard = TABLE.lock();
    let table = guard.as_mut().unwrap();
    let caller = table.live_mut(pid)?;
    let from = caller.job;
    let account = caller.account;
    if let Some(b) = table.kill_target(target)? {
        if !account.can_signal(b.account)
            || (pid > INIT && pid != target && !permitted(pid, from, target, b.job))
        {
            return Err(EPERM);
        }
        deliver(b, SIGKILL);
    }
    Ok(0)
}

fn deliver(b: &mut Process, sig: i32) {
    if super::signals::post(b, sig) {
        return;
    }
    match sig {
        SIGCONT | SIGSTOP | SIGTSTP => {
            b.job.set_stopped(sig != SIGCONT);
            b.leader.wake_if_interruptible();
        }
        _ => b.terminate(),
    }
}

fn group_signal(table: &mut Table, sid: i64, group: i64, sig: i32) -> bool {
    let mut found = false;
    for b in table.survivors() {
        if b.job.sid == sid && b.job.pgid == group {
            deliver(b, sig);
            found = true;
        }
    }
    found
}

pub(crate) fn signal(pid: i64, target: i64, sig: i32) -> Result<i64, Errno> {
    if target == 0
        || target == i64::MIN
        || !matches!(
            sig,
            SIGINT | SIGKILL | SIGTERM | SIGCONT | SIGSTOP | SIGTSTP
        )
    {
        return Err(EINVAL);
    }
    let mut guard = TABLE.lock();
    let table = guard.as_mut().unwrap();
    let caller = table.live_mut(pid)?;
    let from = caller.job;
    let account = caller.account;
    if from.sid != pid || target.abs() == pid {
        return Err(EPERM);
    }
    if target > 0 {
        let b = table.live_mut(target)?;
        if !account.can_signal(b.account)
            || !permitted(pid, from, target, b.job)
            || b.job.pgid == pid
        {
            return Err(EPERM);
        }
        deliver(b, sig);
    } else if table.processes().any(|(_, _, member)| {
        member.is_some_and(|b| {
            b.job.sid == pid && b.job.pgid == -target && !account.can_signal(b.account)
        })
    }) {
        return Err(EPERM);
    } else if !group_signal(table, pid, -target, sig) {
        return Err(ESRCH);
    }
    Ok(0)
}

pub(crate) fn terminal_signal(terminal: usize, byte: u8) -> bool {
    let mut guard = TABLE.lock();
    let Some(table) = guard.as_mut() else {
        return false;
    };
    let owner = table.processes().find_map(|(pid, _, b)| {
        let job = b?.job;
        (job.sid == pid && job.terminal == terminal && job.foreground != pid)
            .then_some((pid, job.foreground))
    });
    owner.is_some_and(|(sid, group)| {
        group_signal(table, sid, group, if byte == 3 { SIGINT } else { SIGTSTP })
    })
}

pub(crate) fn suspend_point(pid: i64) {
    debug_assert!(!cpu::interrupts_enabled());
    while TABLE
        .lock()
        .as_mut()
        .unwrap()
        .live_mut(pid)
        .is_ok_and(|b| b.job.stopped && !b.killed)
    {
        park(pid, None);
    }
}

pub(crate) fn foreground_reader(pid: i64) -> bool {
    let mut guard = TABLE.lock();
    let table = guard.as_mut().unwrap();
    let job = table.live_mut(pid).unwrap().job;
    job.sid == 0
        || table
            .live_mut(job.sid)
            .is_ok_and(|b| b.job.foreground == job.pgid)
}

// A background read stops the entire pipeline. Recheck after CONT, since
// resuming in the background does not grant the terminal.
pub(crate) fn allow_input(pid: i64) -> bool {
    let was = cpu::irq_save();
    loop {
        {
            let mut guard = TABLE.lock();
            let table = guard.as_mut().unwrap();
            let job = table.live_mut(pid).unwrap().job;
            if job.sid == 0
                || table
                    .live_mut(job.sid)
                    .is_ok_and(|b| b.job.foreground == job.pgid)
            {
                break;
            }
            if table.live_mut(pid).unwrap().killed {
                break;
            }
            // Only the controller can restore the foreground. Stopping
            // its own group would leave no process able to do that.
            if job.pgid == job.sid {
                drop(guard);
                cpu::irq_restore(was);
                return false;
            }
            group_signal(table, job.sid, job.pgid, SIGSTOP);
        }
        suspend_point(pid);
    }
    cpu::irq_restore(was);
    !killed(pid)
}

pub(crate) fn try_wait(
    parent: i64,
    target: i64,
    copy: impl FnOnce(i32) -> Result<(), Errno>,
) -> Result<Option<i64>, Errno> {
    if target <= 0 {
        return Err(EINVAL);
    }
    let stopped = {
        let mut guard = TABLE.lock();
        let table = guard.as_mut().unwrap();
        if table.waitable(parent, target)?.is_some() {
            None
        } else {
            let b = table.live_mut(target)?;
            Some(b.job.stopped && !b.killed)
        }
    };
    match stopped {
        None => wait_inner(parent, target, true, copy),
        Some(false) => Ok(Some(0)),
        Some(true) => {
            copy(STOPPED)?;
            if let Ok(child) = TABLE.lock().as_mut().unwrap().live_mut(target) {
                child.job.reported = true;
            }
            Ok(Some(target))
        }
    }
}
