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
mod io;
mod ipc;
mod resources;
mod threads;
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};
static BSS: AtomicU64 = AtomicU64::new(0);
static DATA: AtomicU64 = AtomicU64::new(1234);

fn say(fd: i32, bytes: &[u8]) {
    assert_eq!(write(fd, bytes), Ok(bytes.len()));
}

fn check_kmsg() {
    use snake_user_libc::{fstat, poll};
    let path = b"/dev/kmsg";
    assert_eq!(open(path, O_WRONLY), Err(errno::EINVAL));
    assert_eq!(open(path, O_RDWR), Err(errno::EINVAL));
    let snapshot = open(path, O_RDONLY).unwrap();
    let live = open(path, O_NONBLOCK).unwrap();
    assert_eq!(fstat(snapshot).unwrap().kind, FT_CHARDEV);
    assert_eq!(lseek(snapshot, 0, SEEK_SET), Err(errno::ESPIPE));
    assert_eq!(write(live, b"x"), Err(errno::EBADF));
    // A failed copy must leave the cursor at the start.
    assert_eq!(unsafe { read_raw(snapshot, 0, 1) }, Err(errno::EFAULT));
    let mut a = [0; 512];
    let mut b = [0; 512];
    let mut total = 0;
    loop {
        let n = read(snapshot, &mut a).unwrap();
        if n == 0 {
            break;
        }
        assert_eq!(read(live, &mut b), Ok(n));
        assert_eq!(&a[..n], &b[..n]);
        total += n;
    }
    assert!(total > 0);
    assert_eq!(read(live, &mut b), Err(errno::EAGAIN));
    let mut events = [PollFd {
        fd: live,
        events: POLLIN | POLLOUT,
        revents: 0,
    }];
    assert_eq!(poll(&mut events, 0), Ok(0));
    let child = fork().unwrap();
    if child == 0 {
        // Intentional invalid opcode in an isolated process emits proc.fault.
        unsafe { core::arch::asm!("ud2", options(noreturn)) }
    }
    assert_eq!(poll(&mut events, 3000), Ok(1));
    assert_eq!(events[0].revents, POLLIN);
    let n = read(live, &mut b).unwrap();
    assert!(b[..n].starts_with(b"error ["));
    assert!(b[..n].windows(10).any(|s| s == b"proc.fault"));
    assert_eq!(read(snapshot, &mut a), Ok(0));
    let mut raw = 0;
    assert_eq!(wait(child, Some(&mut raw)), Ok(child));
    assert_eq!(raw, status::faulted(6));
    close(snapshot).unwrap();
    close(live).unwrap();
    say(2, b"kmsg snapshot and follow ok\n");
}

