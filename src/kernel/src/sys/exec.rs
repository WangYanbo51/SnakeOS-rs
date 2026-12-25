//! `SYS_EXEC` loads a disk ELF into a fresh address space before committing.
//! Failure leaves the old image, context and FD table untouched.
use super::{dispatch::Outcome, fd::FdTable};
use crate::{
    error::Kind,
    fs::{runtime, vfs::FileKind},
    task::user::Image,
};
use alloc::vec::Vec;
use snake_logic::path;
use snake_user_abi::{
    errno::{E2BIG, EFAULT, EINVAL, EIO, EISDIR, ENOENT, ENOEXEC, ENOMEM},
    layout::{MAX_ARGS, MAX_ARG_BYTES, MAX_PATH, MAX_USER_IMAGE},
    Errno,
};

// User pointer reads happen against the old, still committed address space.
// Only demand-zero materialization OOM terminates the caller (pointer table).
fn read_user(
    space: &mut crate::mm::address_space::AddressSpace,
    addr: u64,
    dst: &mut [u8],
) -> Result<(), Outcome> {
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
    space: &mut crate::mm::address_space::AddressSpace,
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
    bytes
        .try_reserve(MAX_ARG_BYTES)
        .map_err(|_| Outcome::Return(Err(ENOMEM)))?;
    let mut ranges = [(0usize, 0usize); MAX_ARGS];
    let mut total = 0usize;
    for (i, range) in ranges.iter_mut().enumerate().take(count) {
        let slot = i * 8;
        let mut addr = u64::from_le_bytes(slots[slot..slot + 8].try_into().unwrap());
        let start = bytes.len();
        loop {
            // `used` excludes this string's NUL; the NUL still needs one byte.
            let used = total + (bytes.len() - start);
            if used >= MAX_ARG_BYTES {
                return Err(Outcome::Return(Err(E2BIG)));
            }
            let want = (MAX_ARG_BYTES - used).min(64);
            let mut chunk = [0u8; 64];
            let n = match space.copy_from_user(addr, &mut chunk[..want]) {
                Ok(0) => return Err(Outcome::Return(Err(EFAULT))),
                Ok(n) => n,
                Err(ENOMEM) => return Err(Outcome::Fault(14)),
                Err(_) => return Err(Outcome::Return(Err(EFAULT))),
            };
            if let Some(pos) = chunk[..n].iter().position(|&b| b == 0) {
                bytes.extend_from_slice(&chunk[..pos]);
                total += pos + 1;
                *range = (start, bytes.len() - start);
                break;
            }
            bytes.extend_from_slice(&chunk[..n]);
            addr = addr
                .checked_add(n as u64)
                .ok_or(Outcome::Return(Err(EFAULT)))?;
        }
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
    let Ok(normalized) = path::normalize(path_str) else {
        return Outcome::Return(Err(EINVAL));
    };

    // Everything fallible below builds a separate image. Only the commit at
    // the end touches the live address space, context and descriptors.
    let stat = match runtime::stat(&normalized) {
        Ok(stat) => stat,
        Err(e) => return Outcome::Return(Err(fs_errno(e.kind()))),
    };
    if stat.kind != FileKind::File {
        return Outcome::Return(Err(EISDIR));
    }
    if stat.size == 0 || stat.size > MAX_USER_IMAGE {
        return Outcome::Return(Err(ENOEXEC));
    }
    let size = stat.size as usize;
    let mut file = Vec::new();
    if file.try_reserve_exact(size).is_err() {
        return Outcome::Return(Err(ENOMEM));
    }
    file.resize(size, 0);
    match runtime::read_file(&normalized, &mut file) {
        Ok(n) if n == size => {}
        Ok(_) => return Outcome::Return(Err(EIO)),
        Err(e) => return Outcome::Return(Err(fs_errno(e.kind()))),
    }

    let mut refs = [&[][..]; MAX_ARGS];
    for (i, &(start, len)) in ranges.iter().take(argc as usize).enumerate() {
        refs[i] = &bytes[start..start + len];
    }
    let next = match Image::load(&file, &refs[..argc as usize]) {
        Ok(next) => next,
        Err(e) => return Outcome::Return(Err(if e == ENOMEM { ENOMEM } else { ENOEXEC })),
    };
    let mut context = next.context;
    context.frame.rflags = 0x202;
    let space = next.space;

    image.space = space;
    image.context = context;
    files.close_on_exec();
    crate::report!("user.exec", "ok");
    Outcome::Return(Ok(0))
}
