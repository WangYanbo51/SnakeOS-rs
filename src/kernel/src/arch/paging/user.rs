//! Private low-half page tables. Kernel subtrees are borrowed, never freed.
use super::*;
use snake_user_abi::layout::{USER_BASE, USER_LIMIT};

use crate::arch::vmem::{self, MapFlags, MemType};
use snake_user_abi::types::{effective_prot, PROT_EXEC, PROT_WRITE};

const _: () = assert!(PAGE_SIZE == snake_user_abi::layout::PAGE_SIZE);

/// Nonempty, page-aligned interval entirely within the ABI user window.
/// VMA ownership and guard holes are checked separately by the caller.
#[derive(Clone, Copy)]
pub struct UserPages {
    start: u64,
    len: u64,
}

impl UserPages {
    pub fn new(start: u64, len: u64) -> Result<Self> {
        if !(USER_BASE..USER_LIMIT).contains(&start)
            || len == 0
            || (start | len) & (PAGE_SIZE - 1) != 0
            || len > USER_LIMIT - start
        {
            return Err(Error::invalid("invalid user page range"));
        }
        Ok(Self { start, len })
    }
}

fn permissions(prot: u32) -> Result<MapFlags> {
    let bits = effective_prot(prot).map_err(|_| Error::invalid("invalid user permissions"))?;
    if bits == 0 {
        return Err(Error::invalid("PROT_NONE must remain non-present"));
    }
    Ok(MapFlags {
        mem: MemType::Wb,
        write: bits & PROT_WRITE != 0,
        exec: bits & PROT_EXEC != 0,
        user: true,
    })
}

/// Owns the low-half paging structures only. The caller owns mapped frames.
/// Supports private 4 KiB mappings.
#[must_use = "destroy an inactive root before releasing its frames"]
pub struct UserRoot(u64);

#[cfg_attr(not(feature = "selftest"), allow(dead_code))]
impl UserRoot {
    pub fn new(phys: &mut dyn PageAlloc) -> Result<Self> {
        let root = phys.allocate(1).ok_or(Error::exhausted("user PML4"))?;
        // SAFETY: fresh exclusive page; caller serializes kernel map changes.
        unsafe {
            zero_phys_page(root);
        }
        let mut result = Self(root);
        result.refresh_kernel();
        Ok(result)
    }

    // Copy newly created high-half slots as well as existing shared subtrees.
    // Only called on the kernel root, with the destination inactive.
    fn refresh_kernel(&mut self) {
        let kernel = cpu::read_cr3() & PTE_ADDR_MASK;
        assert_ne!(kernel, self.0);
        // SAFETY: both roots are live. The kernel owns all borrowed subtrees.
        unsafe {
            for i in 256..512 {
                let entry = read_entry(table_ptr(kernel), i);
                write_entry(table_ptr(self.0), i, entry & !PTE_USER);
            }
        }
    }

    pub(crate) unsafe fn run_user(&mut self, context: &mut cpu::user::Context) {
        self.refresh_kernel();
        context.run(self.0);
    }

    /// Caller retains a reference to each initialized user frame. No implicit replacement.
    pub fn map(
        &mut self,
        phys: &mut dyn PageAlloc,
        range: UserPages,
        frame: u64,
        prot: u32,
    ) -> Result<()> {
        vmem::map_at(
            phys,
            self.0,
            range.start,
            frame,
            range.len,
            permissions(prot)?,
        )
    }

    pub fn unmap(&mut self, phys: &mut dyn PageAlloc, range: UserPages) -> Result<usize> {
        vmem::unmap(phys, self.0, range.start, range.len)
    }

    /// A direct-map access must still respect the entire user page walk.
    pub fn permits(&self, va: u64, frame: u64, required: u32) -> bool {
        query(self.0, va).is_some_and(|q| {
            !q.huge
                && q.paddr == frame
                && q.flags & PTE_USER != 0
                && (required & PROT_WRITE == 0 || q.flags & PTE_WRITABLE != 0)
                && (required & PROT_EXEC == 0 || q.flags & PTE_NX == 0)
        })
    }

