//! Built by mkuser.py and supplied on a separate FAT32 volume only.
//! Exercises initial FAT32 load and two successful `SYS_EXEC` replacements.
#![no_std]
#![no_main]

use snake_user_libc::{
    close, dup2, errno, exec, exec_raw, exit, fcntl, fork, getpid,
    layout::{MAX_ARGS, MAX_ARG_BYTES, MAX_PATH, USER_BASE},
    lseek, open, read, read_raw, status,
    types::*,
    wait, write, yield_now,
};

snake_user_libc::entry!(main);

mod exec_stack;
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};
static BSS: AtomicU64 = AtomicU64::new(0);
static DATA: AtomicU64 = AtomicU64::new(1234);

fn say(fd: i32, bytes: &[u8]) {
    assert_eq!(write(fd, bytes), Ok(bytes.len()));
}

fn check_file() {
    let path = b"/BIN/HELLO.ELF";
    assert_eq!(open(b"/BIN", u32::MAX), Err(errno::EISDIR));
    assert_eq!(open(b"/BIN/HELLO.ELF/x", 0), Err(errno::ENOTDIR));
    assert_eq!(open(b"/BIN/MISSING", 0), Err(errno::ENOENT));
    assert_eq!(open(b"relative", 0), Err(errno::EINVAL));
    assert_eq!(open(&[b'x'; MAX_PATH + 1], 0), Err(errno::ENAMETOOLONG));
    assert_eq!(open(path, O_APPEND), Err(errno::EINVAL));
    assert_eq!(open(path, O_WRONLY), Err(errno::EROFS));
    assert_eq!(open(path, O_TRUNC | O_RDWR), Err(errno::EROFS));
    assert_eq!(open(path, O_CLOEXEC | O_NONBLOCK), Ok(5));
    assert_eq!(fcntl(5, F_GETFD, 0), Ok(O_CLOEXEC));
    assert_eq!(fcntl(5, F_GETFL, 0), Ok(O_NONBLOCK));
    assert_eq!(write(5, b"x"), Err(errno::EBADF));
    assert_eq!(dup2(5, 6), Ok(6));
    let mut buf = [0; 2];
    // SAFETY: null is intentionally unmapped. Failed copyout must not consume data.
    assert_eq!(unsafe { read_raw(5, 0, 1) }, Err(errno::EFAULT));
    assert_eq!(read(6, &mut buf), Ok(2));
    assert_eq!(&buf, b"\x7fE");
    assert_eq!(lseek(5, 0, SEEK_CUR), Ok(2));
    assert_eq!(open(b"/BIN/../BIN//HELLO.ELF", 0), Ok(7));
    assert_eq!(lseek(7, 0, SEEK_CUR), Ok(0));
    assert!(lseek(7, -1, SEEK_END).unwrap() > 0);
    assert_eq!(read(7, &mut buf), Ok(1));
    assert_eq!(read(7, &mut buf), Ok(0));
    close(7).unwrap();
}

