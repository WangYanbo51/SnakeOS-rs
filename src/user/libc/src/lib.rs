//! Minimal SnakeOS user runtime and typed syscall wrappers.
#![no_std]
pub mod env;
pub mod sync;
pub mod thread;
pub use env::Environment;

/// Compare argv[1] without retaining a reference into the startup stack.
///
/// # Safety
/// Pass the unmodified stack pointer supplied to the ELF entry point.
pub unsafe fn first_arg_is(stack: *const u8, arg: &[u8]) -> bool {
    let words = stack.cast::<u64>();
    // SAFETY: the initial stack contains argc followed by argc valid C strings.
    unsafe {
        if words.is_null() || words.read() < 2 {
            return false;
        }
        let ptr = words.add(2).read() as *const core::ffi::c_char;
        !ptr.is_null() && core::ffi::CStr::from_ptr(ptr).to_bytes() == arg
    }
}

pub use snake_user_abi as abi;
pub use snake_user_abi::{errno, layout, status, syscall, types, Errno};

// Most early calls need at most three arguments; exec also uses r10.
// SAFETY: callers must validate any pointer and its lifetime for the call.
unsafe fn call(nr: u64, a: u64, b: u64, c: u64) -> Result<u64, Errno> {
    // SAFETY: same contract, zero fourth register argument.
    unsafe { call4(nr, a, b, c, 0) }
}

unsafe fn call4(nr: u64, a: u64, b: u64, c: u64, d: u64) -> Result<u64, Errno> {
    unsafe { call5(nr, a, b, c, d, 0) }
}

unsafe fn call5(nr: u64, a: u64, b: u64, c: u64, d: u64, e: u64) -> Result<u64, Errno> {
    unsafe { call6(nr, [a, b, c, d, e, 0]) }
}

unsafe fn call6(nr: u64, [a, b, c, d, e, f]: [u64; 6]) -> Result<u64, Errno> {
    let result: i64;
    core::arch::asm!("syscall", inlateout("rax") nr=>result,
        in("rdi") a,in("rsi") b,in("rdx") c,in("r10") d,in("r8") e,in("r9") f,
        lateout("rcx") _,lateout("r11") _,options(nostack));
    errno::check(result)
}

pub fn chdir(path: &[u8]) -> Result<(), Errno> {
    unsafe {
        call(
            syscall::SYS_CHDIR,
            path.as_ptr() as u64,
            path.len() as u64,
            0,
        )
    }
    .map(|_| ())
}

/// Returns the byte count, without a trailing NUL.
pub fn getcwd(buf: &mut [u8]) -> Result<usize, Errno> {
    unsafe {
        call(
            syscall::SYS_GETCWD,
            buf.as_mut_ptr() as u64,
            buf.len() as u64,
            0,
        )
    }
    .map(|v| v as usize)
}

pub fn getpid() -> Result<u64, Errno> {
    // SAFETY: scalar return, no arguments.
    unsafe { call(syscall::SYS_GETPID, 0, 0, 0) }
}

pub fn getuid() -> Result<u32, Errno> {
    // SAFETY: no arguments.
    unsafe { call(syscall::SYS_GETUID, 0, 0, 0) }.map(|id| id as u32)
}

pub fn getgid() -> Result<u32, Errno> {
    // SAFETY: no arguments.
    unsafe { call(syscall::SYS_GETGID, 0, 0, 0) }.map(|id| id as u32)
}

/// Dropping to guest is irreversible and closes privileged descriptors.
pub fn setuid(uid: u32) -> Result<(), Errno> {
    // SAFETY: scalar argument only.
    unsafe { call(syscall::SYS_SETUID, uid as u64, 0, 0) }.map(|_| ())
}

/// Request termination. A successful self-kill does not return.
pub fn kill(pid: i64) -> Result<(), Errno> {
    // SAFETY: signed scalar argument.
    unsafe { call(syscall::SYS_KILL, pid as u64, 0, 0) }.map(|_| ())
}

pub fn sleep_ms(ms: i64) -> Result<(), Errno> {
    // SAFETY: signed scalar argument.
    unsafe { call(syscall::SYS_SLEEP_MS, ms as u64, 0, 0) }.map(|_| ())
}

