use core::sync::atomic::AtomicU32;
use snake_user_libc::sync::{futex_cancel, futex_wait, futex_wake, Condvar, Mutex};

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

static WORD: AtomicU32 = AtomicU32::new(0);
static COUNT: Mutex<u32> = Mutex::new(0);
static CHANGED: Condvar = Condvar::new();

fn increment(_: usize) -> u32 {
    let mut count = COUNT.lock();
    *count += 1;
    CHANGED.notify_all();
    while *count < 3 {
        let (next, result) = CHANGED.wait(count, 2000);
        result.unwrap();
        count = next;
    }
    *count
}

fn synchronization() {
    assert_eq!(futex_wait(&WORD, 1, -1), Err(errno::EAGAIN));
    assert_eq!(futex_wait(&WORD, 0, -2), Err(errno::EINVAL));
    assert_eq!(futex_wait(&WORD, 0, 2), Err(errno::ETIMEDOUT));
    assert_eq!(futex_wake(&WORD, 1), Ok(0));
    let worker = thread::spawn(
        |_| {
            let (guard, result) = CHANGED.wait(COUNT.lock(), 2000);
            assert_eq!(result, Err(errno::EINTR));
            assert_eq!(*guard, 0);
            assert!(COUNT.try_lock().is_none());
            11
        },
        0,
    )
    .unwrap();
    loop {
        match futex_cancel(worker.id()) {
            Ok(()) => break,
            Err(errno::EAGAIN) => sleep_ms(1).unwrap(),
            _ => panic!("unexpected cancellation failure"),
        }
    }
    assert_eq!(worker.join(), Ok(11));
    assert_eq!(futex_cancel(1), Err(errno::EAGAIN));
    assert_eq!(futex_cancel(u64::MAX), Err(errno::ESRCH));
    let waiter = || {
        thread::spawn(
            |_| {
                futex_wait(&WORD, 0, 2000).unwrap();
                1
            },
            0,
        )
        .unwrap()
    };
    let one = waiter();
    let two = waiter();
    assert_eq!(futex_wake(&WORD, 0), Ok(0));
    for _ in 0..2 {
        while futex_wake(&WORD, 1).unwrap() == 0 {
            sleep_ms(1).unwrap();
        }
    }
    assert_eq!(one.join(), Ok(1));
    assert_eq!(two.join(), Ok(1));
    assert_eq!(futex_wake(&WORD, u32::MAX), Ok(0));
    let mut count = COUNT.lock();
    assert!(COUNT.try_lock().is_none());
    let a = thread::spawn(increment, 0).unwrap();
    let b = thread::spawn(increment, 0).unwrap();
    while *count < 2 {
        let (next, result) = CHANGED.wait(count, 2000);
        result.unwrap();
        count = next;
    }
    *count = 3;
    CHANGED.notify_all();
    drop(count);
    assert_eq!(a.join(), Ok(3));
    assert_eq!(b.join(), Ok(3));
    let (guard, result) = CHANGED.wait(COUNT.lock(), 2);
    assert_eq!(result, Err(errno::ETIMEDOUT));
    assert_eq!(*guard, 3);
    assert!(COUNT.try_lock().is_none());
    super::say(1, b"futex mutex condvar ok\n");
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
    assert_eq!(setuid(types::UID_GUEST), Err(errno::EBUSY));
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
    synchronization();
    super::say(1, b"threads preemption tls join ok\n");
}