fn check_devices() {
    assert_eq!(open(b"/dev", O_RDONLY), Err(errno::EISDIR));
    assert_eq!(open(b"/dev/missing", O_RDONLY), Err(errno::ENOENT));
    assert_eq!(open(b"/dev/null/x", O_RDONLY), Err(errno::ENOTDIR));
    assert_eq!(open(b"/dev/null", O_CREATE), Err(errno::EINVAL));
    assert_eq!(
        open(b"/dev/console", O_WRONLY | O_TRUNC),
        Err(errno::EINVAL)
    );
    assert_eq!(open(b"/dev/input", O_RDWR), Err(errno::EINVAL));
    let null = open(b"/tmp/../dev/null", O_RDWR).unwrap();
    assert_eq!(write(null, b"discard"), Ok(7));
    assert_eq!(read(null, &mut [0; 1]), Ok(0));
    assert_eq!(lseek(null, 0, SEEK_CUR), Err(errno::ESPIPE));
    assert_eq!(snake_user_libc::tty_mode(null), Err(errno::ENOTTY));
    close(null).unwrap();

    let input = open(b"/dev/input", O_NONBLOCK).unwrap();
    assert_eq!(read(input, &mut []), Ok(0));
    assert_eq!(read(input, &mut [0; 23]), Err(errno::EINVAL));
    assert_eq!(write(input, &[]), Err(errno::EBADF));
    assert_eq!(lseek(input, 0, SEEK_END), Err(errno::ESPIPE));
    close(input).unwrap();

    let tty = open(b"/dev/console", O_RDWR | O_NONBLOCK).unwrap();
    use snake_user_libc::{set_tty_mode, tty_mode};
    assert_eq!(tty_mode(tty), Ok(0));
    assert_eq!(set_tty_mode(tty, 4), Err(errno::EINVAL));
    set_tty_mode(tty, TTY_ICANON | TTY_ECHO).unwrap();
    assert_eq!(tty_mode(0), Ok(TTY_ICANON | TTY_ECHO));
    assert_eq!(read(tty, &mut [0; 1]), Err(errno::EAGAIN));
    set_tty_mode(tty, 0).unwrap();
    assert_eq!(read(tty, &mut []), Ok(0));
    assert_eq!(read(tty, &mut [0; 1]), Err(errno::EAGAIN));
    assert_eq!(write(tty, b"\x1b\xff"), Ok(2));
    assert_eq!(lseek(tty, 0, SEEK_SET), Err(errno::ESPIPE));
    close(tty).unwrap();

    let child = fork().unwrap();
    if child == 0 {
        let _ = read(0, &mut [0; 1]);
        exit(104)
    }
    snake_user_libc::sleep_ms(40).unwrap();
    snake_user_libc::kill(child).unwrap();
    let mut raw = -1;
    assert_eq!(wait(child, Some(&mut raw)), Ok(child));
    assert_eq!(raw, status::killed());
    say(2, b"devfs and interruptible stdin ok\n");
}

fn check_information() {
    use snake_user_libc::{fstat, readdir, statx, unlink};
    assert_eq!(open(b"/proc/meminfo", O_WRONLY), Err(errno::EROFS));
    assert_eq!(open(b"/proc/invalid", O_RDONLY), Err(errno::ENOENT));
    assert_eq!(open(b"/proc/01/status", O_RDONLY), Err(errno::ENOENT));
    assert_eq!(open(b"/sys/cpu/no", O_RDONLY), Err(errno::ENOTDIR));
    assert_eq!(unlink(b"/sys/pci"), Err(errno::EROFS));
    assert_eq!(statx(b"/proc").unwrap().mode, 0o555);
    let mut entries = [Dirent::empty(); 4];
    assert_eq!(readdir(b"/sys", 0, &mut entries), Ok(3));
    assert_eq!(readdir(b"/proc", 4, &mut entries), Ok(1));
    assert_eq!(entries[0].kind, FT_DIR);
    let mut buf = [0; 512];
    for (path, header) in [
        (
            b"/proc/processes".as_slice(),
            b"PID PPID STATE NAME\n".as_slice(),
        ),
        (b"/proc/meminfo", b"MemTotal: "),
        (b"/proc/mounts", b"PATH TYPE MODE\n"),
        (b"/sys/block", b"ID NAME BLOCKS BLOCK_BYTES\n"),
        (b"/sys/pci", b"BDF VENDOR:DEVICE"),
        (b"/sys/cpu", b"Architecture: x86_64"),
    ] {
        let fd = open(path, O_RDONLY).unwrap();
        let n = read(fd, &mut buf).unwrap();
        assert!(buf[..n].starts_with(header));
        assert!(fstat(fd).unwrap().size >= n as u64);
        close(fd).unwrap();
    }
    let child = fork().unwrap();
    if child == 0 {
        exit(0)
    }
    let digits = decimal4(child as usize);
    let id = &digits[digits.iter().position(|&b| b != b'0').unwrap()..];
    let mut name = *b"/proc/0000/status";
    name[6..6 + id.len()].copy_from_slice(id);
    name.copy_within(10.., 6 + id.len());
    let path = &name[..13 + id.len()];
    let fd = open(path, O_RDONLY).unwrap();
    assert_eq!(read(fd, &mut buf[..2]), Ok(2));
    assert_eq!(wait(child, None), Ok(child));
    assert_eq!(statx(path), Err(errno::ENOENT));
    let n = 2 + read(fd, &mut buf[2..]).unwrap();
    assert!(buf[..n].starts_with(b"Pid: "));
    assert_eq!(&buf[5..5 + id.len()], id);
    assert_eq!(fstat(fd).unwrap().size, n as u64);
    assert_eq!(lseek(fd, 0, SEEK_SET), Ok(0));
    let mut again = [0; 128];
    assert_eq!(read(fd, &mut again), Ok(n));
    assert_eq!(&buf[..n], &again[..n]);
    close(fd).unwrap();
    say(2, b"procfs and sysfs snapshots ok\n");
}