pub fn yield_now() -> Result<(), Errno> {
    // SAFETY: no arguments or user buffers.
    unsafe { call(syscall::SYS_YIELD, 0, 0, 0) }.map(|_| ())
}

/// Block for a particular child or -1 for any child. A null status pointer
/// discards the encoded exit status.
pub fn wait(pid: i64, status: Option<&mut i32>) -> Result<i64, Errno> {
    let ptr = status.map_or(0, |slot| slot as *mut i32 as u64);
    // SAFETY: the optional exclusive borrow is valid until the call returns.
    unsafe { call(syscall::SYS_WAIT, pid as u64, ptr, 0) }.map(|child| child as i64)
}

/// Duplicate the calling process. The child observes zero.
pub fn fork() -> Result<i64, Errno> {
    // SAFETY: single-threaded ABI, scalar result.
    unsafe { call(syscall::SYS_FORK, 0, 0, 0) }.map(|v| v as i64)
}

/// # Safety
/// Shrinking the break invalidates every pointer into the removed pages.
pub unsafe fn brk(addr: u64) -> Result<u64, Errno> {
    unsafe { call(syscall::SYS_BRK, addr, 0, 0) }
}

/// # Safety
/// MAP_FIXED replaces any existing mappings in the requested interval.
/// Synchronize access to shared memory across processes.
pub unsafe fn mmap(addr: u64, len: u64, prot: u32, flags: u32) -> Result<u64, Errno> {
    unsafe { call4(syscall::SYS_MMAP, addr, len, prot as u64, flags as u64) }
}

/// # Safety
/// No outstanding references may point into the unmapped range.
pub unsafe fn munmap(addr: u64, len: u64) -> Result<(), Errno> {
    unsafe { call(syscall::SYS_MUNMAP, addr, len, 0) }.map(|_| ())
}

pub fn read(fd: i32, bytes: &mut [u8]) -> Result<usize, Errno> {
    // SAFETY: exclusive output buffer for the duration of the call.
    unsafe { read_raw(fd, bytes.as_mut_ptr() as u64, bytes.len() as u64) }
}

/// # Safety
/// The caller must permit writes to every accessible byte in the range.
pub unsafe fn read_raw(fd: i32, addr: u64, len: u64) -> Result<usize, Errno> {
    unsafe { call(syscall::SYS_READ, fd as u64, addr, len) }.map(|n| n as usize)
}

/// Read one complete /dev/input record. Nonblocking reads propagate EAGAIN.
pub fn read_event(fd: i32) -> Result<types::InputEvent, Errno> {
    let mut event = core::mem::MaybeUninit::<types::InputEvent>::uninit();
    let size = core::mem::size_of::<types::InputEvent>();
    // SAFETY: the entire output object is writable and exclusively borrowed.
    let n = unsafe { read_raw(fd, event.as_mut_ptr() as u64, size as u64) }?;
    if n != size {
        return Err(errno::EIO);
    }
    // SAFETY: the repr(C) record contains only integer fields. Every byte
    // was initialized, and every bit pattern is valid.
    Ok(unsafe { event.assume_init() })
}

/// Open a file or device. The FAT32 user mount is read-only.
pub fn open(path: &[u8], flags: u32) -> Result<i32, Errno> {
    // SAFETY: the path slice stays alive throughout the syscall.
    unsafe {
        call(
            syscall::SYS_OPEN,
            path.as_ptr() as u64,
            path.len() as u64,
            flags as u64,
        )
    }
    .map(|fd| fd as i32)
}

pub fn readdir(path: &[u8], start: u64, entries: &mut [types::Dirent]) -> Result<usize, Errno> {
    // SAFETY: path and the output slice remain valid for the call.
    unsafe {
        call5(
            syscall::SYS_READDIR,
            path.as_ptr() as u64,
            path.len() as u64,
            start,
            entries.as_mut_ptr() as u64,
            entries.len() as u64,
        )
    }
    .map(|n| n as usize)
}

