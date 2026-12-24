/// Page may be read.
pub const PROT_READ: u32 = 1;
/// Page may be written (implies read).
pub const PROT_WRITE: u32 = 2;
/// Page may be executed (implies read).
pub const PROT_EXEC: u32 = 4;

/// Mapping is private (copy-on-write on fork); exactly one of `MAP_PRIVATE`
/// and `MAP_SHARED` must be set for `SYS_MMAP`.
pub const MAP_PRIVATE: u32 = 1;
/// Mapping is shared between parent and child (same physical pages after
/// `SYS_FORK`; unmapping in one process leaves the other mapped).
pub const MAP_SHARED: u32 = 2;
/// Anonymous mapping (not backed by a file).
pub const MAP_ANONYMOUS: u32 = 4;
/// Map at exactly the requested address.
pub const MAP_FIXED: u32 = 8;

/// Effective x86-64 permissions. Present pages are readable. W^X is mandatory.
pub const fn effective_prot(prot: u32) -> Result<u32, crate::Errno> {
    if prot & !(PROT_READ | PROT_WRITE | PROT_EXEC) != 0
        || (prot & PROT_WRITE != 0 && prot & PROT_EXEC != 0)
    {
        return Err(crate::errno::EINVAL);
    }
    Ok(if prot == 0 { 0 } else { prot | PROT_READ })
}

/// Page-rounded, exclusive end for MAP_FIXED and munmap. No wrapping.
pub const fn checked_mmap_end(addr: u64, len: u64) -> Result<u64, crate::Errno> {
    use crate::layout::{PAGE_SIZE, USER_MMAP_BASE, USER_MMAP_TOP};
    if addr < USER_MMAP_BASE
        || addr >= USER_MMAP_TOP
        || addr & (PAGE_SIZE - 1) != 0
        || len == 0
        || len > USER_MMAP_TOP - addr
    {
        return Err(crate::errno::EINVAL);
    }
    // USER_MMAP_TOP is page-aligned and far below u64::MAX.
    Ok(addr + len.div_ceil(PAGE_SIZE) * PAGE_SIZE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errno::EINVAL;
    use crate::layout::{PAGE_SIZE, USER_MMAP_BASE, USER_MMAP_TOP};

    #[test]
    fn all_permission_combinations() {
        let expected = [
            Ok(0),
            Ok(1),
            Ok(3),
            Ok(3),
            Ok(5),
            Ok(5),
            Err(EINVAL),
            Err(EINVAL),
        ];
        for (bits, result) in expected.into_iter().enumerate() {
            assert_eq!(effective_prot(bits as u32), result);
        }
        assert_eq!(effective_prot(8), Err(EINVAL));
    }

    #[test]
    fn checked_ranges_do_not_wrap() {
        let last = USER_MMAP_TOP - PAGE_SIZE;
        assert_eq!(checked_mmap_end(last, 1), Ok(USER_MMAP_TOP));
        assert_eq!(checked_mmap_end(last, PAGE_SIZE), Ok(USER_MMAP_TOP));
        for (addr, len) in [
            (last, 0),
            (last, PAGE_SIZE + 1),
            (last, u64::MAX),
            (last + 1, 1),
            (USER_MMAP_TOP, 1),
            (USER_MMAP_BASE - PAGE_SIZE, 1),
        ] {
            assert_eq!(checked_mmap_end(addr, len), Err(EINVAL));
        }
    }
}
