//! Ordinary syscall errors and terminal process events are distinct.
//! Only faults while materializing an already valid user mapping are fatal.
use super::{
    exec,
    fd::{FdTable, IoError},
};
use crate::{
    error::Kind,
    mm::address_space::AddressSpace,
    task::{process, thread, user::UserThread},
};
use snake_user_abi::{
    errno::{
        EEXIST, EFAULT, EFBIG, EINVAL, EIO, EISDIR, ENAMETOOLONG, ENOENT, ENOMEM, ENOSPC, ENOSYS,
        ENOTDIR, EROFS,
    },
    layout::MAX_PATH,
    syscall::*,
    types::*,
    Errno,
};

pub(super) enum Outcome {
    Park,
    Retry,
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
        Kind::Denied => snake_user_abi::errno::EACCES,
        Kind::IsDirectory => EISDIR,
        Kind::Missing => ENOENT,
        Kind::NotDirectory => ENOTDIR,
        Kind::Exhausted => ENOMEM,
        Kind::Invalid => EINVAL,
        _ => EIO,
    }
}

pub(super) fn read_path(
    space: &mut AddressSpace,
    addr: u64,
    len: u64,
    cwd: &str,
) -> Result<alloc::string::String, Outcome> {
    use snake_logic::path::{resolve, PathError};
    if len > MAX_PATH as u64 {
        return Err(Outcome::Return(Err(ENAMETOOLONG)));
    }
    if len == 0 {
        return Err(Outcome::Return(Err(EINVAL)));
    }
    let mut buf = [0; MAX_PATH];
    let bytes = &mut buf[..len as usize];
    read_user(space, addr, bytes)?;
    let raw = core::str::from_utf8(bytes).map_err(|_| Outcome::Return(Err(EINVAL)))?;
    resolve(cwd, raw).map_err(|e| {
        Outcome::Return(Err(match e {
            PathError::TooLong | PathError::ComponentTooLong => ENAMETOOLONG,
            PathError::NoMemory => ENOMEM,
            _ => EINVAL,
        }))
    })
}

fn with_path(
    space: &mut AddressSpace,
    files: &mut FdTable,
    addr: u64,
    len: u64,
    action: impl FnOnce(&str, &mut AddressSpace, &mut FdTable) -> Outcome,
) -> Outcome {
    match read_path(space, addr, len, files.cwd()) {
        Ok(path) => action(&path, space, files),
        Err(outcome) => outcome,
    }
}