    /// Change only RW and NX, preserving ownership, PAT and accessed/dirty bits.
    pub fn protect(&mut self, va: u64, prot: u32) -> Result<()> {
        self.update(va, prot, None)
    }

    /// Replace one present 4 KiB leaf in an inactive root without allocating
    /// or tearing down its parent tables. The caller owns both frame refs.
    pub(crate) fn replace_frame(&mut self, va: u64, prot: u32, frame: u64) -> Result<()> {
        if frame & !PTE_ADDR_MASK != 0 {
            return Err(Error::invalid("unaligned user frame"));
        }
        self.update(va, prot, Some(frame))
    }

    fn update(&mut self, va: u64, prot: u32, frame: Option<u64>) -> Result<()> {
        UserPages::new(va, PAGE_SIZE)?;
        let MapFlags { write, exec, .. } = permissions(prot)?;
        let mut table = table_ptr(self.0);
        // SAFETY: the caller holds exclusive access to this live tree.
        unsafe {
            for idx in [pml4_index(va), pdpt_index(va), pd_index(va)] {
                let e = read_entry(table, idx);
                if e & (PTE_PRESENT | PTE_USER | PTE_PS) != PTE_PRESENT | PTE_USER
                    || write && e & PTE_WRITABLE == 0
                    || exec && e & PTE_NX != 0
                {
                    return Err(Error::invalid("protect: unavailable user subtree"));
                }
                table = table_ptr(e);
            }
            let idx = pt_index(va);
            let old = read_entry(table, idx);
            if old & (PTE_PRESENT | PTE_USER) != PTE_PRESENT | PTE_USER {
                return Err(Error::missing("protect: missing user leaf"));
            }
            let mut entry = old & !(PTE_WRITABLE | PTE_NX);
            if let Some(frame) = frame {
                entry = (entry & !PTE_ADDR_MASK) | frame;
            }
            if write {
                entry |= PTE_WRITABLE;
            }
            if !exec {
                entry |= PTE_NX;
            }
            write_entry(table, idx, entry);
            cpu::invlpg(va);
        }
        Ok(())
    }

    /// Single CPU, CR3 reload flushes translations. Never reclaim an active root or a borrowed
    /// kernel subtree. Payload frames stay with their owner (including aliases).
    pub fn destroy(self, phys: &mut dyn PageAlloc) {
        assert_ne!(cpu::read_cr3() & PTE_ADDR_MASK, self.0);
        // SAFETY: only new() constructs this root. Low tables are exclusive.
        unsafe {
            release_tables(phys, self.0, 4);
        }
    }
}

unsafe fn release_tables(phys: &mut dyn PageAlloc, page: u64, level: u8) {
    if level > 1 {
        let count = if level == 4 { 256 } else { 512 };
        for i in 0..count {
            let e = read_entry(table_ptr(page), i);
            if e & PTE_PRESENT != 0 && e & PTE_PS == 0 {
                release_tables(phys, e & PTE_ADDR_MASK, level - 1);
            }
        }
    }
    assert!(phys.deallocate(page, 1), "invalid user page-table release");
}

