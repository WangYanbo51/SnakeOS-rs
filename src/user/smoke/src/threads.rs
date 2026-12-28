use core::sync::atomic::{AtomicU64, Ordering::SeqCst};
use snake_user_libc::{errno, status::SIGINT, thread, *};

static PROGRESS: AtomicU64 = AtomicU64::new(0);

fn spin(arg: usize) -> u32 {
    assert!(thread::id().unwrap() > 1);
    // SAFETY: spawn installed a fresh TLS page for this worker.
    unsafe {
        thread::tls().add(1).write_volatile(arg as u64);
    }
    assert_eq!(sigmask(0), Ok(1 << SIGINT));
    PROGRESS.store(1, SeqCst);
    while PROGRESS.load(SeqCst) == 1 {
        core::hint::spin_loop();
    }
    // SAFETY: the page is owned until join.
    unsafe {
        assert_eq!(thread::tls().add(1).read_volatile(), arg as u64);
    }
    arg as u32
}

fn writer(fd: usize) -> u32 {
    sleep_ms(10).unwrap();
    write(fd as i32, b"t").unwrap();
    close(fd as i32).unwrap();
    123
}

pub(super) fn check() {
    assert_eq!(thread::id(), Ok(1));
    let mut tls = [0u64; 2];
    tls[0] = tls.as_ptr() as u64;
    tls[1] = 77;
    // SAFETY: the main TLS block stays live through the final reset.
    unsafe {
        thread::set_tls(tls[0]).unwrap();
    }
    assert_eq!(sigmask(1 << SIGINT), Ok(0));
    let handle = thread::spawn(spin, 91).unwrap();
    assert_eq!(handle.id(), 2);
    while PROGRESS.load(SeqCst) == 0 {
        core::hint::spin_loop();
    }
    assert_eq!(fork(), Err(errno::EBUSY));
    assert_eq!(exec(b"/BIN/HELLO.ELF", &[]), Err(errno::EBUSY));
    assert_eq!(sigmask(0), Ok(1 << SIGINT));
    // SAFETY: the main block is still installed.
    unsafe {
        assert_eq!(thread::tls().add(1).read_volatile(), 77);
    }
    PROGRESS.store(2, SeqCst);
    assert_eq!(handle.join(), Ok(91));
    // Reap in reverse order and exceed the slot limit over successive rounds.
    for i in 0..9 {
        let first = thread::spawn(|n| n as u32, i).unwrap();
        let second = thread::spawn(|_| u32::MAX, 0).unwrap();
        assert!(second.id() > first.id());
        assert_eq!(second.join(), Ok(u32::MAX));
        assert_eq!(fork(), Err(errno::EBUSY));
        assert_eq!(first.join(), Ok(i as u32));
    }
    let [r, w] = pipe(0).unwrap();
    let handle = thread::spawn(writer, w as usize).unwrap();
    let mut byte = [0];
    assert_eq!(read(r, &mut byte), Ok(1));
    assert_eq!(byte, [b't']);
    assert_eq!(handle.join(), Ok(123));
    assert_eq!(close(w), Err(errno::EBADF));
    close(r).unwrap();
    // SAFETY: no references into the TLS page survive the reset.
    unsafe {
        thread::set_tls(0).unwrap();
    }
    super::say(1, b"threads preemption tls join ok\n");
}
