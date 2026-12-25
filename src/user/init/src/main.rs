//! Minimal PID 1 smoke program until the shell can be spawned.
#![no_std]
#![no_main]

use snake_user_libc::{errno::ECHILD, exit, getpid, wait, write};

snake_user_libc::entry!(main);

extern "C" fn main(_: *const u8) -> ! {
    assert_eq!(getpid(), Ok(1));
    assert_eq!(wait(-1, None), Err(ECHILD));
    let message = b"SnakeOS init: PID 1 ready\n";
    assert_eq!(write(1, message), Ok(message.len()));
    exit(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    exit(101)
}
