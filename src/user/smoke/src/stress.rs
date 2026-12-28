//! Run from the FAT32 test volume. Children exec this same file with a new argv.
#![no_std]
#![no_main]

mod exec_stack;
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};
use snake_user_libc::{
    dup2, errno, exec, exit, fcntl, fork, getpid,
    layout::{MAX_FDS, MAX_PROCS, USER_BASE},
    open, status,
    types::*,
    wait, write,
};

snake_user_libc::entry!(main);

const PATH: &[u8] = b"/BIN/HELLO.ELF";
static BSS: AtomicU64 = AtomicU64::new(0);

fn reap(pid: i64, expected: i32) {
    let mut raw = -1;
    assert_eq!(wait(pid, Some(&mut raw)), Ok(pid));
    assert_eq!(raw, expected);
    assert_eq!(wait(pid, None), Err(errno::ECHILD));
}

fn fill_table() {
    // Even a child that already exited holds its slot until wait.
    let mut children = [0; MAX_PROCS - 1];
    for pid in &mut children {
        *pid = fork().unwrap();
        if *pid == 0 {
            exit(7)
        }
    }
    assert_eq!(fork(), Err(errno::ENOMEM));
    for pid in children {
        reap(pid, status::exited(7));
    }
}

fn cycle(fault: bool) {
    let pid = fork().unwrap();
    if pid == 0 {
        assert_eq!(BSS.swap(2, SeqCst), 1);
        let mut buf = [0; 20];
        let id = exec_stack::decimal(getpid().unwrap(), &mut buf);
        let args: [&[u8]; 3] = [b"child", id, b"fault"];
        let _ = exec(PATH, &args[..if fault { 3 } else { 2 }]);
        exit(102)
    }
    reap(
        pid,
        if fault {
            status::faulted(6)
        } else {
            status::exited(37)
        },
    );
    assert_eq!(BSS.load(SeqCst), 1);
    assert_eq!(fcntl(3, F_GETFD, 0), Ok(O_CLOEXEC));
}

extern "C" fn main(stack: *const u8) -> ! {
    assert_eq!(BSS.load(SeqCst), 0);
    // SAFETY: the entry trampoline forwards the initial stack.
    let argc = unsafe { stack.cast::<u64>().read() };
    if argc != 1 {
        let mut buf = [0; 20];
        let id = exec_stack::decimal(getpid().unwrap(), &mut buf);
        let args: [&[u8]; 3] = [b"child", id, b"fault"];
        assert!(matches!(argc, 2 | 3));
        unsafe { exec_stack::check(stack, &args[..argc as usize], USER_BASE, 0) };
        assert_eq!(fcntl(3, F_GETFD, 0), Err(errno::EBADF));
        assert_eq!(fcntl(MAX_FDS as i32 - 1, F_GETFD, 0), Ok(0));
        // Exit and #UD must both release the last reference to a real handle.
        assert_eq!(open(PATH, O_RDONLY), Ok(3));
        if argc == 3 {
            // Deliberate #UD in Ring 3. The parent checks the vector.
            unsafe { core::arch::asm!("ud2", options(noreturn)) }
        }
        exit(37)
    }
    unsafe { exec_stack::check(stack, &[PATH], USER_BASE, 0) };
    for fd in 3..MAX_FDS as i32 {
        assert_eq!(dup2(1, fd), Ok(fd));
    }
    assert_eq!(fcntl(3, F_SETFD, O_CLOEXEC), Ok(0));
    assert_eq!(open(PATH, O_RDONLY), Err(errno::EMFILE));
    BSS.store(1, SeqCst);
    fill_table();
    cycle(true);
    write(1, b"stress begin\n").unwrap();
    cycle(false); // Baseline after warming the disk and scheduler.
    for i in 1..=64 {
        cycle(i % 4 == 0);
    }
    assert_eq!(wait(-1, None), Err(errno::ECHILD));
    write(1, b"stress end\n").unwrap();
    exit(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    exit(101)
}
