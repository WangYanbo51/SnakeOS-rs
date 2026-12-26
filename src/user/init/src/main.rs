//! Explicit FAT32 disk-init (`POST_ACTION_USER_INIT`) PID 1 lifecycle smoke test.
//! The initramfs resident PID 1 lives in `initd.rs` (`INITD.ELF`).
#![no_std]
#![no_main]

use snake_user_libc::{
    errno::{ECHILD, EPERM},
    exit, fork, getpid, kill, sleep_ms, status, wait, write,
};

snake_user_libc::entry!(main);

extern "C" fn main(_: *const u8) -> ! {
    assert_eq!(getpid(), Ok(1));
    assert_eq!(wait(-1, None), Err(ECHILD));
    assert_eq!(kill(1), Err(EPERM));
    let worker = fork().unwrap();
    if worker == 0 {
        let parent = getpid().unwrap() as i64;
        let child = fork().unwrap();
        if child == 0 {
            // Terminating the immediate parent makes us an orphan. The
            // kernel must transfer even an already exited orphan to init.
            kill(parent).unwrap();
            exit(37)
        }
        let _ = wait(child, None);
        exit(102)
    }
    let mut raw = -1;
    assert_eq!(wait(worker, Some(&mut raw)), Ok(worker));
    assert_eq!(raw, status::killed());
    assert!(wait(-1, Some(&mut raw)).unwrap() > worker);
    assert_eq!(raw, status::exited(37));
    assert_eq!(wait(-1, None), Err(ECHILD));
    let adopted = b"SnakeOS init: orphan reaped\n";
    assert_eq!(write(1, adopted), Ok(adopted.len()));

    // Leave a live child behind. Shutdown must interrupt it and reap it.
    if fork().unwrap() == 0 {
        sleep_ms(600_000).unwrap();
        exit(103)
    }
    let message = b"SnakeOS init: PID 1 ready\n";
    assert_eq!(write(1, message), Ok(message.len()));
    exit(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    exit(101)
}