/// Set the nine owner/group/other access bits on a mutable inode.
pub fn chmod(path: &[u8], mode: u32) -> Result<(), Errno> {
    // SAFETY: the path remains readable throughout this call.
    unsafe {
        call(
            syscall::SYS_CHMOD,
            path.as_ptr() as u64,
            path.len() as u64,
            mode as u64,
        )
    }
    .map(|_| ())
}

pub fn chown(path: &[u8], uid: u32, gid: u32) -> Result<(), Errno> {
    // SAFETY: the path remains readable throughout this call.
    unsafe {
        call4(
            syscall::SYS_CHOWN,
            path.as_ptr() as u64,
            path.len() as u64,
            uid as u64,
            gid as u64,
        )
    }
    .map(|_| ())
}

pub fn mkdir(path: &[u8]) -> Result<(), Errno> {
    // SAFETY: the path slice stays alive throughout the syscall.
    unsafe {
        call(
            syscall::SYS_MKDIR,
            path.as_ptr() as u64,
            path.len() as u64,
            0,
        )
    }
    .map(|_| ())
}

pub fn unlink(path: &[u8]) -> Result<(), Errno> {
    // SAFETY: the path slice stays alive throughout the syscall.
    unsafe {
        call(
            syscall::SYS_UNLINK,
            path.as_ptr() as u64,
            path.len() as u64,
            0,
        )
    }
    .map(|_| ())
}

pub fn close(fd: i32) -> Result<(), Errno> {
    // SAFETY: scalar arguments only.
    unsafe { call(syscall::SYS_CLOSE, fd as u64, 0, 0) }.map(|_| ())
}

pub fn dup2(old: i32, new: i32) -> Result<i32, Errno> {
    // SAFETY: scalar arguments only.
    unsafe { call(syscall::SYS_DUP2, old as u64, new as u64, 0) }.map(|n| n as i32)
}

pub fn fcntl(fd: i32, cmd: u32, arg: u32) -> Result<u32, Errno> {
    // SAFETY: all ABI v1 commands take scalar arguments.
    unsafe { call(syscall::SYS_FCNTL, fd as u64, cmd as u64, arg as u64) }.map(|n| n as u32)
}

pub fn lseek(fd: i32, offset: i64, whence: u32) -> Result<i64, Errno> {
    // SAFETY: scalar arguments only.
    unsafe { call(syscall::SYS_LSEEK, fd as u64, offset as u64, whence as u64) }.map(|n| n as i64)
}

pub fn write(fd: i32, bytes: &[u8]) -> Result<usize, Errno> {
    // SAFETY: the kernel reads at most this slice during the call.
    unsafe {
        call(
            syscall::SYS_WRITE,
            fd as u64,
            bytes.as_ptr() as u64,
            bytes.len() as u64,
        )
    }
    .map(|n| n as usize)
}

/// Replace the current process image from a disk ELF. Success never returns;
/// failure leaves the current image and descriptors unchanged.
pub fn exec(path: &[u8], argv: &[&[u8]]) -> Result<(), Errno> {
    execute(path, argv, None)
}

pub fn execve(path: &[u8], argv: &[&[u8]], env: &Environment) -> Result<(), Errno> {
    execute(path, argv, Some(env))
}

