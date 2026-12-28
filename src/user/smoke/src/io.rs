//! ABI boundary cases that safe wrappers cannot express.
use snake_user_libc::{errno::*, layout::*, syscall::*, types::*, *};

unsafe fn raw(n: u64, a: u64, b: u64, c: u64) -> Result<u64, Errno> {
    raw5(n, a, b, c, 0, 0)
}

unsafe fn raw5(n: u64, a: u64, b: u64, c: u64, d: u64, e: u64) -> Result<u64, Errno> {
    let result: i64;
    core::arch::asm!("syscall",inlateout("rax") n=>result,in("rdi")a,in("rsi")b,in("rdx")c,in("r10")d,in("r8")e,lateout("rcx") _,lateout("r11") _,options(nostack));
    errno::check(result)
}

fn event(fd: i32, events: u16) -> PollFd {
    PollFd {
        fd,
        events,
        revents: 0xffff,
    }
}

pub fn check() {
    // SAFETY: query only, followed by a deliberately misaligned break.
    unsafe {
        assert!(brk(0).unwrap() > 0);
        assert_eq!(brk(1), Err(EINVAL));
    }
    assert_eq!(stat(b"/tmp").unwrap().kind, FT_DIR);
    assert_eq!(stat(b"/dev/null").unwrap().mode, MODE_CHARDEV);
    assert_eq!(stat(b"/missing").err(), Some(ENOENT));
    assert_eq!(fstat(-1).err(), Some(EBADF));
    assert_eq!(fsync(-1), Err(EBADF));
    let disk = open(b"/BIN/HELLO.ELF", O_RDONLY).unwrap();
    assert_eq!(
        stat(b"/BIN/HELLO.ELF").unwrap().size,
        fstat(disk).unwrap().size
    );
    fsync(disk).unwrap();
    assert_eq!(tty_size(disk).err(), Some(ENOTTY));
    close(disk).unwrap();
    let size = tty_size(1).unwrap();
    assert!(size.rows > 0 && size.cols > 0);
    let file = open(b"/tmp/info", O_CREATE | O_RDWR).unwrap();
    write(file, b"info").unwrap();
    unlink(b"/tmp/info").unwrap();
    assert_eq!(fstat(file).unwrap().size, 4);
    fsync(file).unwrap();
    close(file).unwrap();
    assert_eq!(time_ms(2), Err(EINVAL));
    match time_ms(CLOCK_REALTIME) {
        Ok(t) => assert!(t > 0 && t % 1000 == 0),
        Err(e) => assert_eq!(e, ENOSYS),
    }
    let start = time_ms(CLOCK_MONOTONIC).unwrap();
    assert_eq!(poll(&mut [], 3), Ok(0));
    assert!(time_ms(CLOCK_MONOTONIC).unwrap() >= start + 3);
    assert_eq!(poll(&mut [], -1), Err(EINVAL));
    assert_eq!(poll(&mut [], -2), Err(EINVAL));
    // SAFETY: invalid output addresses are null. The kernel must reject them.
    unsafe {
        assert_eq!(raw(SYS_PIPE, 0, 1, 0), Err(EINVAL));
        assert_eq!(raw(SYS_PIPE, 0, 0, 0), Err(EFAULT));
        assert_eq!(raw(SYS_FSTAT, 0, 0, 0), Err(EFAULT));
        assert_eq!(raw(SYS_IOCTL, 1, 1, 0), Err(EFAULT));
        assert_eq!(raw(SYS_IOCTL, 1, 2, 0), Err(ENOTTY));
        assert_eq!(raw(SYS_POLL, 0, 1, 0), Err(EFAULT));
        assert_eq!(raw(SYS_POLL, 0, 1 << 32, 0), Err(EINVAL));
    }
    for fd in 5..MAX_FDS as i32 - 1 {
        dup2(1, fd).unwrap();
    }
    assert_eq!(pipe(0), Err(EMFILE));
    assert_eq!(channel(0), Err(EMFILE));
    for fd in 5..MAX_FDS as i32 - 1 {
        close(fd).unwrap();
    }
    super::say(1, b"metadata and clocks ok\n");
    let [r, w] = pipe(O_NONBLOCK | O_CLOEXEC).unwrap();
    assert_eq!([r, w], [5, 6]);
    assert_eq!(fcntl(r, F_GETFD, 0), Ok(O_CLOEXEC));
    assert_eq!(fcntl(w, F_GETFL, 0), Ok(O_WRONLY | O_NONBLOCK));
    assert_eq!(fstat(r).unwrap().kind, FT_PIPE);
    assert_eq!(lseek(w, 0, SEEK_CUR), Err(ESPIPE));
    fsync(w).unwrap();
    let mut list = [
        event(-1, 1),
        event(31, 0),
        event(r, POLLIN),
        event(w, POLLOUT),
        event(1, POLLOUT),
    ];
    assert_eq!(poll(&mut list, 0), Ok(3));
    assert_eq!(list.map(|e| e.revents), [0, POLLNVAL, 0, POLLOUT, POLLOUT]);
    let mut buf = [0; 512];
    assert_eq!(read(r, &mut buf), Err(EAGAIN));
    assert_eq!(write(r, b"x"), Err(EBADF));
    assert_eq!(read(w, &mut buf), Err(EBADF));
    assert_eq!(write(w, b"abc"), Ok(3));
    // SAFETY: reserve a private page, with no mapping immediately after it.
    unsafe {
        let p = mmap(0, PAGE_SIZE, PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS).unwrap();
        // Directory entries, unlike byte streams, must never be torn.
        let dir = b"/dev".as_ptr() as u64;
        let edge = p + PAGE_SIZE - 8;
        (edge as *mut u64).write(u64::MAX);
        assert_eq!(raw5(SYS_READDIR, dir, 4, 0, edge, 1), Err(EFAULT));
        assert_eq!(
            raw5(
                SYS_READDIR,
                dir,
                4,
                0,
                edge - core::mem::size_of::<Dirent>() as u64,
                2
            ),
            Ok(1)
        );
        assert_eq!((edge as *const u64).read(), u64::MAX);
        assert_eq!(read_raw(r, 0, 1), Err(EFAULT));
        assert_eq!(read_raw(r, p + PAGE_SIZE - 1, 3), Ok(1));
        assert_eq!(*((p + PAGE_SIZE - 1) as *const u8), b'a');
        munmap(p, PAGE_SIZE).unwrap();
    }
    assert_eq!(read(r, &mut buf), Ok(2));
    assert_eq!(&buf[..2], b"bc");
    let mut n = 0;
    while n < PIPE_CAPACITY {
        n += write(w, &buf).unwrap();
    }
    assert_eq!(write(w, b"x"), Err(EAGAIN));
    assert_eq!(poll(&mut [event(w, POLLOUT)], 2), Ok(0));
    assert_eq!(read(r, &mut buf[..1]), Ok(1));
    assert_eq!(write(w, b"xy"), Ok(1));
    dup2(w, 7).unwrap();
    close(w).unwrap();
    assert_eq!(poll(&mut [event(r, 0)], 0), Ok(0));
    close(7).unwrap();
    let mut pending = [event(r, POLLIN)];
    assert_eq!(poll(&mut pending, 0), Ok(1));
    assert_eq!(pending[0].revents, POLLIN | POLLHUP);
    while n > 0 {
        let got = read(r, &mut buf).unwrap();
        assert!(got > 0);
        n -= got;
    }
    assert_eq!(read(r, &mut buf), Ok(0));
    close(r).unwrap();
    let [r, w] = pipe(0).unwrap();
    let child = fork().unwrap();
    if child == 0 {
        sleep_ms(10).unwrap();
        write(w, b"x").unwrap();
        exit(0)
    }
    assert_eq!(poll(&mut [event(r, POLLIN)], -1), Ok(1));
    assert_eq!(read(r, &mut buf), Ok(1));
    wait(child, None).unwrap();
    fcntl(r, F_SETFL, O_NONBLOCK).unwrap();
    assert_eq!(read(r, &mut buf), Err(EAGAIN));
    // Another reader may consume a readiness notification before read().
    write(w, b"z").unwrap();
    assert_eq!(poll(&mut [event(r, POLLIN)], 0), Ok(1));
    let thief = fork().unwrap();
    if thief == 0 {
        exit(if read(r, &mut buf) == Ok(1) { 0 } else { 1 })
    }
    let mut code = 0;
    wait(thief, Some(&mut code)).unwrap();
    assert_eq!(code, status::exited(0));
    assert_eq!(read(r, &mut buf), Err(EAGAIN));
    let child = fork().unwrap();
    if child == 0 {
        let _ = poll(&mut [event(r, POLLIN)], -1);
        exit(102)
    }
    sleep_ms(10).unwrap();
    kill(child).unwrap();
    let mut code = 0;
    wait(child, Some(&mut code)).unwrap();
    assert_eq!(code, status::killed());
    close(r).unwrap();
    let mut broken = [event(w, 0)];
    assert_eq!(poll(&mut broken, 0), Ok(1));
    assert_eq!(broken[0].revents, POLLERR);
    assert_eq!(write(w, b"x"), Err(EPIPE));
    close(w).unwrap();
    // Close of the last writer wakes an otherwise indefinite read.
    let [r, w] = pipe(0).unwrap();
    let child = fork().unwrap();
    if child == 0 {
        close(r).unwrap();
        sleep_ms(30).unwrap();
        close(w).unwrap();
        exit(0)
    }
    close(w).unwrap();
    assert_eq!(read(r, &mut [0; 1]), Ok(0));
    close(r).unwrap();
    wait(child, Some(&mut code)).unwrap();
    assert_eq!(code, status::exited(0));
    super::say(1, b"pipes and poll ok\n");
    check_channels();
}

