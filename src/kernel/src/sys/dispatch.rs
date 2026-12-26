//! Ordinary syscall errors and terminal process events are distinct.
//! Only faults while materializing an already valid user mapping are fatal.
use super::{
    exec,
    fd::{FdTable, IoError},
};
use crate::{
    error::Kind,
    mm::address_space::AddressSpace,
    task::{process, thread, user::Image},
};
use snake_user_abi::{
    errno::{
        EEXIST, EFAULT, EFBIG, EINVAL, EIO, EISDIR, ENAMETOOLONG, ENOENT, ENOMEM, ENOSPC, ENOSYS,
        ENOTDIR, EROFS,
    },
    layout::MAX_PATH,
    syscall::{
        SYS_BRK, SYS_CLOSE, SYS_DUP2, SYS_EXEC, SYS_EXIT, SYS_FCNTL, SYS_FORK, SYS_GETPID,
        SYS_KILL, SYS_LSEEK, SYS_MKDIR, SYS_MMAP, SYS_MUNMAP, SYS_OPEN, SYS_READ, SYS_SLEEP_MS,
        SYS_UNLINK, SYS_WAIT, SYS_WRITE, SYS_YIELD,
    },
    Errno,
};

pub(super) enum Outcome {
    Return(Result<i64, Errno>),
    Replaced,
    Killed,
    Exit(i32),
    Fault(u8),
}

fn io(result: Result<i64, IoError>) -> Outcome {
    match result {
        Ok(n) => Outcome::Return(Ok(n)),
        Err(IoError::File(e)) => Outcome::Return(Err(e)),
        Err(IoError::UserCopy(e)) => user_copy(Err(e)),
    }
}

fn user_copy(result: Result<i64, Errno>) -> Outcome {
    match result {
        Err(ENOMEM) => Outcome::Fault(14),
        other => Outcome::Return(other),
    }
}

// Paths and argv pointers require an exact copy, even across page boundaries.
// Only demand-zero materialization OOM terminates the caller.
pub(super) fn read_user(
    space: &mut AddressSpace,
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

pub(super) fn fs_errno(kind: Kind) -> Errno {
    match kind {
        Kind::Conflict => EEXIST,
        Kind::FileTooLarge => EFBIG,
        Kind::NoSpace => ENOSPC,
        Kind::ReadOnly => EROFS,
        Kind::IsDirectory => EISDIR,
        Kind::Missing => ENOENT,
        Kind::NotDirectory => ENOTDIR,
        Kind::Exhausted => ENOMEM,
        Kind::Invalid => EINVAL,
        _ => EIO,
    }
}

fn with_path(
    space: &mut AddressSpace,
    addr: u64,
    len: u64,
    action: impl FnOnce(&str) -> Result<i64, Errno>,
) -> Outcome {
    if len > MAX_PATH as u64 {
        return Outcome::Return(Err(ENAMETOOLONG));
    }
    if len == 0 {
        return Outcome::Return(Err(EINVAL));
    }
    let mut buf = [0; MAX_PATH];
    let path = &mut buf[..len as usize];
    if let Err(outcome) = read_user(space, addr, path) {
        return outcome;
    }
    let Ok(path) = core::str::from_utf8(path) else {
        return Outcome::Return(Err(EINVAL));
    };
    Outcome::Return(action(path))
}

pub(super) fn dispatch(pid: i64, image: &mut Image, files: &mut FdTable) -> Outcome {
    assert!(crate::task::sync::blocking_allowed());
    let f = &image.context.frame;
    let space = &mut image.space;
    match f.rax {
        SYS_KILL => Outcome::Return(process::kill(f.rdi as i64)),
        SYS_SLEEP_MS => Outcome::Return(process::sleep_ms(pid, f.rdi as i64)),
        SYS_FORK => Outcome::Return(super::fork(pid, image, files)),
        SYS_BRK => Outcome::Return(space.brk(f.rdi)),
        SYS_MMAP => Outcome::Return(space.mmap(f.rdi, f.rsi, f.rdx as u32, f.r10 as u32)),
        SYS_MUNMAP => Outcome::Return(space.replace(f.rdi, f.rsi, None).map(|_| 0)),
        SYS_GETPID => Outcome::Return(Ok(pid)),
        SYS_YIELD => {
            thread::yield_now();
            Outcome::Return(Ok(0))
        }
        SYS_EXIT => Outcome::Exit(f.rdi as i32),
        SYS_WAIT => match process::wait(pid, f.rdi as i64, |raw| {
            if f.rsi != 0 {
                debug_assert!(crate::task::sync::blocking_allowed());
                space.write_record(f.rsi, &raw.to_le_bytes())?;
            }
            Ok(())
        }) {
            Ok(Some(child)) => {
                #[cfg(feature = "selftest")]
                super::fixtures::sample_wait();
                Outcome::Return(Ok(child))
            }
            Ok(None) => Outcome::Killed,
            Err(e) => user_copy(Err(e)),
        },
        SYS_OPEN => with_path(space, f.rdi, f.rsi, |path| {
            files.open(path, f.rdx as u32).map(i64::from)
        }),
        SYS_MKDIR | SYS_UNLINK => with_path(space, f.rdi, f.rsi, |path| {
            use crate::fs::runtime;
            let op = if f.rax == SYS_MKDIR {
                runtime::user_mkdir
            } else {
                runtime::user_unlink
            };
            op(path).map(|_| 0).map_err(|e| fs_errno(e.kind()))
        }),
        SYS_CLOSE => Outcome::Return(files.close(f.rdi as i32)),
        SYS_DUP2 => Outcome::Return(files.dup2(f.rdi as i32, f.rsi as i32)),
        SYS_FCNTL => Outcome::Return(files.fcntl(f.rdi as i32, f.rsi as u32, f.rdx as u32)),
        SYS_LSEEK => Outcome::Return(files.seek(f.rdi as i32, f.rsi as i64, f.rdx as u32)),
        SYS_EXEC => exec::exec(image, files, f.rdi, f.rsi, f.rdx, f.r10),
        SYS_READ => io(files.read(pid, f.rdi as i32, space, f.rsi, f.rdx)),
        SYS_WRITE => io(files.write(f.rdi as i32, space, f.rsi, f.rdx)),
        _ => {
            #[cfg(feature = "selftest")]
            super::fixtures::unknown();
            Outcome::Return(Err(ENOSYS))
        }
    }
}
