//! Built by mkuser.py and supplied on a separate FAT32 volume only.
#![no_std]
#![no_main]

use snake_user_libc::{exit, getpid, write, yield_now};

snake_user_libc::entry!(main);

extern "C" fn main(_: *const u8) -> ! {
    let pid = getpid().unwrap();
    yield_now().unwrap();
    assert!(pid > 1 && getpid() == Ok(pid));
    let message = b"Hello from FAT32 on SnakeOS!\n";
    assert!(write(1, message) == Ok(message.len()));
    exit(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    exit(101)
}
