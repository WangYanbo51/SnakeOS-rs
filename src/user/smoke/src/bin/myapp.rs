#![no_std]
#![no_main]

use snake_user_libc::{exit, write};

snake_user_libc::entry!(main);

extern "C" fn main(_stack: *const u8) -> ! {
    let msg = b"Hello, from my app!\n";

    if write(1, msg).is_err() {
        exit(1);
    }
    exit(0)
}
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    exit(101)
}