fn check_workspace() {
    use snake_user_libc::{flock, link, mmap_file, munmap, rename, statx, unlink};
    let a = b"/tmp/a";
    let b = b"/tmp/b";
    let c = b"/tmp/c";
    assert_eq!(open(a, O_EXCL), Err(errno::EINVAL));
    let x = open(a, O_CREATE | O_EXCL | O_RDWR).unwrap();
    assert_eq!(open(a, O_CREATE | O_EXCL | O_RDWR), Err(errno::EEXIST));
    write(x, b"hello").unwrap();
    link(a, b).unwrap();
    assert_eq!(link(a, b), Err(errno::EEXIST));
    assert_eq!(link(b, b"/BIN/b"), Err(errno::EROFS));
    assert!(statx(a).unwrap().same_file(&statx(b).unwrap()));
    rename(a, b).unwrap();
    let y = open(b, O_RDONLY).unwrap();
    flock(x, LOCK_SH).unwrap();
    flock(y, LOCK_SH).unwrap();
    assert_eq!(flock(x, LOCK_EX), Err(errno::EAGAIN));
    flock(y, LOCK_UN).unwrap();
    flock(x, LOCK_EX).unwrap();
    let z = dup2(x, 12).unwrap();
    close(x).unwrap();
    assert_eq!(flock(y, LOCK_SH), Err(errno::EAGAIN));
    close(z).unwrap();
    flock(y, LOCK_EX).unwrap();
    let old = open(c, O_RDWR | O_CREATE).unwrap();
    write(old, b"x").unwrap();
    rename(b, c).unwrap();
    assert_eq!(statx(b), Err(errno::ENOENT));
    assert!(statx(a).unwrap().same_file(&statx(c).unwrap()));
    assert_eq!(lseek(old, 0, SEEK_END), Ok(1));
    close(old).unwrap();
    unlink(a).unwrap();
    unlink(c).unwrap();
    assert_eq!(mmap_file(y, 1, 2, PROT_READ), Err(errno::EINVAL));
    assert_eq!(mmap_file(y, 0, 6, PROT_READ), Err(errno::EINVAL));
    let addr = mmap_file(y, 0, 5, PROT_READ | PROT_WRITE).unwrap();
    // SAFETY: fresh private writable mapping, released after its last use.
    unsafe {
        assert_eq!(core::slice::from_raw_parts(addr as *const u8, 5), b"hello");
        (addr as *mut u8).write(b'!');
        let mut bytes = [0; 5];
        assert_eq!(read(y, &mut bytes), Ok(5));
        assert_eq!(&bytes, b"hello");
        close(y).unwrap();
        assert_eq!((addr as *const u8).read(), b'!');
        munmap(addr, 5).unwrap();
    }
}

