//! Inactive roots cannot be dereferenced by user VA. Walk each page and
//! copy through the supervisor direct map, keeping SMAP enabled throughout.
use super::{Access, AddressSpace};
use crate::arch::paging::phys_to_virt;
use snake_user_abi::{
    errno::{E2BIG, EFAULT},
    layout::PAGE_SIZE,
    Errno,
};

impl AddressSpace {
    /// Check overflow before committing any bytes. A later inaccessible
    /// page yields a short transfer. OOM must reach the process fault path
    /// even if a prefix has already been copied.
    fn walk_buffer(
        &mut self,
        addr: u64,
        len: usize,
        access: Access,
        mut visit: impl FnMut(*mut u8, usize, usize),
    ) -> Result<usize, Errno> {
        addr.checked_add(len as u64).ok_or(EFAULT)?;
        let mut done = 0;
        while done < len {
            let current = addr + done as u64;
            let frame = match self.resolve(current, access) {
                Ok(frame) => frame,
                Err(EFAULT) if done != 0 => break,
                Err(error) => return Err(error),
            };
            let offset = current & (PAGE_SIZE - 1);
            let count = (len - done).min((PAGE_SIZE - offset) as usize);
            visit(phys_to_virt(frame + offset) as *mut u8, done, count);
            done += count;
        }
        Ok(done)
    }

    pub fn copy_from_user(&mut self, addr: u64, dst: &mut [u8]) -> Result<usize, Errno> {
        self.walk_buffer(addr, dst.len(), Access::Read, |src, start, count| {
            // SAFETY: the owned, readable page is disjoint from the kernel
            // slice. The walker bounds both ranges to the current fragment.
            unsafe {
                core::ptr::copy_nonoverlapping(src, dst.as_mut_ptr().add(start), count);
            }
        })
    }

    /// Copy through the first NUL, returning the length including it.
    /// Never resolve a page beyond the terminator, even for a short string.
    pub(crate) fn copy_cstr_from_user(
        &mut self,
        mut addr: u64,
        dst: &mut [u8],
    ) -> Result<usize, Errno> {
        let mut used = 0;
        while used < dst.len() {
            let page_left = (PAGE_SIZE - addr % PAGE_SIZE) as usize;
            let count = page_left.min(dst.len() - used).min(64);
            let chunk = &mut dst[used..used + count];
            let n = self.copy_from_user(addr, chunk)?;
            if let Some(end) = chunk[..n].iter().position(|&b| b == 0) {
                return Ok(used + end + 1);
            }
            if n != count {
                return Err(EFAULT);
            }
            used += n;
            addr = addr.checked_add(n as u64).ok_or(EFAULT)?;
        }
        Err(E2BIG)
    }

    pub fn copy_to_user(&mut self, addr: u64, src: &[u8]) -> Result<usize, Errno> {
        self.walk_buffer(addr, src.len(), Access::Write, |dst, start, count| {
            // SAFETY: the walker established exclusive access to a writable
            // private frame and bounded both fragments before invoking us.
            unsafe {
                core::ptr::copy_nonoverlapping(src.as_ptr().add(start), dst, count);
            }
        })
    }

    /// Fixed records must never be partially written. Under exclusive
    /// ownership the second pass cannot fault or allocate after preflight.
    pub fn write_record(&mut self, addr: u64, src: &[u8]) -> Result<(), Errno> {
        self.check_output(addr, src.len())?;
        if self.copy_to_user(addr, src)? != src.len() {
            return Err(EFAULT);
        }
        Ok(())
    }
    pub(crate) fn check_output(&mut self, addr: u64, len: usize) -> Result<(), Errno> {
        if self.walk_buffer(addr, len, Access::Write, |_, _, _| {})? != len {
            return Err(EFAULT);
        }
        Ok(())
    }
}

#[cfg(feature = "selftest")]
pub(super) fn exercise() -> Result<(), Errno> {
    use snake_user_abi::{
        errno::ENOMEM,
        layout::{USER_MMAP_BASE as B, USER_STACK_TOP},
        types::{PROT_EXEC, PROT_READ, PROT_WRITE},
    };
    let mut space = AddressSpace::new()?;
    let edge = B + PAGE_SIZE;
    space.replace(B, 2 * PAGE_SIZE, Some(PROT_WRITE))?;
    assert_eq!(space.copy_to_user(u64::MAX, &[])?, 0);
    assert_eq!(space.copy_from_user(u64::MAX - 1, &mut [0; 3]), Err(EFAULT));
    assert_eq!(space.copy_to_user(0, &[1]), Err(EFAULT));
    assert!(space.frames.is_empty());
    let mut buf = [9; 4];
    space.write_record(edge - 2, b"a\0")?;
    space.fail_next_frame = true;
    assert_eq!(space.copy_cstr_from_user(edge - 2, &mut buf), Ok(2));
    assert!(space.fail_next_frame);
    assert_eq!(
        space.copy_cstr_from_user(edge - 2, &mut buf[..1]),
        Err(E2BIG)
    );
    space.write_record(edge - 1, b"b")?;
    assert_eq!(space.copy_cstr_from_user(edge - 2, &mut buf), Err(ENOMEM));
    assert_eq!(space.copy_cstr_from_user(edge - 2, &mut buf), Ok(3));
    assert_eq!(&buf[..3], b"ab\0");
    space.write_record(edge - 2, &[0; 2])?;
    assert_eq!(space.copy_from_user(edge - 2, &mut buf)?, 4);
    assert_eq!(buf, [0; 4]);
    space.write_record(edge - 2, &[1, 2, 3, 4])?;
    assert_eq!(space.copy_from_user(edge - 2, &mut buf)?, 4);
    assert_eq!(buf, [1, 2, 3, 4]);

    // Restrict the PTE alone, leaving the VMA writable.
    space
        .root
        .as_mut()
        .unwrap()
        .protect(edge, PROT_READ)
        .map_err(|_| EFAULT)?;
    assert_eq!(space.write_record(edge - 2, &[0; 4]), Err(EFAULT));
    assert_eq!(space.copy_to_user(edge - 2, &[7, 8, 9])?, 2);
    assert_eq!(space.copy_from_user(edge - 2, &mut buf)?, 4);
    assert_eq!(buf, [7, 8, 3, 4]);
    space.replace(edge, PAGE_SIZE, None)?;
    assert_eq!(space.copy_from_user(edge - 1, &mut buf)?, 1);
    assert_eq!(space.copy_cstr_from_user(edge - 1, &mut buf), Err(EFAULT));
    assert_eq!(space.copy_to_user(USER_STACK_TOP - 1, &[1, 2])?, 1);
    space.replace(edge, PAGE_SIZE, Some(PROT_EXEC))?;
    for code in [0, 2, 5, 6, 12, 0x15, 0x24] {
        assert_eq!(space.user_fault(edge, code), Err(EFAULT));
    }
    space.fail_next_frame = true;
    assert_eq!(space.copy_from_user(edge - 1, &mut buf), Err(ENOMEM));
    space.user_fault(edge, 0x14)?;
    assert_eq!(space.user_fault(edge, 4), Err(EFAULT));
    assert_eq!(space.copy_to_user(edge, &[1]), Err(EFAULT));
    Ok(())
}