fn execute(path: &[u8], argv: &[&[u8]], env: Option<&Environment>) -> Result<(), Errno> {
    if argv.len() >= layout::MAX_ARGS {
        return Err(errno::E2BIG);
    }
    // ABI argv strings are NUL-terminated. Pack slices into one bounded
    // buffer that lives until the syscall returns.
    let mut storage = [0u8; layout::MAX_ARG_BYTES];
    let mut ptrs = [0u64; layout::MAX_ARGS];
    let mut used = 0usize;
    for (slot, arg) in ptrs.iter_mut().zip(argv.iter()) {
        if arg.contains(&0) {
            return Err(errno::EINVAL);
        }
        if used + arg.len() + 1 > storage.len() {
            return Err(errno::E2BIG);
        }
        let start = used;
        storage[start..start + arg.len()].copy_from_slice(arg);
        used += arg.len();
        storage[used] = 0;
        used += 1;
        *slot = storage.as_ptr() as u64 + start as u64;
    }
    let argp = if argv.is_empty() {
        0
    } else {
        ptrs.as_ptr() as u64
    };
    if let Some(env) = env {
        let mut entries = [0u64; layout::MAX_ARGS];
        let mut n = 0;
        for entry in env.iter() {
            entries[n] = entry.as_ptr() as u64;
            n += 1;
        }
        // SAFETY: both pointer vectors reference live NUL-terminated strings.
        return unsafe {
            call6(
                syscall::SYS_EXECVE,
                [
                    path.as_ptr() as u64,
                    path.len() as u64,
                    argp,
                    argv.len() as u64,
                    entries.as_ptr() as u64,
                    n as u64,
                ],
            )
        }
        .map(|_| ());
    }
    // SAFETY: ptrs and storage live for the duration of the syscall.
    unsafe {
        exec_raw(
            path.as_ptr() as u64,
            path.len() as u64,
            argp,
            argv.len() as u64,
        )
    }
    .map(|_| ())
}

/// Raw `SYS_EXEC` register arguments for callers testing fault/bounds rules.
///
/// # Safety
/// `path` and `argv` are raw user addresses supplied to the kernel.
pub unsafe fn exec_raw(path: u64, path_len: u64, argv: u64, argc: u64) -> Result<u64, Errno> {
    // SAFETY: forwarded verbatim to the kernel's checked user-copy path.
    unsafe { call4(syscall::SYS_EXEC, path, path_len, argv, argc) }
}

pub fn exit(code: u8) -> ! {
    // SAFETY: scalar argument. Trap if the kernel unexpectedly returns.
    unsafe {
        core::arch::asm!("syscall","ud2",in("rax") syscall::SYS_EXIT,in("rdi") code as u64,options(noreturn,nostack));
    }
}

/// Emit the ELF `_start` assembly trampoline for a Rust entry function.
///
/// The kernel enters user images with `rsp % 16 == 0` (psABI `_start` entry
/// convention), whereas a normal `extern "C"` Rust function expects
/// `rsp % 16 == 8` at function entry (`call` pushes an 8-byte return address).
/// The trampoline saves the initial stack pointer in `rdi`, aligns `rsp` down
/// to 16 bytes, calls `$entry` (whose signature must be
/// `extern "C" fn(*const u8) -> !`), and parks the CPU if it ever returns.
///
/// ```ignore
/// snake_user_libc::entry!(rust_main);
/// extern "C" fn rust_main(initial_stack: *const u8) -> ! { loop {} }
/// ```
#[macro_export]
macro_rules! entry {
    ($entry:path) => {
        core::arch::global_asm!(
            ".section .text._start,\"ax\",@progbits",
            ".global _start",
            ".type _start,@function",
            "_start:",
            "mov rdi, rsp",
            "and rsp, -16",
            "call {func}",
            "2:",
            "pause",
            "jmp 2b",
            func = sym $entry,
        );
    };
}

/// Stand-in for a user program until it can make syscalls. Keep the panic
/// handler in the binary so real programs can choose their own policy.
#[macro_export]
macro_rules! placeholder {
    () => {
        const _: () = assert!($crate::layout::USER_BASE == 0x40_0000);

        #[panic_handler]
        fn panic(_: &core::panic::PanicInfo) -> ! {
            park()
        }

        $crate::entry!(rust_main);

        extern "C" fn rust_main(_initial_stack: *const u8) -> ! {
            park()
        }

        fn park() -> ! {
            loop {
                core::hint::spin_loop();
            }
        }
    };
}

pub fn stat(path: &[u8]) -> Result<types::Stat, Errno> {
    let mut value = core::mem::MaybeUninit::uninit();
    let out = value.as_mut_ptr() as u64;
    // SAFETY: all buffers live until return. Success initializes the entire record.
    unsafe {
        call(
            syscall::SYS_STAT,
            path.as_ptr() as u64,
            path.len() as u64,
            out,
        )?;
        Ok(value.assume_init())
    }
}