fn check_tmp() {
    use snake_user_libc::{
        layout::{RAMFS_MAX_FILES, RAMFS_MAX_FILE_BYTES, RAMFS_TOTAL_BYTES},
        mkdir, readdir, unlink,
    };
    let rw = O_CREATE | O_RDWR;
    let path = b"/tmp/dir/data";
    assert_eq!(
        open(b"/tmp/../BIN/HELLO.ELF", rw | O_TRUNC),
        Err(errno::EROFS)
    );
    assert_eq!(open(b"/tmpx/file", rw), Err(errno::EROFS));
    assert_eq!(open(path, rw), Err(errno::ENOENT));
    let mut entries = [Dirent::empty(); 2];
    assert_eq!(readdir(b"/dev", 0, &mut entries), Ok(2));
    assert_eq!(entries[0].kind, FT_CHARDEV);
    assert_eq!(readdir(b"/dev", 2, &mut entries), Ok(2));
    assert_eq!(readdir(b"/dev", 4, &mut entries), Ok(1));
    assert_eq!(entries[0].name(), b"kmsg");
    assert_eq!(readdir(b"/dev", 5, &mut entries), Ok(0));
    assert_eq!(readdir(b"/", 0, &mut entries), Ok(2));
    assert_eq!(
        readdir(b"/tmp/missing", 0, &mut entries),
        Err(errno::ENOENT)
    );
    mkdir(b"/tmp/dir").unwrap();
    assert_eq!(readdir(b"/tmp/dir", 0, &mut entries), Ok(0));
    assert_eq!(mkdir(b"/tmp/dir"), Err(errno::EEXIST));
    assert_eq!(unlink(b"/tmp/dir"), Err(errno::EISDIR));
    let utf8 = "/tmp/dir/\u{6d4b}\u{8bd5}.txt".as_bytes();
    let h = open(utf8, rw).unwrap();
    assert_eq!(write(h, b"utf8"), Ok(4));
    close(h).unwrap();
    assert_eq!(readdir(b"/tmp/dir", 0, &mut entries), Ok(1));
    assert_eq!(entries[0].name(), "\u{6d4b}\u{8bd5}.txt".as_bytes());
    let first = snake_user_libc::statx(utf8).unwrap();
    assert_eq!((first.size, first.mode), (4, 0o644));
    let h = open(utf8, O_RDONLY).unwrap();
    let mut text = [0; 4];
    assert_eq!(read(h, &mut text), Ok(4));
    assert_eq!(&text, b"utf8");
    close(h).unwrap();
    unlink(utf8).unwrap();
    close(open(utf8, rw).unwrap()).unwrap();
    assert!(!first.same_file(&snake_user_libc::statx(utf8).unwrap()));
    unlink(utf8).unwrap();
    let a = open(path, rw).unwrap();
    assert_eq!(open(b"/tmp/dir/data/sub", rw), Err(errno::ENOTDIR));
    let b = open(b"/tmp//dir/./data", O_WRONLY | O_APPEND).unwrap();
    assert_eq!(lseek(a, 2, SEEK_SET), Ok(2));
    assert_eq!(write(a, &[0xff]), Ok(1));
    assert_eq!(write(b, b"B"), Ok(1));
    assert_eq!(lseek(a, 0, SEEK_END), Ok(4));
    assert_eq!(readdir(path, 0, &mut entries), Err(errno::ENOTDIR));
    assert_eq!(readdir(b"/tmp/dir", 0, &mut entries), Ok(1));
    assert_eq!(entries[0].name(), b"data");
    assert_eq!((entries[0].kind, entries[0].size), (FT_FILE, 4));
    assert_eq!(readdir(b"/tmp/dir", u64::MAX, &mut entries), Ok(0));
    lseek(a, 0, SEEK_SET).unwrap();
    let mut buf = [1; 4];
    assert_eq!(read(a, &mut buf), Ok(4));
    assert_eq!(buf, [0, 0, 0xff, b'B']);
    close(open(path, O_WRONLY | O_TRUNC).unwrap()).unwrap();
    assert_eq!(lseek(a, 0, SEEK_END), Ok(0));
    unlink(path).unwrap();
    assert_eq!(open(path, O_RDONLY), Err(errno::ENOENT));
    let fresh = open(path, rw).unwrap();
    assert_eq!(write(b, b"old"), Ok(3));
    assert_eq!(read(a, &mut buf), Ok(3));
    assert_eq!(&buf[..3], b"old");
    assert_eq!(read(fresh, &mut buf), Ok(0));
    close(a).unwrap();
    close(b).unwrap();
    close(fresh).unwrap();
    unlink(path).unwrap();

    // Deleted but open files still consume their full quota.
    let mut held = [0; RAMFS_TOTAL_BYTES / RAMFS_MAX_FILE_BYTES];
    for fd in &mut held {
        *fd = open(path, rw).unwrap();
        unlink(path).unwrap();
        lseek(*fd, RAMFS_MAX_FILE_BYTES as i64 - 1, SEEK_SET).unwrap();
        assert_eq!(write(*fd, b"x"), Ok(1));
        assert_eq!(write(*fd, b"y"), Err(errno::EFBIG));
    }
    let extra = open(path, rw).unwrap();
    assert_eq!(write(extra, b"x"), Err(errno::ENOSPC));
    assert_eq!(lseek(extra, 0, SEEK_CUR), Ok(0));
    for fd in held {
        close(fd).unwrap();
    }
    assert_eq!(write(extra, b"x"), Ok(1));
    close(extra).unwrap();
    unlink(path).unwrap();

    // One directory already exists. Fill the remaining slots and reuse them.
    let mut name = *b"/tmp/entry0000";
    for i in 0..RAMFS_MAX_FILES {
        name[10..].copy_from_slice(&decimal4(i));
        let result = open(&name, rw);
        if i == RAMFS_MAX_FILES - 1 {
            assert_eq!(result, Err(errno::ENOSPC));
        } else {
            close(result.unwrap()).unwrap();
        }
    }
    for i in 0..RAMFS_MAX_FILES - 1 {
        name[10..].copy_from_slice(&decimal4(i));
        unlink(&name).unwrap();
    }
    close(open(path, rw).unwrap()).unwrap();
    unlink(path).unwrap();
    say(1, b"ramfs quotas and unlink ok\n");
}

