//! Single-owner process registry. The boot supervisor is not a user process.
//! A zombie retains its slot but no longer owns execution resources.
use alloc::vec::Vec;
use snake_user_abi::{
    errno::{ECHILD, EINVAL, ENOMEM, EPERM, ESRCH},
    layout::MAX_PROCS,
    status, Errno,
};

enum State<T> {
    Live(T),
    Zombie(i32),
    InitExited(Option<i32>),
}

struct Entry<T> {
    pid: i64,
    parent: i64,
    state: State<T>,
}

pub struct ProcessTable<T> {
    entries: Vec<Entry<T>>,
    last_pid: i64,
    supervisor: Option<T>,
}

impl<T> ProcessTable<T> {
    /// Borrow process metadata without exposing the internal supervisor or
    /// already consumed exit markers. A missing binding denotes a zombie.
    pub fn processes(&self) -> impl Iterator<Item = (i64, i64, Option<&T>)> {
        self.entries.iter().filter_map(|e| {
            let live = match &e.state {
                State::Live(binding) => Some(binding),
                State::Zombie(_) | State::InitExited(Some(_)) => None,
                State::InitExited(None) => return None,
            };
            Some((e.pid, e.parent, live))
        })
    }

    /// Count live processes and pending statuses. After join, PID 1 keeps
    /// only a terminal marker to prevent restarting init.
    pub fn unreaped(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| !matches!(e.state, State::InitExited(None)))
            .count()
    }

    pub fn new(init: T) -> Result<Self, Errno> {
        let mut table = Self::empty()?;
        table.start_init(|| Ok(init))?;
        Ok(table)
    }

    fn empty() -> Result<Self, Errno> {
        let mut entries = Vec::new();
        entries.try_reserve_exact(MAX_PROCS).map_err(|_| ENOMEM)?;
        Ok(Self {
            entries,
            last_pid: 1,
            supervisor: None,
        })
    }

    /// Zero is an internal parent handle, never a PID or a wait target.
    pub fn supervised(owner: T) -> Result<Self, Errno> {
        let mut table = Self::empty()?;
        table.supervisor = Some(owner);
        Ok(table)
    }

    pub fn start_init(&mut self, prepare: impl FnOnce() -> Result<T, Errno>) -> Result<(), Errno> {
        if !self.entries.is_empty() {
            return Err(EPERM);
        }
        let init = prepare()?;
        self.entries.push(Entry {
            pid: 1,
            parent: 0,
            state: State::Live(init),
        });
        Ok(())
    }

    /// Terminal even after the boot joiner consumes the status.
    pub fn finish_init(&mut self, raw: i32) -> Result<T, Errno> {
        if matches!(status::decode(raw), status::ExitStatus::Other(_)) {
            return Err(EINVAL);
        }
        let index = self.live_index(1)?;
        let State::Live(owner) =
            core::mem::replace(&mut self.entries[index].state, State::InitExited(Some(raw)))
        else {
            unreachable!()
        };
        for e in &mut self.entries {
            if e.parent == 1 {
                e.parent = 0;
            }
        }
        Ok(owner)
    }

    pub fn take_init_status(&mut self) -> Option<i32> {
        self.entries
            .iter_mut()
            .find_map(|entry| match &mut entry.state {
                State::InitExited(raw) => raw.take(),
                _ => None,
            })
    }

    fn check_parent(&self, pid: i64) -> Result<(), Errno> {
        if pid == 0 && self.supervisor.is_some() {
            return Ok(());
        }
        self.live_index(pid).map(|_| ())
    }

    fn live_index(&self, pid: i64) -> Result<usize, Errno> {
        self.entries
            .iter()
            .position(|e| e.pid == pid && matches!(e.state, State::Live(_)))
            .ok_or(ESRCH)
    }

    /// Borrow execution resources only while the process is alive.
    pub fn live_mut(&mut self, pid: i64) -> Result<&mut T, Errno> {
        if pid == 0 {
            return self.supervisor.as_mut().ok_or(ESRCH);
        }
        let index = self.live_index(pid)?;
        let State::Live(resources) = &mut self.entries[index].state else {
            unreachable!()
        };
        Ok(resources)
    }

    /// A zombie accepts kill without changing the status owed to its parent.
    pub fn kill_target(&mut self, pid: i64) -> Result<Option<&mut T>, Errno> {
        match pid {
            ..=0 => return Err(EINVAL),
            1 => return Err(EPERM),
            _ => {}
        }
        let entry = self
            .entries
            .iter_mut()
            .find(|e| e.pid == pid)
            .ok_or(ESRCH)?;
        match &mut entry.state {
            State::Live(resources) => Ok(Some(resources)),
            State::Zombie(_) => Ok(None),
            State::InitExited(_) => unreachable!(),
        }
    }

    /// Visit every surviving user worker after init retires, including
    /// descendants whose immediate parent has not yet exited.
    pub fn survivors(&mut self) -> impl Iterator<Item = &mut T> {
        self.entries
            .iter_mut()
            .filter_map(|entry| match &mut entry.state {
                State::Live(resources) if entry.pid != 1 => Some(resources),
                _ => None,
            })
    }

    /// Find the live process bound to a scheduler resource. Zombies have
    /// already relinquished their thread and must never match a reused TID.
    pub fn find_live_mut(&mut self, matches: impl Fn(&T) -> bool) -> Option<(i64, &mut T)> {
        self.entries
            .iter_mut()
            .find_map(|entry| match &mut entry.state {
                State::Live(resource) if matches(resource) => Some((entry.pid, resource)),
                _ => None,
            })
    }

    /// Publish only after all child resources have been prepared.
    pub fn spawn(
        &mut self,
        parent: i64,
        prepare: impl FnOnce() -> Result<T, Errno>,
    ) -> Result<i64, Errno> {
        self.check_parent(parent)?;
        if self
            .entries
            .iter()
            .any(|e| matches!(e.state, State::InitExited(_)))
        {
            return Err(EPERM);
        }
        if self.entries.len() >= MAX_PROCS {
            return Err(ENOMEM);
        }
        let pid = self.last_pid.checked_add(1).ok_or(ENOMEM)?;
        let child = prepare()?;
        self.entries.push(Entry {
            pid,
            parent,
            state: State::Live(child),
        });
        self.last_pid = pid;
        Ok(pid)
    }

    /// Caller handles init shutdown separately and defers dropping the returned
    /// resources until execution has switched away from this process.
    pub fn exit(&mut self, pid: i64, raw: i32) -> Result<T, Errno> {
        if pid == 1 {
            return Err(EPERM);
        }
        if matches!(status::decode(raw), status::ExitStatus::Other(_)) {
            return Err(EINVAL);
        }
        let index = self.live_index(pid)?;
        let State::Live(resources) =
            core::mem::replace(&mut self.entries[index].state, State::Zombie(raw))
        else {
            unreachable!()
        };
        let adopter = if self.live_index(1).is_ok() { 1 } else { 0 };
        for e in &mut self.entries {
            if e.parent == pid {
                e.parent = adopter;
            }
        }
        Ok(resources)
    }

    /// None means the scheduler must block and retry. A failed copyout
    /// leaves the zombie available for a subsequent call.
    pub fn try_wait(
        &mut self,
        parent: i64,
        target: i64,
        copyout: impl FnOnce(&mut T, i32) -> Result<(), Errno>,
    ) -> Result<Option<i64>, Errno> {
        let Some((index, raw)) = self.wait_index(parent, target)? else {
            return Ok(None);
        };
        copyout(self.live_mut(parent)?, raw)?;
        Ok(Some(self.entries.swap_remove(index).pid))
    }

    /// Snapshot only stable values. The scheduler can release its lock for
    /// copyout, then commit by exact PID (never by a stale vector index).
    /// Requires a single reaper per parent and non-reused PIDs.
    pub fn waitable(&self, parent: i64, target: i64) -> Result<Option<(i64, i32)>, Errno> {
        Ok(self
            .wait_index(parent, target)?
            .map(|(index, raw)| (self.entries[index].pid, raw)))
    }

    fn wait_index(&self, parent: i64, target: i64) -> Result<Option<(usize, i32)>, Errno> {
        if target == 0 || target < -1 {
            return Err(EINVAL);
        }
        self.check_parent(parent)?;
        let mut pending = false;
        for (index, e) in self.entries.iter().enumerate() {
            if e.pid == 1 || e.parent != parent || (target != -1 && e.pid != target) {
                continue;
            }
            if let State::Zombie(raw) = e.state {
                return Ok(Some((index, raw)));
            }
            pending = true;
        }
        if pending {
            Ok(None)
        } else {
            Err(ECHILD)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snake_user_abi::errno::EFAULT;

    #[test]
    fn kill_distinguishes_zombies_and_reaped_pids() {
        let mut table = ProcessTable::supervised(0).unwrap();
        for pid in [i64::MIN, -1, 0] {
            assert_eq!(table.kill_target(pid), Err(EINVAL));
        }
        assert_eq!(table.kill_target(1), Err(EPERM));
        assert_eq!(table.kill_target(i64::MAX), Err(ESRCH));
        let pid = table.spawn(0, || Ok(10)).unwrap();
        assert_eq!(table.kill_target(pid).unwrap().copied(), Some(10));
        table.exit(pid, status::exited(42)).unwrap();
        assert_eq!(table.kill_target(pid), Ok(None));
        assert_eq!(
            table.try_wait(0, pid, |_, raw| {
                assert_eq!(raw, status::exited(42));
                Ok(())
            }),
            Ok(Some(pid))
        );
        assert_eq!(table.kill_target(pid), Err(ESRCH));
    }

    #[test]
    fn shutdown_includes_descendants_and_preserves_existing_zombies() {
        let mut t = ProcessTable::supervised(0).unwrap();
        t.start_init(|| Ok(1)).unwrap();
        let p = t.spawn(1, || Ok(2)).unwrap();
        let grandchild = t.spawn(p, || Ok(3)).unwrap();
        let sibling = t.spawn(1, || Ok(4)).unwrap();
        t.exit(sibling, status::exited(7)).unwrap();
        t.finish_init(status::faulted(14)).unwrap();
        assert_eq!(t.survivors().map(|v| *v).collect::<Vec<_>>(), [2, 3]);
        assert_eq!(t.spawn(p, || panic!()), Err(EPERM));
        t.exit(grandchild, status::killed()).unwrap();
        t.exit(p, status::killed()).unwrap();
        for (id, raw) in [
            (grandchild, status::killed()),
            (p, status::killed()),
            (sibling, status::exited(7)),
        ] {
            assert_eq!(t.waitable(0, id), Ok(Some((id, raw))));
            t.try_wait(0, id, |_, _| Ok(())).unwrap();
        }
        assert_eq!(t.waitable(0, -1), Err(ECHILD));
    }

    #[test]
    fn init_is_terminal_before_join_and_status_is_consumed_once() {
        for raw in [status::exited(0), status::faulted(6)] {
            let mut t = ProcessTable::supervised(10).unwrap();
            assert_eq!(t.live_mut(1), Err(ESRCH));
            assert_eq!(t.start_init(|| Err(ENOMEM)), Err(ENOMEM));
            t.start_init(|| Ok(20)).unwrap();
            let child = t.spawn(1, || Ok(30)).unwrap();
            assert_eq!(t.finish_init(raw), Ok(20));
            assert!(t.find_live_mut(|tid| *tid == 20).is_none());
            assert_eq!(t.live_mut(1), Err(ESRCH));
            assert_eq!(*t.live_mut(0).unwrap(), 10);
            assert_eq!(t.unreaped(), 2);
            assert_eq!(t.take_init_status(), Some(raw));
            assert_eq!(t.unreaped(), 1);
            assert_eq!(t.take_init_status(), None);
            assert_eq!(t.start_init(|| panic!()), Err(EPERM));
            assert_eq!(t.spawn(1, || panic!()), Err(ESRCH));
            t.exit(child, status::exited(1)).unwrap();
            assert_eq!(t.waitable(0, -1), Ok(Some((child, status::exited(1)))));
            assert_eq!(t.unreaped(), 1);
            t.try_wait(0, child, |_, _| Ok(())).unwrap();
            assert_eq!(t.unreaped(), 0);
        }
    }

    #[test]
    fn snapshot_survives_another_parents_reap() {
        let mut t = ProcessTable::new(()).unwrap();
        let other = t.spawn(1, || Ok(())).unwrap();
        let sibling = t.spawn(other, || Ok(())).unwrap();
        let child = t.spawn(1, || Ok(())).unwrap();
        assert_eq!(t.waitable(1, -1), Ok(None));
        t.exit(sibling, status::exited(2)).unwrap();
        t.exit(child, status::exited(7)).unwrap();
        let saved = t.waitable(1, -1).unwrap().unwrap();
        assert_eq!(saved, (child, status::exited(7)));
        // swap_remove moves child into sibling's former slot.
        assert_eq!(t.try_wait(other, sibling, |_, _| Ok(())), Ok(Some(sibling)));
        assert_eq!(t.waitable(1, child), Ok(Some(saved)));
        assert_eq!(
            t.try_wait(1, saved.0, |_, raw| {
                assert_eq!(saved.1, raw);
                Ok(())
            }),
            Ok(Some(child))
        );
        assert_eq!(t.waitable(1, child), Err(ECHILD));
    }

    #[test]
    fn binding_ends_at_exit_before_wait() {
        let mut table = ProcessTable::new(10).unwrap();
        let pid = table.spawn(1, || Ok(20)).unwrap();
        assert_eq!(table.find_live_mut(|tid| *tid == 20).unwrap().0, pid);
        assert_eq!(table.exit(pid, status::exited(0)), Ok(20));
        assert!(table.find_live_mut(|tid| *tid == 20).is_none());
        assert_eq!(table.try_wait(1, pid, |_, _| Ok(())), Ok(Some(pid)));
    }

    #[test]
    fn process_listing_tracks_exit_and_reap() {
        let mut t = ProcessTable::new(10).unwrap();
        let pid = t.spawn(1, || Ok(20)).unwrap();
        assert_eq!(t.processes().nth(1), Some((pid, 1, Some(&20))));
        t.exit(pid, status::exited(0)).unwrap();
        assert_eq!(t.processes().nth(1), Some((pid, 1, None)));
        t.try_wait(1, pid, |_, _| Ok(())).unwrap();
        assert_eq!(t.processes().count(), 1);
        t.finish_init(status::exited(0)).unwrap();
        assert_eq!(t.processes().next(), Some((1, 0, None)));
        t.take_init_status();
        assert_eq!(t.processes().count(), 0);
    }

    #[test]
    fn publication_and_pid_exhaustion() {
        let mut t = ProcessTable::new(()).unwrap();
        assert_eq!(t.spawn(2, || panic!()), Err(ESRCH));
        assert_eq!(t.spawn(1, || Err(ENOMEM)), Err(ENOMEM));
        assert_eq!(t.spawn(1, || Ok(())), Ok(2));
        t.last_pid = i64::MAX - 1;
        assert_eq!(t.spawn(1, || Ok(())), Ok(i64::MAX));
        assert_eq!(t.spawn(1, || panic!()), Err(ENOMEM));
    }

    #[test]
    fn zombies_count_against_capacity() {
        let mut t = ProcessTable::new(()).unwrap();
        for _ in 1..MAX_PROCS {
            t.spawn(1, || Ok(())).unwrap();
        }
        t.exit(2, status::killed()).unwrap();
        assert_eq!(t.spawn(1, || panic!()), Err(ENOMEM));
        assert_eq!(t.try_wait(1, -1, |_, _| Ok(())), Ok(Some(2)));
        assert_eq!(t.spawn(1, || Ok(())), Ok(MAX_PROCS as i64 + 1));
    }

    #[test]
    fn wait_writes_to_parent_before_reaping() {
        let mut t = ProcessTable::new(0).unwrap();
        let pid = t.spawn(1, || Ok(7)).unwrap();
        assert_eq!(*t.live_mut(pid).unwrap(), 7);
        t.exit(pid, status::exited(12)).unwrap();
        assert_eq!(t.live_mut(pid), Err(ESRCH));
        assert_eq!(
            t.try_wait(1, pid, |parent, raw| {
                *parent = raw;
                Ok(())
            }),
            Ok(Some(pid))
        );
        assert_eq!(*t.live_mut(1).unwrap(), status::exited(12));
    }

    #[test]
    fn reparent_live_and_zombie() {
        let mut t = ProcessTable::new(0).unwrap();
        let p = t.spawn(1, || Ok(42)).unwrap();
        let a = t.spawn(p, || Ok(1)).unwrap();
        let b = t.spawn(p, || Ok(2)).unwrap();
        assert_eq!(t.exit(1, 0), Err(EPERM));
        assert_eq!(t.exit(p, 0x300), Err(EINVAL));
        assert_eq!(t.try_wait(1, 0, |_, _| panic!()), Err(EINVAL));
        assert_eq!(t.try_wait(1, a, |_, _| panic!()), Err(ECHILD));
        assert_eq!(t.try_wait(p, -1, |_, _| panic!()), Ok(None));
        t.exit(b, status::faulted(14)).unwrap();
        assert_eq!(t.exit(p, 0), Ok(42));
        assert_eq!(t.spawn(p, || panic!()), Err(ESRCH));
        assert_eq!(t.try_wait(1, a, |_, _| panic!()), Ok(None));
        assert_eq!(t.try_wait(1, b, |_, _| Err(EFAULT)), Err(EFAULT));
        assert_eq!(
            t.try_wait(1, b, |_, s| {
                assert_eq!(s, status::faulted(14));
                Ok(())
            }),
            Ok(Some(b))
        );
        assert_eq!(t.try_wait(1, b, |_, _| panic!()), Err(ECHILD));
    }
}
