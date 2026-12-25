//! Inactive user roots only. Never drop an address space under the physical
//! allocator lock or while running on its CR3.
mod copy;

use super::heap::with_phys;
use crate::arch::paging::user::{UserPages, UserRoot};
use alloc::vec::Vec;
use snake_logic::vma::Vmas;
use snake_user_abi::{
    errno::{EFAULT, ENOMEM},
    layout::PAGE_SIZE,
    types::{checked_mmap_end, PROT_EXEC, PROT_READ, PROT_WRITE},
    Errno,
};

pub struct AddressSpace {
    root: Option<UserRoot>,
    areas: Vmas,
    frames: Vec<(u64, u64)>,
    #[cfg(feature = "selftest")]
    pub(crate) fail_next_frame: bool,
}

#[derive(Clone, Copy)]
pub enum Access {
    Read,
    Write,
    Execute,
}

impl AddressSpace {
    pub fn new() -> Result<Self, Errno> {
        let root = with_phys(|p| UserRoot::new(p))
            .ok_or(ENOMEM)?
            .map_err(|_| ENOMEM)?;
        Ok(Self {
            root: Some(root),
            areas: Vmas::default(),
            frames: Vec::new(),
            #[cfg(feature = "selftest")]
            fail_next_frame: false,
        })
    }

    /// Install a trusted fixture into a fresh RX page while the root is
    /// inactive. Never grant write access to the user mapping.
    #[cfg(feature = "selftest")]
    pub(crate) fn install_fixture(&mut self, code: &[u8]) -> Result<(), Errno> {
        use snake_user_abi::layout::USER_MMAP_BASE;
        assert!(code.len() <= PAGE_SIZE as usize);
        self.replace(USER_MMAP_BASE, PAGE_SIZE, Some(PROT_EXEC))?;
        self.populate(USER_MMAP_BASE, code)
    }

    // Copy exact file fragments into zeroed frames. Two disjoint segments
    // may share a page; never clear the other segment's bytes.
    fn populate(&mut self, mut addr: u64, mut data: &[u8]) -> Result<(), Errno> {
        while !data.is_empty() {
            let frame = self.resolve(addr, Access::Read)?;
            let offset = addr % PAGE_SIZE;
            let count = data.len().min((PAGE_SIZE - offset) as usize);
            // SAFETY: owned inactive frame and disjoint input. Both ranges
            // are bounded by this page fragment and the remaining file.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    data.as_ptr(),
                    crate::arch::paging::phys_to_virt(frame + offset) as *mut u8,
                    count,
                );
            }
            data = &data[count..];
            addr += count as u64;
        }
        Ok(())
    }

    /// Prepare an entirely new root. Any failure drops the partial image.
    pub(crate) fn from_elf(data: &[u8]) -> Result<(Self, crate::arch::cpu::user::Context), Errno> {
        use snake_user_abi::{
            layout::{
                AT_ABI_VERSION, AT_ENTRY, AT_NULL, AT_PAGESZ, USER_STACK_ALIGN, USER_STACK_TOP,
            },
            USER_ABI_VERSION,
        };
        let image = snake_logic::elf::user::parse(data)?;
        let mut space = Self::new()?;
        for run in image
            .pages
            .chunk_by(|a, b| a.prot == b.prot && a.start + PAGE_SIZE == b.start)
        {
            space.areas =
                space
                    .areas
                    .image(run[0].start, run.len() as u64 * PAGE_SIZE, run[0].prot)?;
        }
        // Materialize all PT_LOAD pages (including whole BSS pages) now.
        for page in image.pages {
            space.resolve(page.start, Access::Read)?;
        }
        for load in image.loads {
            space.populate(load.start, load.data)?;
        }
        // argc=0, argv terminator, envp terminator, then auxv.
        let words = [
            0,
            0,
            0,
            AT_PAGESZ,
            PAGE_SIZE,
            AT_ENTRY,
            image.entry,
            AT_ABI_VERSION,
            USER_ABI_VERSION as u64,
            AT_NULL,
            0,
        ];
        let rsp =
            (USER_STACK_TOP - core::mem::size_of_val(&words) as u64) & !(USER_STACK_ALIGN - 1);
        for (i, word) in words.into_iter().enumerate() {
            space.write_record(rsp + i as u64 * 8, &word.to_le_bytes())?;
        }
        Ok((
            space,
            crate::arch::cpu::user::Context::new(image.entry, rsp),
        ))
    }

    pub(crate) unsafe fn run_user(&mut self, context: &mut crate::arch::cpu::user::Context) {
        self.root.as_mut().unwrap().run_user(context);
    }

    /// Replace private mappings, or remove them for None. All fallible
    /// metadata work precedes removal of the old 4 KiB leaves.
    pub fn replace(&mut self, start: u64, len: u64, prot: Option<u32>) -> Result<(), Errno> {
        let end = checked_mmap_end(start, len)?;
        let next = match prot {
            Some(bits) => self.areas.map(start, len, bits, true)?,
            None => self.areas.unmap(start, len)?,
        };
        let root = self.root.as_mut().unwrap();
        with_phys(|p| {
            self.frames.retain(|&(va, pa)| {
                if !(start..end).contains(&va) {
                    return true;
                }
                // These are exclusively owned small leaves. No huge-page split
                // or allocation is possible, and every tracked page must exist.
                let page = UserPages::new(va, PAGE_SIZE).expect("tracked user address");
                assert_eq!(root.unmap(p, page).expect("private leaf"), 1);
                assert!(p.deallocate(pa, 1));
                false
            });
        })
        .ok_or(ENOMEM)?;
        self.areas = next;
        Ok(())
    }

    /// Resolve only non-present user faults. Protection faults (including
    /// future COW), reserved bits and kernel faults must never retry here.
    pub fn user_fault(&mut self, addr: u64, code: u64) -> Result<(), Errno> {
        let access = match code {
            0x04 => Access::Read,
            0x06 => Access::Write,
            0x14 => Access::Execute,
            _ => return Err(EFAULT),
        };
        self.resolve_page(addr, access, true).map(|_| ())
    }

    /// Return the physical page base, checking permissions even on cache hits.
    pub fn resolve(&mut self, addr: u64, access: Access) -> Result<u64, Errno> {
        self.resolve_page(addr, access, false)
    }

    fn resolve_page(
        &mut self,
        addr: u64,
        access: Access,
        missing_only: bool,
    ) -> Result<u64, Errno> {
        let prot = self.areas.protection(addr).ok_or(EFAULT)?;
        let required = match access {
            Access::Read => PROT_READ,
            Access::Write => PROT_WRITE,
            Access::Execute => PROT_EXEC,
        };
        if prot & required == 0 {
            return Err(EFAULT);
        }
        let va = addr & !(PAGE_SIZE - 1);
        let index = match self.frames.binary_search_by_key(&va, |&(v, _)| v) {
            Ok(i) => {
                let pa = self.frames[i].1;
                if missing_only || !self.root.as_ref().unwrap().permits(va, pa, required) {
                    return Err(EFAULT);
                }
                return Ok(pa);
            }
            Err(i) => i,
        };
        let page = UserPages::new(va, PAGE_SIZE).map_err(|_| EFAULT)?;
        self.frames.try_reserve(1).map_err(|_| ENOMEM)?;
        let root = self.root.as_mut().unwrap();
        #[cfg(feature = "selftest")]
        if core::mem::take(&mut self.fail_next_frame) {
            return Err(ENOMEM);
        }
        let pa = with_phys(|p| {
            let pa = p.allocate_zeroed(1).ok_or(ENOMEM)?;
            if root.map(p, page, pa, prot).is_err() {
                assert!(p.deallocate(pa, 1));
                return Err(ENOMEM);
            }
            if !root.permits(va, pa, required) {
                assert_eq!(root.unmap(p, page).expect("new user leaf"), 1);
                assert!(p.deallocate(pa, 1));
                return Err(EFAULT);
            }
            Ok(pa)
        })
        .ok_or(ENOMEM)??;
        self.frames.insert(index, (va, pa));
        Ok(pa)
    }
}