fn decimal4(mut n: usize) -> [u8; 4] {
    let mut digits = [0; 4];
    for d in digits.iter_mut().rev() {
        *d = b'0' + (n % 10) as u8;
        n /= 10;
    }
    digits
}

static CAUGHT: AtomicU64 = AtomicU64::new(0);
extern "C" fn caught(sig: i32) {
    // A mask change inside a callback must not leak past sigreturn.
    let _ = snake_user_libc::sigmask(1 << status::SIGINT);
    CAUGHT.fetch_add(sig as u64, SeqCst);
}

fn check_handlers() {
    use snake_user_libc::{forkpg, sigaction, sigmask, signal, sleep_ms};
    use status::{SIGCONT, SIGINT, SIGKILL, SIGSTOP, SIGTERM};
    assert_eq!(sigaction(SIGKILL, Some(caught)), Err(errno::EINVAL));
    assert_eq!(sigmask(1 << SIGSTOP), Err(errno::EINVAL));
    sigaction(SIGTERM, Some(caught)).unwrap();
    sigaction(SIGINT, Some(caught)).unwrap();
    assert_eq!(sigmask(1 << SIGTERM), Ok(0));
    let [r, w] = snake_user_libc::pipe(0).unwrap();
    let child = forkpg(0).unwrap();
    if child == 0 {
        close(r).unwrap();
        assert_eq!(CAUGHT.load(SeqCst), 0);
        assert_eq!(sigmask(0), Ok(1 << SIGTERM));
        assert_eq!(CAUGHT.load(SeqCst), SIGTERM as u64);
        assert_eq!(sigmask(0), Ok(0));
        write(w, b"r").unwrap();
        assert_eq!(sleep_ms(5000), Err(errno::EINTR));
        assert_eq!(CAUGHT.load(SeqCst), (SIGINT + SIGTERM) as u64);
        exit(0);
    }
    close(w).unwrap();
    signal(child, SIGTERM).unwrap();
    signal(child, SIGTERM).unwrap();
    signal(child, SIGCONT).unwrap();
    assert_eq!(read(r, &mut [0; 1]), Ok(1));
    close(r).unwrap();
    sleep_ms(40).unwrap();
    signal(child, SIGINT).unwrap();
    let mut raw = -1;
    wait(child, Some(&mut raw)).unwrap();
    assert_eq!(status::exit_code(raw), Some(0));
    assert_eq!(sigmask(0), Ok(1 << SIGTERM));
    sigaction(SIGTERM, None).unwrap();
    sigaction(SIGINT, None).unwrap();
}