#[cfg(feature = "selftest")]
pub fn selftest(phys: &mut dyn PageAlloc, kernel: u64) -> Result<()> {
    use snake_user_abi::types::PROT_READ;
    let before = phys.free_pages();
    let va = USER_BASE;
    let range = UserPages::new(va, PAGE_SIZE)?;
    if UserPages::new(USER_LIMIT - PAGE_SIZE, PAGE_SIZE).is_err()
        || [
            (0, PAGE_SIZE),
            (va, 0),
            (va + 1, PAGE_SIZE),
            (va, 1),
            (USER_LIMIT - PAGE_SIZE, 2 * PAGE_SIZE),
            (va, PAGE_MASK),
        ]
        .iter()
        .any(|&(v, n)| UserPages::new(v, n).is_ok())
    {
        return Err(Error::corrupt("user range bounds"));
    }
    let mut a = UserRoot::new(phys)?;
    let mut b = UserRoot::new(phys)?;
    let frame = phys
        .allocate(2)
        .ok_or(Error::exhausted("user test frames"))?;
    // SAFETY: fresh contiguous pages are private and direct-mapped.
    unsafe {
        zero_phys_page(frame);
        zero_phys_page(frame + PAGE_SIZE);
        ptr::write_volatile(phys_to_virt(frame) as *mut u64, 42);
    }
    a.map(phys, range, frame, PROT_WRITE)?;
    b.map(phys, range, frame + PAGE_SIZE, PROT_WRITE)?;
    if a.protect(va, PROT_WRITE | PROT_EXEC).is_ok()
        || a.protect(va, 0).is_ok()
        || a.protect(va + PAGE_SIZE, PROT_READ).is_ok()
        || a.map(phys, range, frame + PAGE_SIZE, PROT_READ).is_ok()
    {
        return Err(Error::corrupt("user permissions or overlap accepted"));
    }
    // Test upper-level restrictions independently of the leaf. Root A
    // is inactive, so modifying and restoring this entry needs no TLB flush.
    let top = table_ptr(a.0);
    let slot = pml4_index(va);
    // SAFETY: exclusive access to A, no shared low-half tables.
    unsafe {
        let saved = read_entry(top, slot);
        write_entry(top, slot, saved & !(PTE_USER | PTE_WRITABLE));
        let restricted = query(a.0, va);
        write_entry(top, slot, saved);
        if restricted.is_none_or(|q| q.flags & (PTE_USER | PTE_WRITABLE) != 0) {
            return Err(Error::corrupt("upper-level restrictions ignored"));
        }
    }
    a.protect(va, PROT_READ)?;
    let kva = phys_to_virt(frame);
    if query(a.0, kva).is_none_or(|q| q.flags & PTE_USER != 0 || q.paddr != frame)
        || query(a.0, va)
            .is_none_or(|q| q.flags & (PTE_WRITABLE | PTE_USER | PTE_NX) != PTE_USER | PTE_NX)
    {
        return Err(Error::corrupt("user root permissions"));
    }
    // Early boot with IF=0: code, stack and exception handlers are high-half.
    // Do not touch low firmware hand-off pointers until kernel CR3 is restored.
    let smap = cpu::smap_enabled();
    assert!(!cpu::interrupts_enabled());
    cpu::switch_cr3(a.0);
    if smap {
        cpu::stac();
    }
    // SAFETY: both roots map va to live test pages with user read access.
    let first = unsafe { ptr::read_volatile(va as *const u64) };
    let denied = cpu::probe_write_byte(va);
    if smap {
        cpu::clac();
    }
    cpu::switch_cr3(b.0);
    if smap {
        cpu::stac();
    }
    let second = unsafe { ptr::read_volatile(va as *const u64) };
    let allowed = cpu::probe_write_byte(va);
    if smap {
        cpu::clac();
    }
    cpu::switch_cr3(kernel);
    if first != 42 || second != 0 || !denied.caught || denied.cr2 != va || allowed.caught {
        return Err(Error::corrupt("user CR3 isolation or write protection"));
    }
    if a.unmap(phys, range)? != 1 || query(a.0, va).is_some() || query(b.0, va).is_none() {
        return Err(Error::corrupt("user unmap isolation"));
    }
    a.destroy(phys);
    b.destroy(phys);
    if !phys.deallocate(frame, 2) || before != phys.free_pages() {
        return Err(Error::corrupt("user page table leak"));
    }
    crate::report!("vmem.user_roots", "ok");
    Ok(())
}