fn check_channels() {
    // SAFETY: test failed pair copy-out and rollback of both descriptors.
    assert_eq!(unsafe { raw(SYS_CHANNEL, 0, 0, 0) }, Err(EFAULT));
    assert_eq!(channel(O_APPEND), Err(EINVAL));
    let [a, b] = channel(O_NONBLOCK | O_CLOEXEC).unwrap();
    assert_eq!([a, b], [5, 6]);
    assert_eq!(fcntl(a, F_GETFD, 0), Ok(O_CLOEXEC));
    assert_eq!(fcntl(b, F_GETFL, 0), Ok(O_RDWR | O_NONBLOCK));
    assert_eq!(fstat(a).unwrap().kind, FT_PIPE);
    assert_eq!(lseek(a, 0, SEEK_SET), Err(ESPIPE));
    let mut buf = [0; CHANNEL_MESSAGE_MAX];
    assert_eq!(write(a, &[]), Ok(0));
    assert_eq!(write(a, &[0; CHANNEL_MESSAGE_MAX + 1]), Err(E2BIG));
    // SAFETY: invalid addresses must never publish or consume a message.
    assert_eq!(unsafe { raw(SYS_WRITE, a as u64, 0, 1) }, Err(EFAULT));
    assert_eq!(read(b, &mut buf), Err(EAGAIN));
    for i in 0..CHANNEL_DEPTH {
        assert_eq!(write(a, &[i as u8; CHANNEL_MESSAGE_MAX]), Ok(buf.len()));
    }
    assert_eq!(write(a, b"x"), Err(EAGAIN));
    assert_eq!(poll(&mut [event(a, POLLOUT)], 0), Ok(0));
    assert_eq!(write(b, b"reply"), Ok(5));
    assert_eq!(read(a, &mut buf), Ok(5));
    assert_eq!(&buf[..5], b"reply");
    assert_eq!(read(b, &mut buf[..1]), Err(E2BIG));
    assert_eq!(
        unsafe { raw(SYS_READ, b as u64, 0, buf.len() as u64) },
        Err(EFAULT)
    );
    let alias = dup2(a, 7).unwrap();
    close(a).unwrap();
    assert_eq!(poll(&mut [event(b, 0)], 0), Ok(0));
    close(alias).unwrap();
    let mut events = [event(b, POLLIN | POLLOUT)];
    assert_eq!(poll(&mut events, 0), Ok(1));
    assert_eq!(events[0].revents, POLLIN | POLLHUP);
    for i in 0..CHANNEL_DEPTH {
        assert_eq!(read(b, &mut buf), Ok(buf.len()));
        assert_eq!(buf, [i as u8; CHANNEL_MESSAGE_MAX]);
    }
    assert_eq!(read(b, &mut buf), Ok(0));
    assert_eq!(write(b, b"x"), Err(EPIPE));
    close(b).unwrap();

    let [a, b] = channel(0).unwrap();
    for _ in 0..CHANNEL_DEPTH {
        write(a, b"x").unwrap();
    }
    let child = fork().unwrap();
    if child == 0 {
        close(a).unwrap();
        sleep_ms(10).unwrap();
        for _ in 0..CHANNEL_DEPTH {
            assert_eq!(read(b, &mut buf), Ok(1));
        }
        assert_eq!(read(b, &mut buf), Ok(4));
        assert_eq!(&buf[..4], b"ping");
        write(b, b"pong").unwrap();
        sleep_ms(10).unwrap();
        exit(0)
    }
    close(b).unwrap();
    assert_eq!(write(a, b"ping"), Ok(4));
    assert_eq!(read(a, &mut buf), Ok(4));
    assert_eq!(&buf[..4], b"pong");
    let mut hung = [event(a, 0)];
    assert_eq!(poll(&mut hung, 2000), Ok(1));
    assert_eq!(hung[0].revents, POLLHUP);
    assert_eq!(read(a, &mut buf), Ok(0));
    let mut code = -1;
    wait(child, Some(&mut code)).unwrap();
    assert_eq!(code, status::exited(0));
    close(a).unwrap();
    // A blocked writer must also wake if the peer exits without reading.
    let [a, b] = channel(0).unwrap();
    for _ in 0..CHANNEL_DEPTH {
        write(a, b"x").unwrap();
    }
    let child = fork().unwrap();
    if child == 0 {
        close(a).unwrap();
        sleep_ms(10).unwrap();
        exit(0)
    }
    close(b).unwrap();
    assert_eq!(write(a, b"blocked"), Err(EPIPE));
    close(a).unwrap();
    wait(child, Some(&mut code)).unwrap();
    assert_eq!(code, status::exited(0));
    super::say(1, b"channel messages and hangup ok\n");
}
