//! A parent for the boot test. The kernel starts its two children in order.
#![no_std]
#![no_main]

use snake_user_libc::{
    errno::{ECHILD, EFAULT, EINVAL},
    exit, getpid,
    layout::USER_STACK_TOP,
    status, syscall, wait,
};

snake_user_libc::entry!(main);

extern "C" fn main(_: *const u8) -> ! {
    let child = getpid().unwrap() as i64 + 1;
    assert_eq!(wait(0, None), Err(EINVAL));
    let mut result: i64;
    // SAFETY: pass a deliberately invalid numeric address without ever
    // constructing an invalid Rust reference. This record crosses the stack top.
    unsafe {
        core::arch::asm!("syscall", inlateout("rax") syscall::SYS_WAIT => result,
            in("rdi") child, in("rsi") USER_STACK_TOP - 2,
            lateout("rcx") _, lateout("r11") _, options(nostack));
    }
    assert_eq!(result, -i64::from(EFAULT));
    let mut raw = -1;
    assert_eq!(wait(child, Some(&mut raw)), Ok(child));
    assert_eq!(raw, status::faulted(6));
    assert_eq!(wait(child, None), Err(ECHILD));
    assert_eq!(wait(-1, Some(&mut raw)), Ok(child + 1));
    assert_eq!(raw, status::exited(0));
    assert_eq!(wait(-1, None), Err(ECHILD));
    exit(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    exit(101)
}
