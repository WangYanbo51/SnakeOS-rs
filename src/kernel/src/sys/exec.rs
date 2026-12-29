//! `SYS_EXEC` loads a disk ELF into a fresh address space before committing.
//! Failure leaves the old image, context and FD table untouched.
use super::{
    dispatch::{fs_errno, read_user, Outcome},
    ProcessResources,
};
use crate::{
    fs::runtime::{self, BoundedFile},
    mm::address_space::AddressSpace,
    task::user::{Image, UserThread},
};
use alloc::vec::Vec;
use snake_user_abi::{
    errno::{E2BIG, EINVAL, EISDIR, ENOEXEC, ENOMEM},
    layout::{MAX_ARGS, MAX_ARG_BYTES, MAX_PATH, MAX_USER_IMAGE},
    Errno,
};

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

pub(super) fn exec(pid: i64, resources: &mut ProcessResources, thread: &mut UserThread) -> Outcome {
    let f = &thread.context.frame;
    let (path_addr, path_len, argv, argc) = (f.rdi, f.rsi, f.rdx, f.r10);
    let (envp, envc) = if f.rax == snake_user_abi::syscall::SYS_EXECVE {
        (f.r8, f.r9)
    } else {
        (0, 0)
    };
    if path_len == 0 || path_len > MAX_PATH as u64 {
        return Outcome::Return(Err(EINVAL));
    }
    let (bytes, ranges) = match copy_argv(&mut resources.space, argv, argc) {
        Ok(copied) => copied,
        Err(outcome) => return outcome,
    };
    let (env_bytes, env_ranges) = match copy_argv(&mut resources.space, envp, envc) {
        Ok(copied) => copied,
        Err(outcome) => return outcome,
    };
    let path = match super::dispatch::read_path(
        &mut resources.space,
        path_addr,
        path_len,
        resources.files.cwd(),
    ) {
        Ok(path) => path,
        Err(outcome) => return outcome,
    };
    let path_str = path.as_str();
    let file = match runtime::load_bytes(
        path_str,
        MAX_USER_IMAGE,
        Some(crate::task::process::account(pid).id()),
    ) {
        Ok(BoundedFile::Bytes(file)) => file,
        Ok(BoundedFile::Directory) => return Outcome::Return(Err(EISDIR)),
        Ok(BoundedFile::TooLarge) => return Outcome::Return(Err(ENOEXEC)),
        Err(e) => return Outcome::Return(Err(fs_errno(e.kind()))),
    };
    let mut refs = [&[][..]; MAX_ARGS];
    for (i, &(start, len)) in ranges.iter().take(argc as usize).enumerate() {
        refs[i] = &bytes[start..start + len];
    }
    let mut env = [&[][..]; MAX_ARGS];
    for (i, &(start, len)) in env_ranges.iter().take(envc as usize).enumerate() {
        env[i] = &env_bytes[start..start + len];
    }
    let result = replace(
        resources,
        thread,
        Image::load_env(&file, &refs[..argc as usize], &env[..envc as usize]),
    );
    if matches!(result, Outcome::Replaced) {
        use crate::task::process;
        process::reset_handlers(pid);
        process::set_name(pid, process::Name::new(path_str));
    }
    result
}

fn replace(
    resources: &mut ProcessResources,
    thread: &mut UserThread,
    prepared: Result<Image, Errno>,
) -> Outcome {
    let next = match prepared {
        Ok(next) => next,
        Err(e) => return Outcome::Return(Err(if e == ENOMEM { ENOMEM } else { ENOEXEC })),
    };
    // The owner is on the kernel root. No fallible operations after this point.
    resources.space = next.space;
    *thread = next.thread;
    resources.files.close_on_exec();
    #[cfg(feature = "selftest")]
    if super::fixtures::TRACE_DISK.load(core::sync::atomic::Ordering::Relaxed) {
        crate::report!("user.exec", "ok");
    }
    Outcome::Replaced
}

#[cfg(feature = "selftest")]
pub(super) fn test_rollback(old: &[u8], new: &[u8]) {
    use snake_user_abi::types::{F_GETFD, F_SETFD, O_CLOEXEC};
    let Image { space, mut thread } = Image::load(old, &[b"original"]).unwrap();
    let mut resources = ProcessResources {
        space,
        files: super::fd::FdTable::standard(|_, _| {}),
    };
    let rsp = thread.context.rsp;
    thread.context.frame.rax = 123;
    resources.files.fcntl(1, F_SETFD, O_CLOEXEC).unwrap();
    // Fail at the last allocation, after mapping the new PT_LOAD segments.
    let (mut space, entry) = AddressSpace::from_elf(new).unwrap();
    space.fail_next_frame = true;
    let prepared = Image::with_stack(space, entry, &[], &[]);
    assert!(matches!(
        replace(&mut resources, &mut thread, prepared),
        Outcome::Return(Err(ENOMEM))
    ));
    assert_eq!(thread.context.frame.rax, 123);
    assert_eq!(thread.context.rsp, rsp);
    let mut argc = [0; 8];
    assert_eq!(resources.space.copy_from_user(rsp, &mut argc), Ok(8));
    assert_eq!(u64::from_le_bytes(argc), 1);
    assert_eq!(resources.files.fcntl(1, F_GETFD, 0), Ok(O_CLOEXEC as i64));
    crate::report!("user.exec_rollback", "ok");
}
