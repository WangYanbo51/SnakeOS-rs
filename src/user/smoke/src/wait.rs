//! A parent for the boot test. The kernel starts its two children in order.
#![no_std]
#![no_main]

use snake_user_libc::{
    errno::{ECHILD, EFAULT, EINVAL, EPERM, ESRCH},
    exit, fork, getpid, kill,
    layout::USER_STACK_TOP,
    sleep_ms, status, syscall, wait,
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
    // The failed wait left the faulted child a zombie. Kill is a no-op.
    assert_eq!(kill(child), Ok(()));
    let mut raw = -1;
    assert_eq!(wait(child, Some(&mut raw)), Ok(child));
    assert_eq!(raw, status::faulted(6));
    assert_eq!(wait(child, None), Err(ECHILD));
    assert_eq!(kill(child), Err(ESRCH));
    assert_eq!(wait(-1, Some(&mut raw)), Ok(child + 1));
    assert_eq!(raw, status::exited(0));
    assert_eq!(wait(-1, None), Err(ECHILD));
    assert_eq!(kill(0), Err(EINVAL));
    assert_eq!(kill(i64::MIN), Err(EINVAL));
    assert_eq!(kill(1), Err(EPERM));
    assert_eq!(kill(i64::MAX), Err(ESRCH));
    assert_eq!(sleep_ms(-1), Err(EINVAL));
    assert_eq!(sleep_ms(600_001), Err(EINVAL));
    sleep_ms(0).unwrap();
    let victim = fork().unwrap();
    if victim == 0 {
        kill(getpid().unwrap() as i64).unwrap();
        exit(102)
    }
    assert_eq!(wait(victim, Some(&mut raw)), Ok(victim));
    assert_eq!(raw, status::killed());
    let spinner = fork().unwrap();
    if spinner == 0 {
        loop {
            core::hint::spin_loop();
        }
    }
    // The target cannot voluntarily enter the kernel.
    sleep_ms(2).unwrap();
    kill(spinner).unwrap();
    kill(spinner).unwrap();
    assert_eq!(wait(spinner, Some(&mut raw)), Ok(spinner));
    assert_eq!(raw, status::killed());
    exit(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    exit(101)
}