fn two_paths(nr: u64, old: &[u8], new: &[u8]) -> Result<(), Errno> {
    // SAFETY: both readable slices remain live for the call.
    unsafe {
        call4(
            nr,
            old.as_ptr() as u64,
            old.len() as u64,
            new.as_ptr() as u64,
            new.len() as u64,
        )
    }
    .map(|_| ())
}

pub fn link(old: &[u8], new: &[u8]) -> Result<(), Errno> {
    two_paths(syscall::SYS_LINK, old, new)
}
pub fn rename(old: &[u8], new: &[u8]) -> Result<(), Errno> {
    two_paths(syscall::SYS_RENAME, old, new)
}
pub fn flock(fd: i32, mode: u32) -> Result<(), Errno> {
    // SAFETY: scalar arguments only.
    unsafe { call(syscall::SYS_FLOCK, fd as u64, mode as u64, 0) }.map(|_| ())
}

/// Map a private file snapshot or shared pages from shm_create.
/// The mapping remains valid after close, until munmap or image replacement.
pub fn mmap_file(fd: i32, offset: u64, len: u64, prot: u32) -> Result<u64, Errno> {
    // SAFETY: the kernel selects an unused range.
    unsafe { call4(syscall::SYS_MMAP_FILE, fd as u64, offset, len, prot as u64) }
}

pub fn statx(path: &[u8]) -> Result<types::Statx, Errno> {
    let mut value = core::mem::MaybeUninit::uninit();
    let out = value.as_mut_ptr() as u64;
    // SAFETY: all buffers live until return. Success initializes the entire record.
    unsafe {
        call(
            syscall::SYS_STATX,
            path.as_ptr() as u64,
            path.len() as u64,
            out,
        )?;
        Ok(value.assume_init())
    }
}

pub fn fstat(fd: i32) -> Result<types::Stat, Errno> {
    let mut value = core::mem::MaybeUninit::uninit();
    let out = value.as_mut_ptr() as u64;
    // SAFETY: all buffers live until return. Success initializes the entire record.
    unsafe {
        call(syscall::SYS_FSTAT, fd as u64, out, 0)?;
        Ok(value.assume_init())
    }
}

pub fn pipe(flags: u32) -> Result<types::PipeFds, Errno> {
    fd_pair(syscall::SYS_PIPE, flags)
}

/// Both ends support read/write. Each nonempty write sends one message.
pub fn channel(flags: u32) -> Result<[i32; 2], Errno> {
    fd_pair(syscall::SYS_CHANNEL, flags)
}

/// Queue a reference to an open file or shared memory without consuming it.
pub fn send_fd(channel: i32, fd: i32) -> Result<(), Errno> {
    // SAFETY: scalar arguments only.
    unsafe { call(syscall::SYS_SEND_FD, channel as u64, fd as u64, 0) }.map(|_| ())
}

/// Receive the next descriptor record with CLOEXEC set.
pub fn recv_fd(channel: i32) -> Result<i32, Errno> {
    // SAFETY: scalar arguments only.
    unsafe { call(syscall::SYS_RECV_FD, channel as u64, 0, 0) }.map(|fd| fd as i32)
}

/// Create a page-aligned shared object. Map it with mmap_file.
pub fn shm_create(len: u64) -> Result<i32, Errno> {
    // SAFETY: scalar arguments only.
    unsafe { call(syscall::SYS_SHM_CREATE, len, 0, 0) }.map(|fd| fd as i32)
}

fn fd_pair(nr: u64, flags: u32) -> Result<[i32; 2], Errno> {
    let mut value = core::mem::MaybeUninit::uninit();
    let out = value.as_mut_ptr() as u64;
    // SAFETY: all buffers live until return. Success initializes the entire record.
    unsafe {
        call(nr, out, flags as u64, 0)?;
        Ok(value.assume_init())
    }
}

pub fn tty_size(fd: i32) -> Result<types::TtySize, Errno> {
    let mut value = core::mem::MaybeUninit::uninit();
    let out = value.as_mut_ptr() as u64;
    // SAFETY: all buffers live until return. Success initializes the entire record.
    unsafe {
        call(
            syscall::SYS_IOCTL,
            fd as u64,
            types::IOCTL_TTY_GETSIZE as u64,
            out,
        )?;
        Ok(value.assume_init())
    }
}

