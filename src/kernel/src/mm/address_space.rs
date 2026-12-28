//! Inactive user roots only. Never drop an address space under the physical
//! allocator lock or while running on its CR3.
mod copy;
mod cow;
mod page;
#[cfg(feature = "selftest")]
pub(crate) use page::live_pages;
use page::Page;

use super::heap::with_phys;
use crate::arch::paging::user::{UserPages, UserRoot};
use alloc::vec::Vec;
use snake_logic::vma::Vmas;
use snake_user_abi::{
    errno::{EFAULT, EINVAL, ENOMEM},
    layout::{PAGE_SIZE, USER_BASE, USER_BRK_LIMIT},
    types::{checked_mmap_end, MAP_SHARED, PROT_EXEC, PROT_READ, PROT_WRITE},
    Errno,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Private,
    Cow,
    Shared,
    LazyShared,
}

/// A handle owns page identities. Each mapping takes independent references,
/// including pages whose physical frame has not yet been allocated.
pub(crate) struct SharedMemory(Vec<Page>);

impl SharedMemory {
    pub(crate) fn new(len: u64) -> Result<Self, Errno> {
        if len == 0 || len > snake_user_abi::layout::SHM_MAX_BYTES || !len.is_multiple_of(PAGE_SIZE)
        {
            return Err(EINVAL);
        }
        let count = (len / PAGE_SIZE) as usize;
        let mut pages = Vec::new();
        pages.try_reserve_exact(count).map_err(|_| ENOMEM)?;
        for _ in 0..count {
            pages.push(Page::new()?);
        }
        Ok(Self(pages))
    }

    pub(crate) fn range(&self, offset: u64, len: u64) -> Result<Self, Errno> {
        let end = offset.checked_add(len).ok_or(EINVAL)?;
        if len == 0 || !offset.is_multiple_of(PAGE_SIZE) || !len.is_multiple_of(PAGE_SIZE) {
            return Err(EINVAL);
        }
        let pages = self
            .0
            .get((offset / PAGE_SIZE) as usize..(end / PAGE_SIZE) as usize)
            .ok_or(EINVAL)?;
        let mut copy = Vec::new();
        copy.try_reserve_exact(pages.len()).map_err(|_| ENOMEM)?;
        copy.extend_from_slice(pages);
        Ok(Self(copy))
    }
}

struct Leaf {
    va: u64,
    page: Page,
    state: State,
}

pub struct AddressSpace {
    root: Option<UserRoot>,
    areas: Vmas,
    frames: Vec<Leaf>,
    initial_brk: u64,
    brk: u64,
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
            initial_brk: USER_BASE,
            brk: USER_BASE,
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
    pub(crate) fn from_elf(data: &[u8]) -> Result<(Self, u64), Errno> {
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
        space.initial_brk = image.pages.last().ok_or(EINVAL)?.start + PAGE_SIZE;
        space.brk = space.initial_brk;
        // Materialize all PT_LOAD pages (including whole BSS pages) now.
        for page in image.pages {
            space.resolve(page.start, Access::Read)?;
        }
        for load in image.loads {
            space.populate(load.start, load.data)?;
        }
        Ok((space, image.entry))
    }

    pub(crate) unsafe fn run_user(&mut self, context: &mut crate::arch::cpu::user::Context) {
        self.root.as_mut().unwrap().run_user(context);
    }

    fn protection(&self, addr: u64) -> Option<u32> {
        if (self.initial_brk..self.brk).contains(&addr) {
            Some(PROT_READ | PROT_WRITE)
        } else {
            self.areas.protection(addr)
        }
    }

    pub(crate) fn brk(&mut self, addr: u64) -> Result<i64, Errno> {
        if addr != 0 {
            if !addr.is_multiple_of(PAGE_SIZE)
                || !(self.initial_brk..=USER_BRK_LIMIT).contains(&addr)
            {
                return Err(EINVAL);
            }
            if addr < self.brk {
                self.remove(addr, self.brk)?;
            }
            self.brk = addr;
        }
        Ok(self.brk as i64)
    }