fn check_jobs() {
    use snake_user_libc::{forkpg, getpgid, setsid, signal, tcsetpgrp, try_wait};
    let sid = getpid().unwrap() as i64;
    assert_eq!(getpgid(), Ok(0));
    assert_eq!(setsid(), Ok(sid));
    assert_eq!(setsid(), Err(errno::EPERM));
    assert_eq!(tcsetpgrp(-1), Err(errno::EINVAL));
    assert_eq!(signal(-sid, status::SIGSTOP), Err(errno::EPERM));
    let child = forkpg(0).unwrap();
    if child == 0 {
        assert_eq!(getpgid().unwrap(), getpid().unwrap() as i64);
        assert_eq!(tcsetpgrp(sid), Err(errno::EPERM));
        assert_eq!(snake_user_libc::kill(sid), Err(errno::EPERM));
        assert_eq!(signal(sid, status::SIGTERM), Err(errno::EPERM));
        let group = getpgid().unwrap();
        let nested = fork().unwrap();
        if nested == 0 {
            assert_eq!(getpgid(), Ok(group));
            assert_eq!(setsid(), Err(errno::EPERM));
            exit(7);
        }
        let mut raw = 0;
        wait(nested, Some(&mut raw)).unwrap();
        assert_eq!(status::exit_code(raw), Some(7));
        exit(42);
    }
    let mut raw = 0;
    let mut events = [PollFd {
        fd: 0,
        events: POLLCHILD,
        revents: 0,
    }];
    assert_eq!(snake_user_libc::poll(&mut events, 0), Ok(1));
    assert_eq!(events[0].revents, POLLCHILD);
    assert_eq!(try_wait(child, &mut raw), Ok(child));
    assert_eq!(snake_user_libc::poll(&mut events, 0), Ok(0));
    assert_eq!(raw, status::STOPPED);
    assert_eq!(try_wait(child, &mut raw), Ok(child));
    assert_eq!(raw, status::STOPPED);
    assert_eq!(signal(-child, 0), Err(errno::EINVAL));
    tcsetpgrp(child).unwrap();
    assert_eq!(read(0, &mut [0; 1]), Err(errno::EIO));
    signal(-child, status::SIGCONT).unwrap();
    assert_eq!(snake_user_libc::poll(&mut events, 2000), Ok(1));
    assert_eq!(events[0].revents, POLLCHILD);
    wait(child, Some(&mut raw)).unwrap();
    assert_eq!(status::exit_code(raw), Some(42));
    assert_eq!(try_wait(child, &mut raw), Err(errno::ECHILD));
    assert_eq!(snake_user_libc::poll(&mut events, 0), Ok(0));
    tcsetpgrp(sid).unwrap();
    check_handlers();
}