impl Drop for AddressSpace {
    fn drop(&mut self) {
        with_phys(|p| {
            self.root.take().unwrap().destroy(p);
            for &(_, pa) in &self.frames {
                assert!(p.deallocate(pa, 1));
            }
        })
        .expect("address space teardown outside PHYS lock");
    }
}

#[cfg(feature = "selftest")]
pub fn selftest() -> crate::error::Result<()> {
    use crate::arch::paging::phys_to_virt;
    use snake_user_abi::layout::{USER_MMAP_BASE as B, USER_STACK_BASE, USER_STACK_GUARD_BASE};
    fn exercise() -> Result<(), Errno> {
        let mut space = AddressSpace::new()?;
        space.replace(B, 3 * PAGE_SIZE, Some(PROT_WRITE))?;
        assert!(space.frames.is_empty());
        let pa = space.resolve(B + 5, Access::Write)?;
        // SAFETY: exclusive private frame, accessed via the direct map.
        unsafe {
            core::ptr::write_volatile(phys_to_virt(pa) as *mut u64, 42);
        }
        assert_eq!(space.resolve(B, Access::Read)?, pa);
        assert_eq!(space.resolve(B, Access::Execute), Err(EFAULT));
        space.replace(B, 1, Some(PROT_READ))?;
        assert!(space.frames.is_empty());
        let fresh = space.resolve(B, Access::Read)?;
        // SAFETY: the new frame remains owned until the unmap below.
        assert_eq!(
            unsafe { core::ptr::read_volatile(phys_to_virt(fresh) as *const u64) },
            0
        );
        assert_eq!(space.resolve(B, Access::Write), Err(EFAULT));
        space.replace(B, PAGE_SIZE, None)?;
        assert_eq!(space.resolve(B, Access::Read), Err(EFAULT));
        space.replace(B, PAGE_SIZE, Some(0))?;
        assert_eq!(space.resolve(B, Access::Read), Err(EFAULT));
        assert_eq!(
            space.resolve(USER_STACK_GUARD_BASE, Access::Write),
            Err(EFAULT)
        );
        space.resolve(USER_STACK_BASE, Access::Write)?;
        Ok(())
    }
    let free = || with_phys(|p| p.stats().free_pages).unwrap();
    let before = free();
    exercise().map_err(|_| crate::error::Error::corrupt("private page exercise"))?;
    assert_eq!(free(), before);
    crate::report!("vmem.vma", "ok");
    copy::exercise().map_err(|_| crate::error::Error::corrupt("user copy exercise"))?;
    assert_eq!(free(), before);
    crate::report!("vmem.user_copy", "ok");
    Ok(())
}