fn initial_stage() -> ! {
    let pid = getpid().unwrap();
    assert!(pid > 1);
    assert_eq!(yield_now(), Ok(()));
    assert_eq!(getpid(), Ok(pid));
    assert_eq!(dup2(1, 3), Ok(3));
    assert_eq!(fcntl(3, F_SETFD, O_CLOEXEC), Ok(0));
    assert_eq!(dup2(1, 4), Ok(4));

    assert_eq!(exec(b"/BIN/NOPE.ELF", &[b"x"]), Err(errno::ENOENT));
    assert_eq!(exec(b"/BIN", &[b"x"]), Err(errno::EISDIR));
    assert_eq!(exec(b"/BIN/../BIN", &[b"x"]), Err(errno::EISDIR));
    assert_eq!(exec(b"BIN/HELLO.ELF", &[b"x"]), Err(errno::EINVAL));
    assert_eq!(exec(b"", &[b"x"]), Err(errno::EINVAL));
    assert_eq!(exec(b"/BIN/TXT.ELF", &[b"x"]), Err(errno::ENOEXEC));
    assert_eq!(exec(b"/BIN/HE\0LLO", &[]), Err(errno::EINVAL));
    assert_eq!(exec(b"/BIN/\xff", &[]), Err(errno::EINVAL));
    let many = [b"x".as_slice(); MAX_ARGS];
    assert_eq!(exec(b"/BIN/HELLO.ELF", &many), Err(errno::E2BIG));

    let target = b"/BIN/HELLO.ELF";
    let (tp, tl) = (target.as_ptr() as u64, target.len() as u64);
    assert_eq!(unsafe { exec_raw(tp, tl, 0, 1) }, Err(errno::EINVAL));
    assert_eq!(unsafe { exec_raw(0, 4, 0, 0) }, Err(errno::EFAULT));
    assert_eq!(
        unsafe { exec_raw(tp, (MAX_PATH + 1) as u64, 0, 0) },
        Err(errno::EINVAL)
    );
    assert_eq!(unsafe { exec_raw(tp, tl, 1, 1) }, Err(errno::EFAULT));
    let bad_string = [1u64];
    assert_eq!(
        unsafe { exec_raw(tp, tl, bad_string.as_ptr() as u64, 1) },
        Err(errno::EFAULT)
    );
    assert_eq!(unsafe { exec_raw(tp, tl, 1, u64::MAX) }, Err(errno::E2BIG));
    assert_eq!(
        unsafe { exec_raw(tp, tl, 1, MAX_ARGS as u64) },
        Err(errno::E2BIG)
    );
    let wide = [b'a'; MAX_ARG_BYTES];
    let wide_ptr = [wide.as_ptr() as u64];
    assert_eq!(
        unsafe { exec_raw(tp, tl, wide_ptr.as_ptr() as u64, 1) },
        Err(errno::E2BIG)
    );

    assert_eq!(getpid(), Ok(pid));
    assert_eq!(fcntl(3, F_GETFD, 0), Ok(O_CLOEXEC));
    assert_eq!(fcntl(4, F_GETFD, 0), Ok(0));
    say(1, b"exec errors preserved\n");

    check_file();
    let child = fork().unwrap();
    if child != 0 {
        let mut raw = -1;
        assert_eq!(wait(child, Some(&mut raw)), Ok(child));
        assert_eq!(raw, status::exited(0));
        assert_eq!(getpid(), Ok(pid));
        assert_eq!(fcntl(3, F_GETFD, 0), Ok(O_CLOEXEC));
        assert_eq!(BSS.load(SeqCst), 0);
        assert_eq!(DATA.load(SeqCst), 1234);
        assert_eq!(lseek(5, 0, SEEK_CUR), Ok(4));
        close(6).unwrap();
        close(5).unwrap();
        say(1, b"VFS shared offset ok\n");
        say(1, b"fork exec wait ok\n");
        exit(0)
    }
    let child_pid = getpid().unwrap();
    assert_ne!(child_pid, pid);
    BSS.store(45, SeqCst);
    DATA.store(90, SeqCst);
    let mut pid_buf = [0u8; 20];
    let _ = exec(
        b"/BIN/INIT.ELF",
        &[b"exec-child", exec_stack::decimal(child_pid, &mut pid_buf)],
    );
    exit(102)
}

fn after_empty_exec() -> ! {
    say(1, b"Hello from FAT32 on SnakeOS!\n");
    say(1, b"exec argc0 ok\n");
    exit(0)
}

extern "C" fn main(initial_stack: *const u8) -> ! {
    assert_eq!(BSS.load(SeqCst), 0);
    assert_eq!(DATA.load(SeqCst), 1234);
    // SAFETY: the entry trampoline forwards the initial stack.
    unsafe {
        if initial_stack.cast::<u64>().read() == 0 {
            exec_stack::check(initial_stack, &[], USER_BASE);
            after_empty_exec()
        }
        exec_stack::check(initial_stack, &[b"/BIN/HELLO.ELF"], USER_BASE);
    }
    initial_stage()
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    exit(101)
}
