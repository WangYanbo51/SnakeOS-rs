//! A private writable mapping becomes read-only in both inactive roots.
//! An absent private page remains demand-zero independently in each root.
use super::*;

impl AddressSpace {
    pub(crate) fn fork(&mut self) -> Result<Self, Errno> {
        let mut child = Self::new()?;
        child.areas = self.areas.try_clone()?;
        child.initial_brk = self.initial_brk;
        child.brk = self.brk;
        child
            .frames
            .try_reserve_exact(self.frames.len())
            .map_err(|_| ENOMEM)?;
        for f in &self.frames {
            let mut state = f.state;
            if state != State::LazyShared {
                let mut prot = self.protection(f.va).ok_or(EFAULT)?;
                if state != State::Shared && prot & PROT_WRITE != 0 {
                    state = State::Cow;
                    prot &= !PROT_WRITE;
                }
                child.map_leaf(f.va, f.page.frame()?, prot)?;
            }
            child.frames.push(Leaf {
                va: f.va,
                state,
                page: f.page.clone(),
            });
        }
        // Both roots are inactive and exclusively owned. No parent PTE is
        // changed until every child mapping is prepared.
        for (parent, copy) in self.frames.iter_mut().zip(&child.frames) {
            if copy.state == State::Cow && parent.state != State::Cow {
                self.root
                    .as_mut()
                    .unwrap()
                    .protect(parent.va, PROT_READ)
                    .expect("tracked RW leaf");
                parent.state = State::Cow;
            }
        }
        Ok(child)
    }

    pub(super) fn break_cow(&mut self, i: usize) -> Result<u64, Errno> {
        let leaf = &mut self.frames[i];
        let root = self.root.as_mut().unwrap();
        let old = leaf.page.frame()?;
        if !root.permits(leaf.va, old, PROT_READ) {
            return Err(EFAULT);
        }
        let pa = if leaf.page.unique() {
            root.protect(leaf.va, PROT_WRITE).map_err(|_| EFAULT)?;
            old
        } else {
            #[cfg(feature = "selftest")]
            if core::mem::take(&mut self.fail_next_frame) {
                return Err(ENOMEM);
            }
            let page = Page::new()?;
            let new = page.frame()?;
            // SAFETY: the source is pinned and read-only in all sharers.
            // The fresh destination has no aliases.
            unsafe {
                use crate::arch::paging::phys_to_virt;
                core::ptr::copy_nonoverlapping(
                    phys_to_virt(old) as *const u8,
                    phys_to_virt(new) as *mut u8,
                    PAGE_SIZE as usize,
                );
            }
            root.replace_frame(leaf.va, PROT_WRITE, new)
                .map_err(|_| EFAULT)?;
            leaf.page = page;
            new
        };
        leaf.state = State::Private;
        Ok(pa)
    }
}

#[cfg(feature = "selftest")]
pub(super) fn exercise() -> Result<(), Errno> {
    use snake_user_abi::{
        layout::USER_MMAP_BASE as B,
        types::{MAP_ANONYMOUS, MAP_FIXED},
    };
    let mut parent = AddressSpace::new()?;
    parent.replace(B, PAGE_SIZE, Some(PROT_WRITE))?;
    parent.write_record(B, &[17])?;
    let first = parent.resolve(B, Access::Write)?;
    let shared = B + PAGE_SIZE;
    parent.mmap(
        shared,
        2 * PAGE_SIZE,
        PROT_WRITE,
        MAP_SHARED | MAP_FIXED | MAP_ANONYMOUS,
    )?;
    let mut child = parent.fork()?;
    let mut grandchild = child.fork()?;
    for space in [&mut parent, &mut child, &mut grandchild] {
        assert_eq!(space.resolve(B, Access::Read)?, first);
        assert!(!space.root.as_ref().unwrap().permits(B, first, PROT_WRITE));
    }
    child.fail_next_frame = true;
    assert_eq!(child.write_record(B, &[99]), Err(ENOMEM));
    assert_eq!(child.resolve(B, Access::Read)?, first);
    child.write_record(B, &[22])?;
    assert_ne!(child.resolve(B, Access::Read)?, first);
    grandchild.user_fault(B, 7)?;
    assert_ne!(grandchild.resolve(B, Access::Read)?, first);
    let mut byte = [0];
    parent.copy_from_user(B, &mut byte)?;
    assert_eq!(byte, [17]);
    // The only remaining owner can promote the old page without allocation.
    assert_eq!(parent.resolve(B, Access::Write)?, first);
    let common = grandchild.resolve(shared, Access::Write)?;
    grandchild.replace(shared, PAGE_SIZE, None)?;
    assert_eq!(parent.resolve(shared, Access::Write)?, common);
    child.mmap(
        shared,
        PAGE_SIZE,
        PROT_WRITE,
        MAP_SHARED | MAP_FIXED | MAP_ANONYMOUS,
    )?;
    assert_ne!(child.resolve(shared, Access::Write)?, common);
    assert_eq!(
        parent.resolve(shared + PAGE_SIZE, Access::Write)?,
        child.resolve(shared + PAGE_SIZE, Access::Write)?
    );
    Ok(())
}
