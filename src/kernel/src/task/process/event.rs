//! Snapshot before testing readiness, subscribe only if the generation
//! still matches. On one CPU IF=0 closes the subscribe-to-sleep gap.
use super::{cpu, killed, signals, suspend_point, thread, time, Errno, IrqLock, TABLE};
use snake_user_abi::errno::EINTR;

pub(crate) struct Event {
    state: IrqLock<(u64, thread::WaitQueue)>,
}

/// Multiplexed poll uses one queue because each TCB has one wait link.
/// Direct pipe transfers have separate queues and avoid unrelated wakeups.
pub(crate) static POLL: Event = Event::new();

impl Event {
    pub(crate) const fn new() -> Self {
        Self {
            state: IrqLock::new((0, thread::WaitQueue::new())),
        }
    }
    pub(crate) fn snapshot(&self) -> u64 {
        self.state.lock().0
    }
    pub(crate) fn notify(&self) {
        let mut state = self.state.lock();
        state.0 = state.0.wrapping_add(1);
        state.1.wake_all();
    }
    pub(crate) fn wait(&self, pid: i64, seen: u64, ms: Option<u64>) -> Result<(), Errno> {
        let was = cpu::irq_save();
        let deadline = ms
            .map(|n| time::ticks().saturating_add((n.min(600_000) * time::TICK_HZ).div_ceil(1000)));
        suspend_point(pid);
        if !killed(pid) && !signals::interrupted(pid) && self.snapshot() == seen {
            TABLE
                .lock()
                .as_mut()
                .unwrap()
                .live_mut(pid)
                .unwrap()
                .interruptible = true;
            self.state.lock().1.push_current();
            if let Some(tick) = deadline {
                thread::block_until_or_wake(tick);
            } else {
                thread::block_current();
            }
            self.state.lock().1.remove_current();
            TABLE
                .lock()
                .as_mut()
                .unwrap()
                .live_mut(pid)
                .unwrap()
                .interruptible = false;
            suspend_point(pid);
        }
        let interrupted = signals::interrupted(pid);
        cpu::irq_restore(was);
        if interrupted {
            Err(EINTR)
        } else {
            Ok(())
        }
    }
}
