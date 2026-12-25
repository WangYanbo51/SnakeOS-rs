//! Ordinary syscall errors and terminal process events are distinct.
//! Only faults while materializing an already valid user mapping are fatal.
use super::{exec, fd::FdTable, Output};
use crate::{
    error::Kind,
    mm::address_space::AddressSpace,
    task::{process, thread, user::Image},
};
use snake_user_abi::{
    errno::{EFAULT, EINVAL, EIO, ENAMETOOLONG, ENOENT, ENOMEM, ENOSYS, ENOTDIR},
    layout::MAX_PATH,
    syscall::{
        SYS_BRK, SYS_CLOSE, SYS_DUP2, SYS_EXEC, SYS_EXIT, SYS_FCNTL, SYS_FORK, SYS_GETPID,
        SYS_KILL, SYS_LSEEK, SYS_MMAP, SYS_MUNMAP, SYS_OPEN, SYS_READ, SYS_SLEEP_MS, SYS_WAIT,
        SYS_WRITE, SYS_YIELD,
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
        Kind::Missing => ENOENT,
        Kind::NotDirectory => ENOTDIR,
        Kind::Exhausted => ENOMEM,
        Kind::Invalid => EINVAL,
        _ => EIO,
    }
}

fn open(files: &mut FdTable, space: &mut AddressSpace, addr: u64, len: u64, flags: u32) -> Outcome {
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
    Outcome::Return(files.open(path, flags).map(i64::from))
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
        SYS_OPEN => open(files, space, f.rdi, f.rsi, f.rdx as u32),
        SYS_CLOSE => Outcome::Return(files.close(f.rdi as i32)),
        SYS_DUP2 => Outcome::Return(files.dup2(f.rdi as i32, f.rsi as i32)),
        SYS_FCNTL => Outcome::Return(files.fcntl(f.rdi as i32, f.rsi as u32, f.rdx as u32)),
        SYS_LSEEK => Outcome::Return(files.seek(f.rdi as i32, f.rsi as i64, f.rdx as u32)),
        SYS_EXEC => exec::exec(image, files, f.rdi, f.rsi, f.rdx, f.r10),
        SYS_READ => user_copy(files.read(f.rdi as i32, space, f.rsi, f.rdx)),
        SYS_WRITE => user_copy(
            files
                .writer(f.rdi as i32)
                .and_then(|output| write(space, f.rsi, f.rdx, output)),
        ),
        _ => {
            #[cfg(feature = "selftest")]
            super::fixtures::unknown();
            Outcome::Return(Err(ENOSYS))
        }
    }
}

// Early ASCII stdout for trusted fixtures. Limit each transfer to a
// single bounded kernel buffer until the console device arrives.
fn write(space: &mut AddressSpace, addr: u64, len: u64, output: Output) -> Result<i64, Errno> {
    if len == 0 {
        return Ok(0);
    }
    if addr.checked_add(len).is_none() {
        return Err(EFAULT);
    }
    let mut bytes = [0; 128];
    let count = bytes.len().min(len as usize);
    let n = space.copy_from_user(addr, &mut bytes[..count])?;
    for b in &mut bytes[..n] {
        if !b.is_ascii_graphic() && !matches!(*b, b' ' | b'\n') {
            *b = b'?';
        }
    }
    output(&bytes[..n]);
    Ok(n as i64)
}