fn check_file() {
    let path = b"/BIN/HELLO.ELF";
    let info = snake_user_libc::statx(path).unwrap();
    assert_eq!(
        (info.uid, info.gid, info.mode, info.reserved),
        (0, 0, 0o555, 0)
    );
    assert!(info.same_file(&snake_user_libc::statx(b"/bin/hello.elf").unwrap()));
    assert!(!info.same_file(&snake_user_libc::statx(b"/tmp").unwrap()));
    let mut long = [b'a'; 257];
    long[0] = b'/';
    assert_eq!(snake_user_libc::statx(&long), Err(errno::ENAMETOOLONG));
    assert_eq!(open(b"/BIN", u32::MAX), Err(errno::EISDIR));
    assert_eq!(open(b"/BIN/HELLO.ELF/x", 0), Err(errno::ENOTDIR));
    assert_eq!(open(b"/BIN/MISSING", 0), Err(errno::ENOENT));
    assert_eq!(open(b"relative", 0), Err(errno::ENOENT));
    assert_eq!(snake_user_libc::getcwd(&mut []), Err(errno::E2BIG));
    assert_eq!(
        snake_user_libc::chdir(b"/BIN/HELLO.ELF"),
        Err(errno::ENOTDIR)
    );
    assert_eq!(snake_user_libc::chdir(b"/tmp/../BIN"), Ok(()));
    assert_eq!(snake_user_libc::stat(b"HELLO.ELF").unwrap().kind, FT_FILE);
    assert_eq!(snake_user_libc::chdir(b".."), Ok(()));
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
    assert_eq!(exec(b"BIN/MISSING.ELF", &[b"x"]), Err(errno::ENOENT));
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

    io::check();
    resources::credentials();
    ipc::check();
    check_devices();
    check_kmsg();
    check_information();
    check_workspace();
    check_tmp();
    check_file();
    check_jobs();
    threads::check();
    resources::permissions();
    resources::random();
    resources::limits();
    resources::shared_file();
    snake_user_libc::setrlimit(RLIMIT_NOFILE, 12).unwrap();
    snake_user_libc::setrlimit(RLIMIT_THREADS, 3).unwrap();
    snake_user_libc::chdir(b"/tmp").unwrap();
    let child = fork().unwrap();
    if child != 0 {
        let mut raw = -1;
        assert_eq!(wait(child, Some(&mut raw)), Ok(child));
        assert_eq!(raw, status::exited(0));
        assert_eq!(getpid(), Ok(pid));
        assert_eq!(fcntl(3, F_GETFD, 0), Ok(O_CLOEXEC));
        assert_eq!(BSS.load(SeqCst), 0);
        assert_eq!(DATA.load(SeqCst), 1234);
        let mut parent_dir = [0; 4];
        assert_eq!(snake_user_libc::getcwd(&mut parent_dir), Ok(4));
        assert_eq!(&parent_dir, b"/tmp");
        assert_eq!(lseek(5, 0, SEEK_CUR), Ok(4));
        close(6).unwrap();
        close(5).unwrap();
        say(1, b"VFS shared offset ok\n");
        say(1, b"fork exec wait ok\n");
        exit(0)
    }
    assert_eq!(snake_user_libc::getrlimit(RLIMIT_NOFILE), Ok(12));
    assert_eq!(snake_user_libc::getrlimit(RLIMIT_THREADS), Ok(3));
    let child_pid = getpid().unwrap();
    assert_ne!(child_pid, pid);
    BSS.store(45, SeqCst);
    DATA.store(90, SeqCst);
    let mut pid_buf = [0u8; 20];
    let mut inherited = [0; 4];
    assert_eq!(snake_user_libc::getcwd(&mut inherited), Ok(4));
    assert_eq!(&inherited, b"/tmp");
    snake_user_libc::chdir(b"../BIN").unwrap();
    let mut env = snake_user_libc::Environment::EMPTY;
    env.set(b"LANG", b"zh_CN").unwrap();
    let _ = snake_user_libc::execve(
        b"INIT.ELF",
        &[b"exec-child", exec_stack::decimal(child_pid, &mut pid_buf)],
        &env,
    );
    exit(102)
}

fn after_empty_exec() -> ! {
    assert_eq!(snake_user_libc::getrlimit(RLIMIT_NOFILE), Ok(12));
    assert_eq!(snake_user_libc::getrlimit(RLIMIT_THREADS), Ok(3));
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
            exec_stack::check(initial_stack, &[], USER_BASE, 0);
            after_empty_exec()
        }
        exec_stack::check(initial_stack, &[b"/BIN/HELLO.ELF"], USER_BASE, 0);
    }
    initial_stage()
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    exit(101)
}