    pub(crate) fn mmap(
        &mut self,
        addr: u64,
        len: u64,
        prot: u32,
        flags: u32,
    ) -> Result<i64, Errno> {
        let start = self.areas.placement(addr, len, prot, flags)?;
        self.change(start, len, Some(prot), flags & MAP_SHARED != 0)?;
        Ok(start as i64)
    }

    pub(crate) fn map_shared(&mut self, memory: SharedMemory, prot: u32) -> Result<i64, Errno> {
        let count = memory.0.len();
        let len = count as u64 * PAGE_SIZE;
        let start = self.areas.placement(
            0,
            len,
            prot,
            MAP_SHARED | snake_user_abi::types::MAP_ANONYMOUS,
        )?;
        let next = self.areas.map(start, len, prot, false)?;
        self.frames.try_reserve(count).map_err(|_| ENOMEM)?;
        let pos = self.frames.partition_point(|f| f.va < start);
        for (i, page) in memory.0.into_iter().enumerate() {
            self.frames.push(Leaf {
                va: start + i as u64 * PAGE_SIZE,
                page,
                state: State::LazyShared,
            });
        }
        self.frames[pos..].rotate_right(count);
        self.areas = next;
        Ok(start as i64)
    }

    /// Only fresh, private pages. Restore the previous VMA set without allocating on failure.
    pub(crate) fn map_snapshot(&mut self, data: &[u8], prot: u32) -> Result<i64, Errno> {
        use snake_user_abi::types::{MAP_ANONYMOUS, MAP_PRIVATE};
        let len = data.len() as u64;
        let start = self
            .areas
            .placement(0, len, prot, MAP_PRIVATE | MAP_ANONYMOUS)?;
        let end = checked_mmap_end(start, len)?;
        let next = self.areas.map(start, len, prot, false)?;
        let previous = core::mem::replace(&mut self.areas, next);
        if let Err(e) = self.populate(start, data) {
            self.remove(start, end)?;
            self.areas = previous;
            return Err(e);
        }
        Ok(start as i64)
    }

    pub fn replace(&mut self, start: u64, len: u64, prot: Option<u32>) -> Result<(), Errno> {
        self.change(start, len, prot, false)
    }

    fn change(
        &mut self,
        start: u64,
        len: u64,
        prot: Option<u32>,
        shared: bool,
    ) -> Result<(), Errno> {
        let end = checked_mmap_end(start, len)?;
        let next = match prot {
            Some(bits) => self.areas.map(start, len, bits, true)?,
            None => self.areas.unmap(start, len)?,
        };
        let mut pending = Vec::new();
        if shared && prot != Some(0) {
            let count = ((end - start) / PAGE_SIZE) as usize;
            pending.try_reserve_exact(count).map_err(|_| ENOMEM)?;
            self.frames.try_reserve(count).map_err(|_| ENOMEM)?;
            for i in 0..count {
                pending.push(Leaf {
                    va: start + i as u64 * PAGE_SIZE,
                    page: Page::new()?,
                    state: State::LazyShared,
                });
            }
        }
        // Commit only after all allocations, including shared identities.
        self.remove(start, end)?;
        if !pending.is_empty() {
            let pos = self.frames.partition_point(|f| f.va < start);
            let count = pending.len();
            self.frames.append(&mut pending);
            self.frames[pos..].rotate_right(count);
        }
        self.areas = next;
        Ok(())
    }

