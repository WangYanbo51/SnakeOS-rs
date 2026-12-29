//! Direct shell boot and the two-lifecycle PID 1 verification fixture.
#![no_std]
#![no_main]
mod supervisor;
snake_user_libc::entry!(main);

extern "C" fn main(initial_stack: *const u8) -> ! {
    // SAFETY: initial_stack comes directly from the ELF entry point.
    let verify = unsafe { snake_user_libc::first_arg_is(initial_stack, b"verify") };
    supervisor::run(verify, None)
}
