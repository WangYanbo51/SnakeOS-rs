//! IRQ-safe interior mutability shared by low-level kernel state.
//!
//! `IrqLock<T>` is the single "critical section + flag" cell used by `arch`,
//! `mm`, `input` and `ui`: `lock()` disables interrupts (`cpu::irq_save`),
//! marks the cell busy and returns a guard that restores the previous
//! interrupt state on drop. `try_lock()` is the non-spinning variant for
//! cells whose owner reports "busy" to the caller (`gfx::with_gfx`,
//! `heap::with_phys`).
//!
//! Single-core contract: with interrupts disabled no other context can enter
//! the critical section, so the flag is never legitimately contended and a
//! recursive `lock()` from the context that already holds the cell would spin
//! forever (a bug). Task-layer locks with misuse detection (`SpinLock`,
//! `Mutex`) live in `task::sync` and are built on top of this primitive;
//! `IrqLock` itself does not track scheduler lock depth because `arch` must
//! not depend on `task`.

use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::cpu;

pub struct IrqLock<T> {
    locked: AtomicBool,
    value: UnsafeCell<T>,
}

// SAFETY: the value is only reachable through a guard that holds IF=0 and the
// lock flag.
unsafe impl<T: Send> Sync for IrqLock<T> {}

impl<T> IrqLock<T> {
    pub const fn new(value: T) -> Self {
        Self {
            locked: AtomicBool::new(false),
            value: UnsafeCell::new(value),
        }
    }

    /// Acquire the cell with interrupts disabled, spinning while it is held.
    /// Must not be called recursively from the context that already holds it.
    pub fn lock(&self) -> IrqLockGuard<'_, T> {
        let was_enabled = cpu::irq_save();
        while self.locked.swap(true, Ordering::Acquire) {
            core::hint::spin_loop();
        }
        IrqLockGuard {
            lock: self,
            was_enabled,
            _local: core::marker::PhantomData,
        }
    }

    /// Acquire the cell without spinning: `None` when another context already
    /// holds it (interrupts are restored before returning).
    pub fn try_lock(&self) -> Option<IrqLockGuard<'_, T>> {
        let was_enabled = cpu::irq_save();
        if self.locked.swap(true, Ordering::Acquire) {
            cpu::irq_restore(was_enabled);
            return None;
        }
        Some(IrqLockGuard {
            lock: self,
            was_enabled,
            _local: core::marker::PhantomData,
        })
    }

    #[cfg(feature = "selftest")]
    pub fn is_locked(&self) -> bool {
        self.locked.load(Ordering::Relaxed)
    }

    /// Acquire the lock flag with interrupts already disabled and return a raw
    /// pointer to the value. Intended for single-core critical sections that
    /// span a context switch (`task::thread` scheduler): no guard can stay on
    /// the stack across the switch, so the caller releases the flag with
    /// `release_irq_off` before switching and reclaims it on resume.
    ///
    /// SAFETY: the caller must hold IF=0 and must pair every call with
    /// `release_irq_off`; no `&mut` to the value may be alive across a switch.
    pub unsafe fn lock_irq_off(&self) -> *mut T {
        while self.locked.swap(true, Ordering::Acquire) {
            core::hint::spin_loop();
        }
        self.value.get()
    }

    /// Release a lock acquired with `lock_irq_off`, leaving interrupts
    /// disabled.
    ///
    /// SAFETY: the caller must own the lock flag and hold IF=0.
    pub unsafe fn release_irq_off(&self) {
        self.locked.store(false, Ordering::Release);
    }
}

pub struct IrqLockGuard<'a, T> {
    lock: &'a IrqLock<T>,
    was_enabled: bool,
    // Drop must restore IF in the acquiring context.
    _local: core::marker::PhantomData<*mut ()>,
}

impl<T> Deref for IrqLockGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: lock flag held with IF=0.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T> DerefMut for IrqLockGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: lock flag held with IF=0.
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T> Drop for IrqLockGuard<'_, T> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        cpu::irq_restore(self.was_enabled);
    }
}
