//! Mapping and recycling guarded kernel stacks.
use super::*;

/// Allocate a fresh stack: pick a stack slot (recycled or bumped), allocate
/// 8 contiguous physical pages, zero them through the direct map and map them
/// WB/RW/NX at `slot + PAGE_SIZE` through `vmem`. The guard page at `slot`
/// stays non-present. Caller holds IF=0.
///
/// SAFETY: `s` is the scheduler and `s.root` is the live kernel PML4.
pub(super) unsafe fn alloc_stack(s: *mut Scheduler) -> Option<(*mut u8, u64, u64)> {
    let from_free = (*s).free_stack_count > 0;
    let slot = if from_free {
        let c = (*s).free_stack_count - 1;
        (*s).free_stack_count = c;
        (*s).free_stack_slots[c]
    } else {
        let slot = (*s).next_stack_va;
        let window_end = STACK_WINDOW_BASE + STACK_WINDOW_SIZE;
        match slot.checked_add(STACK_SLOT_BYTES) {
            Some(end) if slot >= STACK_WINDOW_BASE && end <= window_end => {}
            _ => return None,
        }
        (*s).next_stack_va = slot + STACK_SLOT_BYTES;
        slot
    };
    let stack_va = slot + PAGE_SIZE;
    let root = (*s).root;
    // The closure runs with IF=0 and must not allocate from the heap (it only
    // touches the physical allocator and page tables).
    let mapped = heap::with_phys(|phys| -> Result<u64> {
        let paddr = phys
            .allocate(STACK_PAGES)
            .ok_or(Error::exhausted("thread: out of memory for stack"))?;
        // Zero the pages through the direct map (they may hold stale data).
        // SAFETY: fresh pages reachable via the direct map.
        unsafe {
            ptr::write_bytes(paging::phys_to_virt(paddr) as *mut u8, 0, STACK_SIZE);
        }
        if let Err(e) = vmem::map_at(
            phys,
            root,
            stack_va,
            paddr,
            STACK_SIZE as u64,
            vmem::MapFlags::new(vmem::MemType::Wb).write(true),
        ) {
            // Roll back the stack pages; the mapping error is returned below.
            let _ = phys.deallocate(paddr, STACK_PAGES);
            return Err(e);
        }
        Ok(paddr)
    });
    match mapped {
        Some(Ok(paddr)) => Some((stack_va as *mut u8, slot, paddr)),
        _ => {
            // Roll back the slot selection so a failed spawn leaks nothing.
            if from_free {
                if (*s).free_stack_count < MAX_FREE_STACK_SLOTS {
                    let c = (*s).free_stack_count;
                    (*s).free_stack_slots[c] = slot;
                    (*s).free_stack_count = c + 1;
                }
            } else {
                (*s).next_stack_va = slot;
            }
            None
        }
    }
}

/// Unmap a stack, return its physical pages to the allocator and recycle its
/// virtual slot. Runs with IF=0; performs no heap allocation.
///
/// SAFETY: `s` is the scheduler; `slot`/`stack_phys` describe a live stack
/// that is no longer in use by any thread.
pub(super) unsafe fn free_stack(s: *mut Scheduler, slot: u64, stack_phys: u64) {
    if slot == 0 || stack_phys == 0 {
        return;
    }
    let stack_va = slot + PAGE_SIZE;
    let root = (*s).root;
    let released = heap::with_phys(|phys| {
        matches!(
            vmem::unmap(phys, root, stack_va, STACK_SIZE as u64),
            Ok(STACK_PAGES)
        ) && phys.deallocate(stack_phys, STACK_PAGES)
    });
    // A slot with stale mappings must never back another thread.
    if released == Some(true) && (*s).free_stack_count < MAX_FREE_STACK_SLOTS {
        let c = (*s).free_stack_count;
        (*s).free_stack_slots[c] = slot;
        (*s).free_stack_count = c + 1;
    }
}