pub(super) fn dispatch(
    pid: i64,
    resources: &mut super::ProcessResources,
    user: &mut UserThread,
    pool: &mut super::threads::Pool,
) -> Outcome {
    assert!(crate::task::sync::blocking_allowed());
    let f = &user.context.frame;
    let super::ProcessResources { space, files } = resources;
    #[cfg(feature = "selftest")]
    super::fixtures::record(f.rax);
    let multi = pool.multiple();
    match f.rax {
        SYS_GETRANDOM => {
            use snake_user_abi::layout::MAX_RANDOM_BYTES;
            let mut bytes = [0; MAX_RANDOM_BYTES];
            let Some(out) = bytes.get_mut(..f.rsi as usize) else {
                return Outcome::Return(Err(EINVAL));
            };
            if out.is_empty() {
                return Outcome::Return(Ok(0));
            }
            match crate::arch::cpu::hardware_random(out) {
                None => Outcome::Return(Err(ENOSYS)),
                Some(false) => Outcome::Return(Err(snake_user_abi::errno::EAGAIN)),
                Some(true) => user_copy(space.write_record(f.rdi, out).map(|_| f.rsi as i64)),
            }
        }
        SYS_GETRLIMIT | SYS_SETRLIMIT => {
            use snake_user_abi::layout::{MAX_FDS, MAX_THREADS};
            let (limit, max) = match f.rdi as u32 {
                RLIMIT_NOFILE => (&mut files.limit, MAX_FDS),
                RLIMIT_THREADS => (&mut pool.limit, MAX_THREADS),
                _ => return Outcome::Return(Err(EINVAL)),
            };
            if f.rax == SYS_GETRLIMIT {
                return Outcome::Return(Ok(*limit as i64));
            }
            if f.rsi == 0 || f.rsi > max as u64 {
                return Outcome::Return(Err(EINVAL));
            }
            *limit = f.rsi as usize;
            Outcome::Return(Ok(0))
        }
        SYS_FUTEX_WAIT => pool.futex_wait(space, f.rdi, f.rsi as u32, f.rdx as i64),
        SYS_FUTEX_WAKE => Outcome::Return(pool.futex_wake(space, f.rdi, f.rsi as u32)),
        SYS_FUTEX_CANCEL => Outcome::Return(pool.futex_cancel(f.rdi)),
        SYS_GETTID => Outcome::Return(Ok(pool.id() as i64)),
        SYS_THREAD_CREATE => Outcome::Return(pool.create(pid, space, user)),
        SYS_THREAD_JOIN => pool.join(f.rdi),
        SYS_THREAD_EXIT => pool.finish(f.rdi as u32),
        SYS_SET_TLS => {
            if f.rdi != 0 {
                if let Err(e) = space.check_output(f.rdi, 8) {
                    return Outcome::Return(Err(e));
                }
            }
            user.context.fs_base = f.rdi;
            Outcome::Return(Ok(0))
        }
        SYS_FORK | SYS_FORKPG | SYS_EXEC | SYS_EXECVE if multi => {
            Outcome::Return(Err(snake_user_abi::errno::EBUSY))
        }
        SYS_SLEEP_MS if multi => pool.sleep(f.rdi as i64),
        SYS_SIGACTION => {
            use crate::mm::address_space::Access;
            if (f.rsi == 0) != (f.rdx == 0) {
                return Outcome::Return(Err(EINVAL));
            }
            if f.rsi != 0 {
                for ptr in [f.rsi, f.rdx] {
                    if let Err(e) = space.resolve(ptr, Access::Execute) {
                        return Outcome::Return(Err(e));
                    }
                }
            }
            Outcome::Return(process::sigaction(pid, f.rdi as i32, f.rsi, f.rdx))
        }
        SYS_SIGMASK => Outcome::Return(process::sigmask(pid, f.rdi)),
        SYS_SIGRETURN => {
            if let Err(e) = user.restore_handler() {
                return Outcome::Return(Err(e));
            }
            process::finish_handler(pid);
            Outcome::Replaced
        }
        SYS_KILL => Outcome::Return(process::kill(pid, f.rdi as i64)),
        SYS_SLEEP_MS => Outcome::Return(process::sleep_ms(pid, f.rdi as i64)),
        SYS_FORK | SYS_FORKPG => Outcome::Return(super::fork(
            pool.limit,
            (f.rax == SYS_FORKPG).then_some(f.rdi as i64),
            pid,
            resources,
            user,
        )),
        SYS_SETSID => Outcome::Return(process::setsid(pid, files.terminal)),
        SYS_GETPGID => Outcome::Return(Ok(process::getpgid(pid))),
        SYS_TCSETPGRP => Outcome::Return(process::foreground(pid, f.rdi as i64)),
        SYS_SIGNAL => Outcome::Return(process::signal(pid, f.rdi as i64, f.rsi as i32)),
        SYS_TRY_WAIT => match process::try_wait(pid, f.rdi as i64, |raw| {
            if f.rsi != 0 {
                space.write_record(f.rsi, &raw.to_le_bytes())?;
            }
            Ok(())
        }) {
            Ok(Some(child)) => Outcome::Return(Ok(child)),
            Ok(None) => Outcome::Killed,
            Err(e) => user_copy(Err(e)),
        },
        SYS_BRK => Outcome::Return(space.brk(f.rdi)),
        SYS_MMAP => Outcome::Return(space.mmap(f.rdi, f.rsi, f.rdx as u32, f.r10 as u32)),
        SYS_MUNMAP => Outcome::Return(space.replace(f.rdi, f.rsi, None).map(|_| 0)),
        SYS_GETPID => Outcome::Return(Ok(pid)),
        SYS_GETUID | SYS_GETGID => Outcome::Return(Ok(process::account(pid).id() as i64)),
        SYS_SETUID if multi => Outcome::Return(Err(snake_user_abi::errno::EBUSY)),
        SYS_SETUID => Outcome::Return(process::set_uid(pid, f.rdi as u32).map(|changed| {
            if changed {
                files.drop_privileged();
            }
            0
        })),
        SYS_CHMOD | SYS_CHOWN => with_path(space, files, f.rdi, f.rsi, |path, _, _| {
            use crate::fs::runtime::{update, Update};
            let change = if f.rax == SYS_CHMOD {
                Update::Mode(f.rdx as u32)
            } else {
                Update::Owner(f.rdx as u32, f.r10 as u32)
            };
            Outcome::Return(
                update(process::account(pid).id(), path, change)
                    .map(|_| 0)
                    .map_err(|e| fs_errno(e.kind())),
            )
        }),
        SYS_YIELD => {
            thread::yield_now();
            Outcome::Return(Ok(0))
        }
        SYS_EXIT => Outcome::Exit(f.rdi as i32),
        SYS_WAIT => match process::wait_inner(pid, f.rdi as i64, multi, |raw| {
            if f.rsi != 0 {
                debug_assert!(crate::task::sync::blocking_allowed());
                space.write_record(f.rsi, &raw.to_le_bytes())?;
            }
            Ok(())
        }) {
            Ok(Some(0)) => Outcome::Retry,
            Ok(Some(child)) => {
                #[cfg(feature = "selftest")]
                super::fixtures::sample_wait();
                Outcome::Return(Ok(child))
            }
            Ok(None) => Outcome::Killed,
            Err(e) => user_copy(Err(e)),
        },
        SYS_CHDIR => {
            let path = match read_path(space, f.rdi, f.rsi, files.cwd()) {
                Ok(p) => p,
                Err(o) => return o,
            };
            Outcome::Return(
                match crate::fs::runtime::user_stat(process::account(pid).id(), &path, true) {
                    Ok(info) if info.kind == crate::fs::vfs::FileKind::Directory => {
                        files.cwd = path;
                        Ok(0)
                    }
                    Ok(_) => Err(ENOTDIR),
                    Err(e) => Err(fs_errno(e.kind())),
                },
            )
        }
        SYS_GETCWD => {
            let path = files.cwd().as_bytes();
            if f.rsi < path.len() as u64 {
                return Outcome::Return(Err(snake_user_abi::errno::E2BIG));
            }
            user_copy(space.write_record(f.rdi, path).map(|_| path.len() as i64))
        }
        SYS_OPEN => with_path(space, files, f.rdi, f.rsi, |path, _, files| {
            Outcome::Return(
                files
                    .open(process::account(pid), path, f.rdx as u32)
                    .map(i64::from),
            )
        }),
        SYS_MKDIR | SYS_UNLINK => with_path(space, files, f.rdi, f.rsi, |path, _, _| {
            use crate::fs::runtime;
            let op = if f.rax == SYS_MKDIR {
                runtime::user_mkdir
            } else {
                runtime::user_unlink
            };
            Outcome::Return(
                op(process::account(pid).id(), path)
                    .map(|_| 0)
                    .map_err(|e| fs_errno(e.kind())),
            )
        }),
        SYS_PIPE | SYS_CHANNEL => io(files.pair(f.rax == SYS_CHANNEL, f.rsi as u32, space, f.rdi)),
        SYS_POLL if multi => {
            let timeout = f.rdx as i64;
            if timeout < -1 || (f.rsi == 0 && timeout < 0) {
                return Outcome::Return(Err(EINVAL));
            }
            match poll(pid, files, space, f.rdi, f.rsi, 0) {
                Outcome::Return(Ok(0)) if pool.poll_pending(timeout) => Outcome::Retry,
                result => result,
            }
        }
        SYS_POLL => poll(pid, files, space, f.rdi, f.rsi, f.rdx as i64),
        SYS_FSYNC => Outcome::Return(files.sync(f.rdi as i32)),
        SYS_TIME_MS => Outcome::Return(match f.rdi as u32 {
            CLOCK_MONOTONIC => Ok((crate::task::time::uptime_us() / 1000) as i64),
            CLOCK_REALTIME => crate::task::time::unix_seconds()
                .map(|t| t * 1000)
                .ok_or(ENOSYS),
            _ => Err(EINVAL),
        }),
        SYS_IOCTL => io(files.ioctl(pid, f.rdi as i32, f.rsi as u32, f.rdx, space)),
        SYS_FSTAT => stat(space, f.rsi, files.metadata(f.rdi as i32)),
        SYS_READDIR => with_path(space, files, f.rdi, f.rsi, |path, space, _| {
            readdir(process::account(pid).id(), space, path, f.rdx, f.r10, f.r8)
        }),
        SYS_LINK | SYS_RENAME => with_path(space, files, f.rdi, f.rsi, |old, space, files| {
            with_path(space, files, f.rdx, f.r10, |new, _, _| {
                Outcome::Return(
                    crate::fs::runtime::change_name(
                        process::account(pid).id(),
                        old,
                        new,
                        f.rax == SYS_RENAME,
                    )
                    .map(|_| 0)
                    .map_err(|e| fs_errno(e.kind())),
                )
            })
        }),
        SYS_FLOCK => Outcome::Return(files.flock(f.rdi as i32, f.rsi as u32)),
        SYS_MMAP_FILE => {
            Outcome::Return(files.map_file(space, f.rdi as i32, f.rsi, f.rdx, f.r10 as u32))
        }
        SYS_STATX => with_path(space, files, f.rdi, f.rsi, |path, space, _| {
            let (mount, info, perms) =
                match crate::fs::runtime::statx(process::account(pid).id(), path) {
                    Ok(v) => v,
                    Err(e) => return Outcome::Return(Err(fs_errno(e.kind()))),
                };
            let kind = file_type(info.kind);
            let mode = perms.mode;
            let mut bytes = [0; 40];
            bytes[..8].copy_from_slice(&info.size.to_le_bytes());
            bytes[8..16].copy_from_slice(&info.inode.to_le_bytes());
            bytes[16..20].copy_from_slice(&mount.to_le_bytes());
            bytes[20..24].copy_from_slice(&kind.to_le_bytes());
            bytes[24..28].copy_from_slice(&mode.to_le_bytes());
            bytes[28..32].copy_from_slice(&perms.uid.to_le_bytes());
            bytes[32..36].copy_from_slice(&perms.gid.to_le_bytes());
            user_copy(space.write_record(f.rdx, &bytes).map(|_| 0))
        }),
        SYS_STAT => with_path(space, files, f.rdi, f.rsi, |path, space, _| {
            let info = crate::fs::runtime::path_info(process::account(pid).id(), path)
                .map(|(s, mode)| (s.size, file_type(s.kind), mode))
                .map_err(|e| fs_errno(e.kind()));
            stat(space, f.rdx, info)
        }),
        SYS_CLOSE => Outcome::Return(files.close(f.rdi as i32)),
        SYS_DUP2 => Outcome::Return(files.dup2(f.rdi as i32, f.rsi as i32)),
        SYS_FCNTL => Outcome::Return(files.fcntl(f.rdi as i32, f.rsi as u32, f.rdx as u32)),
        SYS_LSEEK => Outcome::Return(files.seek(f.rdi as i32, f.rsi as i64, f.rdx as u32)),
        SYS_EXEC | SYS_EXECVE => exec::exec(pid, resources, user),
        SYS_SHM_CREATE => Outcome::Return(files.shm_create(f.rdi)),
        SYS_SEND_FD | SYS_RECV_FD | SYS_READ | SYS_WRITE => {
            let fd = f.rdi as i32;
            let result = if matches!(f.rax, SYS_SEND_FD | SYS_RECV_FD) {
                files.pass_fd(
                    pid,
                    multi,
                    fd,
                    (f.rax == SYS_SEND_FD).then_some(f.rsi as i32),
                )
            } else if f.rax == SYS_READ {
                files.read(multi, pid, fd, space, f.rsi, f.rdx)
            } else {
                files.write(multi, pid, fd, space, f.rsi, f.rdx)
            };
            match result {
                Err(IoError::File(snake_user_abi::errno::EAGAIN))
                    if multi
                        && files
                            .fcntl(fd, F_GETFL, 0)
                            .is_ok_and(|flags| flags as u32 & O_NONBLOCK == 0) =>
                {
                    Outcome::Retry
                }
                other => io(other),
            }
        }
        _ => {
            #[cfg(feature = "selftest")]
            super::fixtures::unknown();
            Outcome::Return(Err(ENOSYS))
        }
    }
}