pub fn poll(fds: &mut [types::PollFd], timeout_ms: i64) -> Result<usize, Errno> {
    // SAFETY: the array remains exclusively borrowed during the call.
    unsafe {
        call(
            syscall::SYS_POLL,
            fds.as_mut_ptr() as u64,
            fds.len() as u64,
            timeout_ms as u64,
        )
    }
    .map(|n| n as usize)
}

pub fn fsync(fd: i32) -> Result<(), Errno> {
    // SAFETY: scalar argument.
    unsafe { call(syscall::SYS_FSYNC, fd as u64, 0, 0) }.map(|_| ())
}

pub fn time_ms(clock: u32) -> Result<u64, Errno> {
    // SAFETY: scalar argument.
    unsafe { call(syscall::SYS_TIME_MS, clock as u64, 0, 0) }
}

/// # Safety
/// All mapped bytes reached by the request, including nested buffers,
/// must permit the corresponding reads or exclusive writes for the call.
/// Unmapped addresses may be used to probe kernel EFAULT handling.
pub unsafe fn ioctl_raw(fd: i32, request: u32, arg: u64) -> Result<(), Errno> {
    unsafe { call(syscall::SYS_IOCTL, fd as u64, request as u64, arg) }.map(|_| ())
}

/// Discard pending input on the caller's console (root only).
pub fn tty_flush_input(fd: i32) -> Result<(), Errno> {
    // SAFETY: this request does not use a pointer argument.
    unsafe { ioctl_raw(fd, types::IOCTL_TTY_FLUSH_INPUT, 0) }
}

/// Bind PID 1 and its future children to a virtual console (1-based).
pub fn tty_bind(fd: i32, number: usize) -> Result<(), Errno> {
    // SAFETY: the argument is an integer, not a user pointer.
    unsafe { ioctl_raw(fd, types::IOCTL_TTY_BIND, number as u64) }
}

/// Route raw events to this input file until last close, exec or exit.
pub fn input_grab(fd: i32) -> Result<(), Errno> {
    // SAFETY: GRAB takes no pointers.
    unsafe { ioctl_raw(fd, types::IOCTL_INPUT_GRAB, 0) }
}

pub fn fb_info(fd: i32) -> Result<types::FbInfo, Errno> {
    let mut info = core::mem::MaybeUninit::uninit();
    // SAFETY: successful GETINFO initializes all four integer fields.
    unsafe {
        ioctl_raw(fd, types::IOCTL_FB_GETINFO, info.as_mut_ptr() as u64)?;
        Ok(info.assume_init())
    }
}

pub fn fb_acquire(fd: i32) -> Result<(), Errno> {
    // SAFETY: ACQUIRE takes no pointers.
    unsafe { ioctl_raw(fd, types::IOCTL_FB_ACQUIRE, 0) }
}

/// Submit a strided pixel slice. The first pixel lands at (x,y).
pub fn fb_present(
    fd: i32,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    stride: u32,
    pixels: &[u32],
) -> Result<(), Errno> {
    if width == 0
        || height == 0
        || stride < width
        || u64::from(height - 1) * u64::from(stride) + u64::from(width) > pixels.len() as u64
    {
        return Err(errno::EINVAL);
    }
    let rect = types::FbPresent {
        pixels: pixels.as_ptr() as u64,
        x,
        y,
        width,
        height,
        stride,
        reserved: 0,
    };
    // SAFETY: the checked slice and record live through this synchronous call.
    unsafe {
        ioctl_raw(
            fd,
            types::IOCTL_FB_PRESENT,
            core::ptr::from_ref(&rect) as u64,
        )
    }
}

