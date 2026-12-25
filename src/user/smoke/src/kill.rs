//! The supervisor waits for both tasks to park before killing the waiter
//! and then its adopted child. Neither syscall may return to user mode.
#![no_std]
#![no_main]
use snake_user_libc::{exit, fork, sleep_ms, wait};

snake_user_libc::entry!(main);

extern "C" fn main(_: *const u8) -> ! {
    let child = fork().unwrap();
    if child == 0 {
        sleep_ms(600_000).unwrap();
        exit(102)
    }
    wait(child, None).unwrap();
    exit(103)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    exit(101)
}
