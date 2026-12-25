//! Ordinary syscall errors and terminal process events are distinct.
//! Only faults while materializing an already valid user mapping are fatal.
use super::Output;
use crate::{
    mm::address_space::AddressSpace,
    task::{process, thread, user::Image},
};
use snake_user_abi::{
    errno::{EBADF, EFAULT, ENOMEM, ENOSYS},
    syscall::{SYS_EXIT, SYS_GETPID, SYS_WAIT, SYS_WRITE, SYS_YIELD},
    Errno,
};

pub(super) enum Outcome {
    Return(Result<i64, Errno>),
    Exit(i32),
    Fault(u8),
}

fn user_copy(result: Result<i64, Errno>) -> Outcome {
    match result {
        Err(ENOMEM) => Outcome::Fault(14),
        other => Outcome::Return(other),
    }
}

pub(super) fn dispatch(pid: i64, image: &mut Image, output: Output) -> Outcome {
    assert!(crate::task::sync::blocking_allowed());
    let f = &image.context.frame;
    let space = &mut image.space;
    match f.rax {
        SYS_GETPID => Outcome::Return(Ok(pid)),
        SYS_YIELD => {
            thread::yield_now();
            Outcome::Return(Ok(0))
        }
        SYS_EXIT => Outcome::Exit(f.rdi as i32),
        SYS_WAIT => user_copy(process::wait(pid, f.rdi as i64, |raw| {
            if f.rsi != 0 {
                debug_assert!(crate::task::sync::blocking_allowed());
                space.write_record(f.rsi, &raw.to_le_bytes())?;
            }
            Ok(())
        })),
        SYS_WRITE => user_copy(write(space, f.rdi as i32, f.rsi, f.rdx, output)),
        _ => {
            #[cfg(feature = "selftest")]
            super::fixtures::unknown();
            Outcome::Return(Err(ENOSYS))
        }
    }
}

// Early ASCII stdout for trusted fixtures. Limit each transfer to a
// single bounded kernel buffer until the FD and console layers arrive.
fn write(
    space: &mut AddressSpace,
    fd: i32,
    addr: u64,
    len: u64,
    output: Output,
) -> Result<i64, Errno> {
    if fd != 1 {
        return Err(EBADF);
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
