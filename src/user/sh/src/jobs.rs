//! Job slots own all direct children until their final status is collected.
use super::{messages, say, Shell};
use snake_user_libc::{
    errno::{EINVAL, ESRCH},
    status::*,
    types::*,
    *,
};

#[derive(Default)]
pub(super) struct Job {
    pids: [i64; 8],
    used: usize,
    group: i64,
    stopped: bool,
    success: bool,
    interrupted: bool,
    name: [u8; 32],
}

impl Job {
    pub(super) fn new(name: &[u8]) -> Self {
        let mut job = Self::default();
        let n = name.len().min(job.name.len());
        job.name[..n].copy_from_slice(&name[..n]);
        job
    }

    pub(super) fn add(&mut self, pid: i64) {
        if self.used == 0 {
            self.group = pid;
        }
        self.pids[self.used] = pid;
        self.used += 1;
    }

    pub(super) fn group(&self) -> i64 {
        self.group
    }

    pub(super) fn abort(&self) {
        for &pid in &self.pids[..self.used] {
            if pid != 0 {
                let _ = kill(pid);
                let _ = wait(pid, None);
            }
        }
    }

    fn show(&self, i: usize, state: &[u8]) {
        // Send a single record so a concurrent pipeline cannot split the label.
        let mut line = [0; 64];
        line[..4].copy_from_slice(&[b'[', b'1' + i as u8, b']', b' ']);
        line[4..4 + state.len()].copy_from_slice(state);
        let mut n = 4 + state.len();
        line[n] = b' ';
        n += 1;
        for &c in &self.name {
            if c == 0 {
                break;
            }
            line[n] = if c.is_ascii_graphic() { c } else { b'?' };
            n += 1;
        }
        line[n] = b'\n';
        say(&line[..=n]);
    }

    fn list(&self, i: usize) {
        self.show(i, if self.stopped { b"stopped" } else { b"running" });
    }

    fn done(&mut self, locale: snake_user_liblocale::Locale) -> Result<bool, Errno> {
        let mut active = false;
        self.stopped = false;
        for (i, pid) in self.pids[..self.used].iter_mut().enumerate() {
            if *pid == 0 {
                continue;
            }
            let mut raw = 0;
            if try_wait(*pid, &mut raw)? == 0 {
                active = true;
                continue;
            }
            if raw == STOPPED {
                self.stopped = true;
                continue;
            }
            *pid = 0;
            if is_faulted(raw) {
                say(locale.get(messages::FAULT));
            }
            if i + 1 == self.used {
                self.success = exit_code(raw) == Some(0);
            }
            self.interrupted |= is_killed(raw);
        }
        self.stopped &= !active;
        Ok(!active && !self.stopped)
    }
}

pub(super) fn refresh(sh: &mut Shell) -> Result<(), Errno> {
    for slot in &mut sh.jobs {
        if let Some(job) = slot {
            if job.done(sh.locale)? {
                *slot = None;
            }
        }
    }
    Ok(())
}

pub(super) fn start(
    sh: &mut Shell,
    i: usize,
    mut job: Job,
    background: bool,
) -> Result<bool, Errno> {
    let result = (|| {
        if !background {
            tcsetpgrp(job.group)?;
        }
        signal(-job.group, SIGCONT)?;
        job.stopped = false;
        if background {
            return Ok(false);
        }
        let mut input = [PollFd {
            fd: 0,
            events: POLLCHILD,
            revents: 0,
        }];
        loop {
            refresh(sh)?;
            if job.done(sh.locale)? {
                return Ok(true);
            }
            if job.stopped {
                return Ok(false);
            }
            // Pump the keyboard even when every stage is sleeping. Never
            // consume the foreground program's input or spin on typeahead.
            poll(&mut input, -1)?;
        }
    })();
    if !background {
        tcsetpgrp(getpgid()?)?;
    }
    match result {
        Ok(true) => {
            if job.interrupted {
                say(sh.locale.get(messages::INTERRUPTED));
            }
            Ok(job.success && !job.interrupted)
        }
        Ok(false) => {
            job.list(i);
            sh.jobs[i] = Some(job);
            Ok(background)
        }
        Err(e) => {
            job.abort();
            Err(e)
        }
    }
}

fn number(arg: &[u8]) -> Result<i64, Errno> {
    core::str::from_utf8(arg)
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|n| *n > 0)
        .ok_or(EINVAL)
}

pub(super) fn builtin(sh: &mut Shell, cmd: &[u8], arg: Option<&[u8]>) -> Result<bool, Errno> {
    if cmd == b"jobs" {
        if arg.is_some() {
            return Err(EINVAL);
        }
        for (i, slot) in sh.jobs.iter().enumerate() {
            if let Some(job) = slot {
                job.list(i);
            }
        }
        return Ok(true);
    }
    if cmd == b"kill" {
        let target = arg.ok_or(EINVAL)?;
        if !target.starts_with(b"%") {
            signal(number(target)?, SIGTERM)?;
            return Ok(true);
        }
    }
    let i = match arg {
        None => sh.jobs.iter().rposition(Option::is_some).ok_or(ESRCH)?,
        Some(a) => number(a.strip_prefix(b"%").ok_or(EINVAL)?)? as usize - 1,
    };
    let slot = sh.jobs.get_mut(i).ok_or(ESRCH)?;
    if cmd == b"kill" {
        signal(-slot.as_ref().ok_or(ESRCH)?.group, SIGTERM)?;
        return Ok(true);
    }
    let job = slot.take().ok_or(ESRCH)?;
    if cmd == b"fg" {
        job.show(i, b"foreground");
    }
    start(sh, i, job, cmd == b"bg")
}
