//! Stable, refcounted page identities. A shared anonymous mapping reserves
//! identities, not RAM. A fork copies the identities even for absent PTEs.
use super::with_phys;
use crate::arch::sync::IrqLock;
use alloc::vec::Vec;
use snake_user_abi::{errno::ENOMEM, Errno};

enum Slot {
    Free(Option<usize>),
    Live { refs: usize, frame: Option<u64> },
}

struct Pool {
    slots: Vec<Slot>,
    free: Option<usize>,
    live: usize,
}

static POOL: IrqLock<Pool> = IrqLock::new(Pool {
    slots: Vec::new(),
    free: None,
    live: 0,
});

// The index never escapes this module. An outstanding handle prevents reuse.
pub(super) struct Page(usize);

#[cfg(feature = "selftest")]
pub(crate) fn live_pages() -> usize {
    POOL.lock().live
}

impl Page {
    pub(super) fn new() -> Result<Self, Errno> {
        let mut pool = POOL.lock();
        let id = if let Some(id) = pool.free {
            let Slot::Free(next) = pool.slots[id] else {
                unreachable!()
            };
            pool.free = next;
            id
        } else {
            pool.slots.try_reserve(1).map_err(|_| ENOMEM)?;
            pool.slots.push(Slot::Free(None));
            pool.slots.len() - 1
        };
        pool.slots[id] = Slot::Live {
            refs: 1,
            frame: None,
        };
        pool.live += 1;
        Ok(Self(id))
    }

    pub(super) fn unique(&self) -> bool {
        matches!(POOL.lock().slots[self.0], Slot::Live { refs: 1, .. })
    }

    pub(super) fn frame(&self) -> Result<u64, Errno> {
        let mut pool = POOL.lock();
        let Slot::Live { frame, .. } = &mut pool.slots[self.0] else {
            unreachable!()
        };
        if let Some(pa) = *frame {
            return Ok(pa);
        }
        let pa = with_phys(|p| p.allocate_zeroed(1))
            .flatten()
            .ok_or(ENOMEM)?;
        *frame = Some(pa);
        Ok(pa)
    }
}

impl Clone for Page {
    fn clone(&self) -> Self {
        let mut pool = POOL.lock();
        let Slot::Live { refs, .. } = &mut pool.slots[self.0] else {
            unreachable!()
        };
        *refs += 1;
        Self(self.0)
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        let mut pool = POOL.lock();
        let Slot::Live { refs, frame } = &mut pool.slots[self.0] else {
            unreachable!()
        };
        *refs -= 1;
        if *refs != 0 {
            return;
        }
        let frame = *frame;
        pool.slots[self.0] = Slot::Free(pool.free);
        pool.free = Some(self.0);
        pool.live -= 1;
        if pool.live == 0 {
            pool.slots = Vec::new();
            pool.free = None;
        }
        drop(pool);
        if let Some(pa) = frame {
            assert_eq!(with_phys(|p| p.deallocate(pa, 1)), Some(true));
        }
    }
}
