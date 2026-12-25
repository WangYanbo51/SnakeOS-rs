//! `SYS_EXEC` loads a disk ELF into a fresh address space before committing.
//! Failure leaves the old image, context and FD table untouched.
use super::{dispatch::Outcome, fd::FdTable};
use crate::{
    error::Kind,
    fs::runtime::{self, BoundedFile},
    mm::address_space::AddressSpace,
    task::user::Image,
};
use alloc::vec::Vec;
use snake_user_abi::{
    errno::{E2BIG, EFAULT, EINVAL, EIO, EISDIR, ENOENT, ENOEXEC, ENOMEM},
    layout::{MAX_ARGS, MAX_ARG_BYTES, MAX_PATH, MAX_USER_IMAGE},
    Errno,
};

// User pointer reads happen against the old, still committed address space.
// Only demand-zero materialization OOM terminates the caller.
fn read_user(space: &mut AddressSpace, addr: u64, dst: &mut [u8]) -> Result<(), Outcome> {
    match space.copy_from_user(addr, dst) {
        Ok(n) if n == dst.len() => Ok(()),
        Ok(_) => Err(Outcome::Return(Err(EFAULT))),
        Err(ENOMEM) => Err(Outcome::Fault(14)),
        Err(_) => Err(Outcome::Return(Err(EFAULT))),
    }
}

fn fs_errno(kind: Kind) -> Errno {
    match kind {
        Kind::Missing => ENOENT,
        Kind::Exhausted => ENOMEM,
        Kind::Invalid => EINVAL,
        _ => EIO,
    }
}

type ArgRanges = [(usize, usize); MAX_ARGS];

fn copy_argv(
    space: &mut AddressSpace,
    argv: u64,
    argc: u64,
) -> Result<(Vec<u8>, ArgRanges), Outcome> {
    if argc >= MAX_ARGS as u64 {
        return Err(Outcome::Return(Err(E2BIG)));
    }
    if argv == 0 && argc != 0 {
        return Err(Outcome::Return(Err(EINVAL)));
    }
    let count = argc as usize;
    // Read the complete pointer array before dereferencing any string.
    let mut slots = [0u8; MAX_ARGS * 8];
    if count != 0 {
        read_user(space, argv, &mut slots[..count * 8])?;
    }
    let mut bytes = Vec::new();
    let mut ranges = [(0usize, 0usize); MAX_ARGS];
    if count != 0 {
        bytes
            .try_reserve_exact(MAX_ARG_BYTES)
            .map_err(|_| Outcome::Return(Err(ENOMEM)))?;
        bytes.resize(MAX_ARG_BYTES, 0);
    }
    let mut used = 0;
    for (slot, range) in slots.as_chunks::<8>().0.iter().zip(&mut ranges).take(count) {
        let addr = u64::from_le_bytes(*slot);
        let n = space
            .copy_cstr_from_user(addr, &mut bytes[used..])
            .map_err(|e| match e {
                ENOMEM => Outcome::Fault(14),
                _ => Outcome::Return(Err(e)),
            })?;
        *range = (used, n - 1);
        used += n;
    }
    Ok((bytes, ranges))
}

pub(super) fn exec(
    image: &mut Image,
    files: &mut FdTable,
    path_addr: u64,
    path_len: u64,
    argv: u64,
    argc: u64,
) -> Outcome {
    if path_len == 0 || path_len > MAX_PATH as u64 {
        return Outcome::Return(Err(EINVAL));
    }
    let (bytes, ranges) = match copy_argv(&mut image.space, argv, argc) {
        Ok(copied) => copied,
        Err(outcome) => return outcome,
    };
    let mut raw_path = [0u8; MAX_PATH];
    if let Err(outcome) = read_user(
        &mut image.space,
        path_addr,
        &mut raw_path[..path_len as usize],
    ) {
        return outcome;
    }
    let Ok(path_str) = core::str::from_utf8(&raw_path[..path_len as usize]) else {
        return Outcome::Return(Err(EINVAL));
    };
    // VFS validates and normalizes the absolute path under the mount lock.
    let file = match runtime::read_bounded(path_str, MAX_USER_IMAGE) {
        Ok(BoundedFile::Bytes(file)) => file,
        Ok(BoundedFile::Directory) => return Outcome::Return(Err(EISDIR)),
        Ok(BoundedFile::TooLarge) => return Outcome::Return(Err(ENOEXEC)),
        Err(e) => return Outcome::Return(Err(fs_errno(e.kind()))),
    };
    let mut refs = [&[][..]; MAX_ARGS];
    for (i, &(start, len)) in ranges.iter().take(argc as usize).enumerate() {
        refs[i] = &bytes[start..start + len];
    }
    replace(image, files, Image::load(&file, &refs[..argc as usize]))
}

fn replace(image: &mut Image, files: &mut FdTable, prepared: Result<Image, Errno>) -> Outcome {
    let next = match prepared {
        Ok(next) => next,
        Err(e) => return Outcome::Return(Err(if e == ENOMEM { ENOMEM } else { ENOEXEC })),
    };
    // The owner is on the kernel root. No fallible operations after this point.
    *image = next;
    files.close_on_exec();
    crate::report!("user.exec", "ok");
    Outcome::Replaced
}

#[cfg(feature = "selftest")]
pub(super) fn test_rollback(old: &[u8], new: &[u8]) {
    use snake_user_abi::types::{F_GETFD, F_SETFD, O_CLOEXEC};
    let mut image = Image::load(old, &[b"original"]).unwrap();
    let rsp = image.context.rsp;
    image.context.frame.rax = 123;
    let mut files = FdTable::standard(|_| {});
    files.fcntl(1, F_SETFD, O_CLOEXEC).unwrap();
    // Fail at the last allocation, after mapping the new PT_LOAD segments.
    let (mut space, entry) = AddressSpace::from_elf(new).unwrap();
    space.fail_next_frame = true;
    let prepared = Image::with_stack(space, entry, &[]);
    assert!(matches!(
        replace(&mut image, &mut files, prepared),
        Outcome::Return(Err(ENOMEM))
    ));
    assert_eq!(image.context.frame.rax, 123);
    assert_eq!(image.context.rsp, rsp);
    let mut argc = [0; 8];
    assert_eq!(image.space.copy_from_user(rsp, &mut argc), Ok(8));
    assert_eq!(u64::from_le_bytes(argc), 1);
    assert_eq!(files.fcntl(1, F_GETFD, 0), Ok(O_CLOEXEC as i64));
    crate::report!("user.exec_rollback", "ok");
}