pub fn setsid() -> Result<i64, Errno> {
    // SAFETY: only scalar arguments are passed.
    unsafe { call(syscall::SYS_SETSID, 0, 0, 0) }.map(|v| v as i64)
}
pub fn getpgid() -> Result<i64, Errno> {
    // SAFETY: only scalar arguments are passed.
    unsafe { call(syscall::SYS_GETPGID, 0, 0, 0) }.map(|v| v as i64)
}
pub fn forkpg(pgid: i64) -> Result<i64, Errno> {
    // SAFETY: only scalar arguments are passed.
    unsafe { call(syscall::SYS_FORKPG, pgid as u64, 0, 0) }.map(|v| v as i64)
}
pub fn tcsetpgrp(pgid: i64) -> Result<i64, Errno> {
    // SAFETY: only scalar arguments are passed.
    unsafe { call(syscall::SYS_TCSETPGRP, pgid as u64, 0, 0) }.map(|v| v as i64)
}
pub fn signal(target: i64, sig: i32) -> Result<i64, Errno> {
    // SAFETY: only scalar arguments are passed.
    unsafe { call(syscall::SYS_SIGNAL, target as u64, sig as u64, 0) }.map(|v| v as i64)
}
pub fn try_wait(pid: i64, status: &mut i32) -> Result<i64, Errno> {
    // SAFETY: status is writable for the duration of the call.
    unsafe {
        call(
            syscall::SYS_TRY_WAIT,
            pid as u64,
            status as *mut i32 as u64,
            0,
        )
    }
    .map(|v| v as i64)
}

/// Flags are scoped to the process and inherited by fork and exec.
pub fn tty_mode(fd: i32) -> Result<u32, Errno> {
    // SAFETY: scalar arguments and return value only.
    unsafe {
        call(
            syscall::SYS_IOCTL,
            fd as u64,
            types::IOCTL_TTY_GETMODE as u64,
            0,
        )
    }
    .map(|v| v as u32)
}

pub fn set_tty_mode(fd: i32, flags: u32) -> Result<(), Errno> {
    // SAFETY: the mode is passed by value.
    unsafe {
        call(
            syscall::SYS_IOCTL,
            fd as u64,
            types::IOCTL_TTY_SETMODE as u64,
            flags as u64,
        )
    }
    .map(|_| ())
}

pub fn sigmask(mask: u64) -> Result<u64, Errno> {
    // SAFETY: scalar argument only.
    unsafe { call(syscall::SYS_SIGMASK, mask, 0, 0) }
}

extern "C" fn signal_entry(sig: i32, handler: extern "C" fn(i32)) -> ! {
    handler(sig);
    // SAFETY: the kernel owns the suspended context. No user frame is trusted.
    let _ = unsafe { call(syscall::SYS_SIGRETURN, 0, 0, 0) };
    exit(127)
}

/// Handlers run asynchronously on the interrupted user stack. Use only
/// reentrant operations, e.g. an atomic flag. None restores the default.
pub fn sigaction(sig: i32, handler: Option<extern "C" fn(i32)>) -> Result<(), Errno> {
    let (callback, entry) = handler.map_or((0, 0), |f| {
        (f as usize as u64, signal_entry as *const () as u64)
    });
    // SAFETY: both addresses refer to static code with the specified ABI.
    unsafe { call(syscall::SYS_SIGACTION, sig as u64, callback, entry) }.map(|_| ())
}

/// Fill up to MAX_RANDOM_BYTES from the CPU, or return an explicit error.
pub fn getrandom(buf: &mut [u8]) -> Result<usize, Errno> {
    // SAFETY: exclusive output slice for the duration of the call.
    unsafe {
        call(
            syscall::SYS_GETRANDOM,
            buf.as_mut_ptr() as u64,
            buf.len() as u64,
            0,
        )
    }
    .map(|n| n as usize)
}

pub fn getrlimit(resource: u32) -> Result<usize, Errno> {
    // SAFETY: scalar arguments only.
    unsafe { call(syscall::SYS_GETRLIMIT, resource as u64, 0, 0) }.map(|n| n as usize)
}

pub fn setrlimit(resource: u32, limit: usize) -> Result<(), Errno> {
    // SAFETY: scalar arguments only.
    unsafe { call(syscall::SYS_SETRLIMIT, resource as u64, limit as u64, 0) }.map(|_| ())
}
