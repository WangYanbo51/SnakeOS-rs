//! A deliberately invalid opcode must terminate only this process.
#![no_std]
#![no_main]

snake_user_libc::entry!(main);

extern "C" fn main(_: *const u8) -> ! {
    // SAFETY: the fixture explicitly expects #UD and never resumes.
    unsafe { core::arch::asm!("ud2", options(noreturn, nostack)) }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    snake_user_libc::exit(101)
}
