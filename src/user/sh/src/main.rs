//! Placeholder shell user program (stage 7.0 skeleton).
//!
//! Linked at `USER_BASE` as a static non-PIE ELF64 `ET_EXEC` by
//! `tools/mkuser.py`; stage 7f replaces the parked `_start` body with the
//! command loop (builtins, `/BIN/*.ELF` execution, pipes).
#![no_std]
#![no_main]

use core::panic::PanicInfo;

// Compile-time proof that the shared ABI layout is reachable from user code.
const _: () = assert!(snake_user_libc::layout::USER_BASE == 0x40_0000);

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    loop {
        core::hint::spin_loop();
    }
}

snake_user_libc::entry!(rust_main);

extern "C" fn rust_main(_initial_stack: *const u8) -> ! {
    // No syscall layer yet (stage 7c); park the CPU in user mode.
    loop {
        core::hint::spin_loop();
    }
}