fn file_type(kind: crate::fs::vfs::FileKind) -> u32 {
    use crate::fs::vfs::FileKind;
    match kind {
        FileKind::Directory => FT_DIR,
        FileKind::Device(_) => FT_CHARDEV,
        FileKind::File => FT_FILE,
    }
}

fn readdir(
    uid: u32,
    space: &mut AddressSpace,
    path: &str,
    start: u64,
    out: u64,
    count: u64,
) -> Outcome {
    if count == 0 {
        return Outcome::Return(Ok(0));
    }
    let entries = match crate::fs::runtime::list_dir(uid, path) {
        Ok(entries) => entries,
        Err(e) => return Outcome::Return(Err(fs_errno(e.kind()))),
    };
    let mut done = 0;
    for entry in entries
        .iter()
        .skip(start as usize)
        .take(count.min(64) as usize)
    {
        let mut record = [0u8; core::mem::size_of::<Dirent>()];
        let n = entry.name.len();
        if n > snake_user_abi::layout::MAX_NAME {
            return Outcome::Return(Err(ENAMETOOLONG));
        }
        record[..8].copy_from_slice(&entry.size.to_le_bytes());
        record[8..12].copy_from_slice(&file_type(entry.kind).to_le_bytes());
        record[12..16].copy_from_slice(&(n as u32).to_le_bytes());
        record[16..16 + n].copy_from_slice(entry.name.as_bytes());
        let result = out
            .checked_add(done * record.len() as u64)
            .ok_or(EFAULT)
            .and_then(|addr| space.write_record(addr, &record));
        if let Err(e) = result {
            if done == 0 || e == ENOMEM {
                return user_copy(Err(e));
            }
            break;
        }
        done += 1;
    }
    Outcome::Return(Ok(done as i64))
}