    fn remove(&mut self, start: u64, end: u64) -> Result<(), Errno> {
        let lo = self.frames.partition_point(|f| f.va < start);
        let hi = self.frames.partition_point(|f| f.va < end);
        if lo == hi {
            return Ok(());
        }
        let root = self.root.as_mut().unwrap();
        with_phys(|p| {
            for leaf in &self.frames[lo..hi] {
                if leaf.state != State::LazyShared {
                    let page = UserPages::new(leaf.va, PAGE_SIZE).unwrap();
                    assert_eq!(root.unmap(p, page).expect("tracked leaf"), 1);
                }
            }
        })
        .ok_or(ENOMEM)?;
        // Page drops can reacquire PHYS.
        self.frames.drain(lo..hi);
        Ok(())
    }

    fn map_leaf(&mut self, va: u64, pa: u64, prot: u32) -> Result<(), Errno> {
        let range = UserPages::new(va, PAGE_SIZE).map_err(|_| EFAULT)?;
        let root = self.root.as_mut().unwrap();
        with_phys(|p| root.map(p, range, pa, prot))
            .ok_or(ENOMEM)?
            .map_err(|_| ENOMEM)
    }

    pub fn user_fault(&mut self, addr: u64, code: u64) -> Result<(), Errno> {
        if code == 0x07 {
            let va = addr & !(PAGE_SIZE - 1);
            let i = self
                .frames
                .binary_search_by_key(&va, |f| f.va)
                .map_err(|_| EFAULT)?;
            if self.frames[i].state != State::Cow {
                return Err(EFAULT);
            }
            return self.break_cow(i).map(|_| ());
        }
        let access = match code {
            0x04 => Access::Read,
            0x06 => Access::Write,
            0x14 => Access::Execute,
            _ => return Err(EFAULT),
        };
        self.resolve_page(addr, access, true).map(|_| ())
    }

    pub fn resolve(&mut self, addr: u64, access: Access) -> Result<u64, Errno> {
        self.resolve_page(addr, access, false)
    }

    fn resolve_page(
        &mut self,
        addr: u64,
        access: Access,
        missing_only: bool,
    ) -> Result<u64, Errno> {
        let prot = self.protection(addr).ok_or(EFAULT)?;
        let required = match access {
            Access::Read => PROT_READ,
            Access::Write => PROT_WRITE,
            Access::Execute => PROT_EXEC,
        };
        if prot & required == 0 {
            return Err(EFAULT);
        }
        let va = addr & !(PAGE_SIZE - 1);
        let found = self.frames.binary_search_by_key(&va, |f| f.va);
        if let Ok(i) = found {
            let leaf = &self.frames[i];
            if leaf.state != State::LazyShared {
                if missing_only {
                    return Err(EFAULT);
                }
                if leaf.state == State::Cow && required == PROT_WRITE {
                    return self.break_cow(i);
                }
                let pa = leaf.page.frame()?;
                return self
                    .root
                    .as_ref()
                    .unwrap()
                    .permits(va, pa, required)
                    .then_some(pa)
                    .ok_or(EFAULT);
            }
        }
        #[cfg(feature = "selftest")]
        if core::mem::take(&mut self.fail_next_frame) {
            return Err(ENOMEM);
        }
        match found {
            Ok(i) => {
                let pa = self.frames[i].page.frame()?;
                self.map_leaf(va, pa, prot)?;
                self.frames[i].state = State::Shared;
                Ok(pa)
            }
            Err(i) => {
                self.frames.try_reserve(1).map_err(|_| ENOMEM)?;
                let page = Page::new()?;
                let pa = page.frame()?;
                self.map_leaf(va, pa, prot)?;
                self.frames.insert(
                    i,
                    Leaf {
                        va,
                        page,
                        state: State::Private,
                    },
                );
                Ok(pa)
            }
        }
    }
}

impl Drop for AddressSpace {
    fn drop(&mut self) {
        with_phys(|p| self.root.take().unwrap().destroy(p))
            .expect("address space teardown outside PHYS lock");
        // Leaf references drop after the page tables, outside PHYS.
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
    cow::exercise().map_err(|_| crate::error::Error::corrupt("COW page exercise"))?;
    assert_eq!(free(), before);
    crate::report!("vmem.cow", "ok");
    Ok(())
}
