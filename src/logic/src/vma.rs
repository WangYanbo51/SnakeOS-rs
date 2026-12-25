//! Image and anonymous VMAs. Mutations build a complete replacement before
//! the caller invalidates resident pages. The fixed stack is outside mmap.
use alloc::vec::Vec;
use snake_user_abi::{
    errno::{EEXIST, EINVAL, ENOMEM},
    layout::{PAGE_SIZE, USER_MMAP_BASE, USER_MMAP_TOP, USER_STACK_BASE, USER_STACK_TOP},
    types::{checked_mmap_end, effective_prot, PROT_READ, PROT_WRITE},
    Errno,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Area {
    start: u64,
    end: u64,
    prot: u32,
}

#[derive(Default, Debug, PartialEq, Eq)]
pub struct Vmas(Vec<Area>);

impl Vmas {
    pub fn try_clone(&self) -> Result<Self, Errno> {
        let mut copy = Vec::new();
        copy.try_reserve_exact(self.0.len()).map_err(|_| ENOMEM)?;
        copy.extend_from_slice(&self.0);
        Ok(Self(copy))
    }

    /// First fit in the anonymous window. PROT_NONE still occupies space.
    pub fn placement(&self, hint: u64, len: u64, prot: u32, flags: u32) -> Result<u64, Errno> {
        use snake_user_abi::types::{MAP_ANONYMOUS, MAP_FIXED, MAP_PRIVATE, MAP_SHARED};
        effective_prot(prot)?;
        if len == 0
            || !matches!(
                flags & !(MAP_ANONYMOUS | MAP_FIXED),
                MAP_PRIVATE | MAP_SHARED
            )
            || flags & MAP_ANONYMOUS == 0
        {
            return Err(EINVAL);
        }
        if flags & MAP_FIXED != 0 {
            checked_mmap_end(hint, len)?;
            return Ok(hint);
        }
        let size = len.checked_add(PAGE_SIZE - 1).ok_or(EINVAL)? & !(PAGE_SIZE - 1);
        let mut start = USER_MMAP_BASE;
        for area in &self.0 {
            if area.end <= start {
                continue;
            }
            if area.start.saturating_sub(start) >= size {
                return Ok(start);
            }
            start = area.end;
        }
        if size > USER_MMAP_TOP - start {
            Err(ENOMEM)
        } else {
            Ok(start)
        }
    }

    /// None denotes a hole, distinct from an inaccessible PROT_NONE area.
    pub fn protection(&self, addr: u64) -> Option<u32> {
        if (USER_STACK_BASE..USER_STACK_TOP).contains(&addr) {
            return Some(PROT_READ | PROT_WRITE);
        }
        let index = self.0.partition_point(|a| a.end <= addr);
        self.0
            .get(index)
            .filter(|a| a.start <= addr)
            .map(|a| a.prot)
    }

    /// Install an image segment below the anonymous mapping window.
    pub fn image(&self, start: u64, len: u64, prot: u32) -> Result<Self, Errno> {
        use snake_user_abi::{
            errno::EINVAL,
            layout::{PAGE_SIZE, USER_BASE, USER_BRK_LIMIT},
        };
        if !(USER_BASE..USER_BRK_LIMIT).contains(&start)
            || !start.is_multiple_of(PAGE_SIZE)
            || len == 0
            || len > USER_BRK_LIMIT - start
        {
            return Err(EINVAL);
        }
        let end = start + len.div_ceil(PAGE_SIZE) * PAGE_SIZE;
        self.insert(start, end, prot, false)
    }

    pub fn map(&self, start: u64, len: u64, prot: u32, replace: bool) -> Result<Self, Errno> {
        let end = checked_mmap_end(start, len)?;
        self.insert(start, end, prot, replace)
    }

    fn insert(&self, start: u64, end: u64, prot: u32, replace: bool) -> Result<Self, Errno> {
        let prot = effective_prot(prot)?;
        if !replace && self.0.iter().any(|a| a.start < end && start < a.end) {
            return Err(EEXIST);
        }
        self.edit(start, end, Some(prot))
    }

    pub fn unmap(&self, start: u64, len: u64) -> Result<Self, Errno> {
        self.edit(start, checked_mmap_end(start, len)?, None)
    }

    fn edit(&self, start: u64, end: u64, prot: Option<u32>) -> Result<Self, Errno> {
        let mut next = Self::default();
        // At worst we split one area and insert one new area.
        next.0.try_reserve(self.0.len() + 2).map_err(|_| ENOMEM)?;
        for &a in &self.0 {
            if a.start >= start {
                break;
            }
            next.append(Area {
                end: a.end.min(start),
                ..a
            });
        }
        if let Some(prot) = prot {
            next.append(Area { start, end, prot });
        }
        for &a in &self.0[self.0.partition_point(|a| a.end <= end)..] {
            next.append(Area {
                start: a.start.max(end),
                ..a
            });
        }
        Ok(next)
    }

    fn append(&mut self, a: Area) {
        if let Some(prev) = self.0.last_mut() {
            if prev.end == a.start && prev.prot == a.prot {
                prev.end = a.end;
                return;
            }
        }
        self.0.push(a);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snake_user_abi::{
        errno::EINVAL,
        layout::{PAGE_SIZE as P, USER_MMAP_BASE as B, USER_MMAP_TOP, USER_STACK_GUARD_BASE},
        types::PROT_EXEC,
    };

    #[test]
    fn placement_and_window_quota() {
        use snake_user_abi::types::*;
        let flags = MAP_ANONYMOUS | MAP_PRIVATE;
        let v = Vmas::default()
            .map(B, 1, 0, false)
            .unwrap()
            .map(B + 2 * P, USER_MMAP_TOP - B - 2 * P, PROT_WRITE, false)
            .unwrap();
        assert_eq!(v.placement(u64::MAX, P, 0, flags), Ok(B + P));
        assert_eq!(v.placement(0, P + 1, 0, flags), Err(ENOMEM));
        assert_eq!(v.placement(B, P * 3, PROT_WRITE, flags | MAP_FIXED), Ok(B));
        assert_eq!(v.placement(0, u64::MAX, 0, flags), Err(EINVAL));
        assert_eq!(
            v.placement(0, P, PROT_WRITE | PROT_EXEC, flags),
            Err(EINVAL)
        );
        for invalid in [
            0,
            MAP_PRIVATE,
            MAP_ANONYMOUS,
            flags | MAP_SHARED,
            flags | 16,
        ] {
            assert_eq!(v.placement(0, P, 0, invalid), Err(EINVAL));
        }
        let copy = v.try_clone().unwrap().unmap(B, P).unwrap();
        assert_eq!(copy.placement(0, P * 2, 0, flags), Ok(B));
        assert_eq!(v.protection(B), Some(0));
    }

    #[test]
    fn split_holes_and_merge() {
        let all = Vmas::default().map(B, 4 * P, PROT_WRITE, false).unwrap();
        let split = all.unmap(B + P, P + 1).unwrap();
        assert_eq!(split.0.len(), 2);
        assert_eq!(split.protection(B + P - 1), Some(PROT_READ | PROT_WRITE));
        assert_eq!(split.protection(B + 3 * P - 1), None);
        assert_eq!(split.map(B + P, 2 * P, PROT_WRITE, false).unwrap(), all);
        assert_eq!(split.unmap(B, 5 * P).unwrap(), Vmas::default());
    }

    #[test]
    fn replace_across_areas_and_holes() {
        let old = Vmas::default()
            .map(B, 2 * P, PROT_READ, false)
            .unwrap()
            .map(B + 3 * P, 2 * P, PROT_EXEC, false)
            .unwrap();
        assert_eq!(old.map(B + P, 3 * P, 0, false), Err(EEXIST));
        assert!(old.map(B, 5 * P, PROT_WRITE | PROT_EXEC, true).is_err());
        assert_eq!(old.protection(B + P), Some(PROT_READ));
        let next = old.map(B + P, 3 * P, 0, true).unwrap();
        assert_eq!(next.0.len(), 3);
        assert_eq!(next.protection(B + 2 * P), Some(0));
        assert_eq!(next.protection(B + 4 * P), Some(PROT_READ | PROT_EXEC));
    }

    #[test]
    fn guard_and_window() {
        let v = Vmas::default();
        assert_eq!(v.protection(USER_STACK_GUARD_BASE), None);
        assert_eq!(v.protection(USER_STACK_BASE), Some(PROT_READ | PROT_WRITE));
        assert_eq!(v.protection(USER_STACK_TOP), None);
        for (addr, len) in [
            (B + 1, P),
            (B, u64::MAX),
            (B, 0),
            (USER_MMAP_TOP - P, P + 1),
            (USER_STACK_BASE, P),
        ] {
            assert_eq!(v.map(addr, len, 0, true), Err(EINVAL));
            assert_eq!(v.unmap(addr, len), Err(EINVAL));
        }
    }

    #[test]
    fn image_window_and_mmap_are_separate() {
        use snake_user_abi::layout::{USER_BASE, USER_BRK_LIMIT};
        let v = Vmas::default().image(USER_BASE, P + 1, PROT_EXEC).unwrap();
        assert_eq!(
            v.protection(USER_BASE + 2 * P - 1),
            Some(PROT_READ | PROT_EXEC)
        );
        assert_eq!(v.image(USER_BASE + P, P, PROT_WRITE), Err(EEXIST));
        assert_eq!(v.image(USER_BASE + 1, P, PROT_READ), Err(EINVAL));
        assert_eq!(v.image(USER_BRK_LIMIT - P, P + 1, PROT_READ), Err(EINVAL));
        assert_eq!(v.unmap(USER_BASE, P), Err(EINVAL));
        let v = v.map(B, P, PROT_WRITE, false).unwrap();
        assert_eq!(v.protection(USER_BASE), Some(PROT_READ | PROT_EXEC));
    }
}