fn mode_for(kind: u32) -> u32 {
    match kind {
        FT_FILE => MODE_FILE,
        FT_DIR => MODE_DIR,
        FT_CHARDEV => MODE_CHARDEV,
        FT_PIPE => MODE_PIPE,
        _ => 0,
    }
}

fn stat(
    space: &mut AddressSpace,
    out: u64,
    info: Result<(u64, u32, Option<u32>), Errno>,
) -> Outcome {
    let (size, kind, mode) = match info {
        Ok(v) => v,
        Err(e) => return Outcome::Return(Err(e)),
    };
    let mode = mode.unwrap_or_else(|| mode_for(kind));
    // VFS currently exposes no modification time. ABI v1 uses zero for unknown.
    let mut bytes = [0; 24];
    bytes[..8].copy_from_slice(&size.to_le_bytes());
    bytes[16..20].copy_from_slice(&kind.to_le_bytes());
    bytes[20..].copy_from_slice(&mode.to_le_bytes());
    user_copy(space.write_record(out, &bytes).map(|_| 0))
}

fn poll(
    pid: i64,
    files: &FdTable,
    space: &mut AddressSpace,
    addr: u64,
    n: u64,
    timeout: i64,
) -> Outcome {
    use crate::task::time;
    use snake_user_abi::layout::MAX_FDS;
    if n > MAX_FDS as u64 || timeout < -1 || (n == 0 && timeout < 0) {
        return Outcome::Return(Err(EINVAL));
    }
    let mut bytes = [0; MAX_FDS * 8];
    let bytes = &mut bytes[..n as usize * 8];
    if n != 0 {
        if let Err(outcome) = read_user(space, addr, bytes) {
            return outcome;
        }
        if let Err(e) = space.check_output(addr, bytes.len()) {
            return user_copy(Err(e));
        }
    }
    let entries = bytes.as_chunks_mut::<8>().0;
    let pump = entries
        .iter()
        .any(|e| files.needs_pump(i32::from_le_bytes(e[..4].try_into().unwrap())));
    let start = time::uptime_us() / 1000;
    loop {
        let seen = process::POLL.snapshot();
        let mut count = 0;
        for entry in &mut *entries {
            let fd = i32::from_le_bytes(entry[..4].try_into().unwrap());
            let events = u16::from_le_bytes([entry[4], entry[5]]);
            let ready = files.ready(pid, fd, events);
            entry[6..].copy_from_slice(&ready.to_le_bytes());
            count += i64::from(ready != 0);
        }
        let remaining = (timeout as u64).saturating_sub(time::uptime_us() / 1000 - start);
        if count != 0 || remaining == 0 {
            for (i, entry) in entries.iter().enumerate() {
                if let Err(e) = space.write_record(addr + 8 * i as u64 + 6, &entry[6..]) {
                    return user_copy(Err(e));
                }
            }
            return Outcome::Return(Ok(count));
        }
        if process::killed(pid) {
            return Outcome::Killed;
        }
        let delay = if pump {
            Some(remaining.min(10))
        } else {
            (timeout >= 0).then_some(remaining)
        };
        if let Err(e) = process::POLL.wait(pid, seen, delay) {
            return Outcome::Return(Err(e));
        }
    }
}
