//! Intermediate exec image. Calling the old entry VA would trap immediately.
#![no_std]
#![no_main]
mod exec_stack;
use snake_user_libc::{
    close, dup2, errno, exec, exit, fcntl, getpid, layout::USER_BASE, lseek, types::*, write,
};

core::arch::global_asm!(
    r#"
    .pushsection .text.exec_pad,"ax"
    .rept 8
    ud2
    .endr
    .popsection
"#
);
snake_user_libc::entry!(main);

extern "C" fn main(stack: *const u8) -> ! {
    let mut buf = [0; 20];
    let pid = exec_stack::decimal(getpid().unwrap(), &mut buf);
    // SAFETY: the entry trampoline forwards the initial stack.
    unsafe {
        let env = snake_user_libc::Environment::from_stack(stack).unwrap();
        assert_eq!(env.get(b"LANG"), Some(b"zh_CN".as_slice()));
        let mut cwd = [0; 4];
        assert_eq!(snake_user_libc::getcwd(&mut cwd), Ok(4));
        assert_eq!(&cwd, b"/BIN");
        exec_stack::check(stack, &[b"exec-child", pid], USER_BASE + 16, 1);
    }
    assert_eq!(fcntl(3, F_GETFD, 0), Err(errno::EBADF));
    assert_eq!(close(3), Err(errno::EBADF));
    assert_eq!(fcntl(4, F_GETFD, 0), Ok(0));
    assert_eq!(lseek(4, 0, SEEK_CUR), Err(errno::ESPIPE));
    assert_eq!(close(5), Err(errno::EBADF));
    let mut buf = [0; 2];
    assert_eq!(snake_user_libc::read(6, &mut buf), Ok(2));
    assert_eq!(&buf, b"LF");
    let msg = b"exec CLOEXEC ok\n";
    assert_eq!(write(4, msg), Ok(msg.len()));
    assert_eq!(dup2(4, 1), Ok(1));
    let _ = exec(b"/BIN/HELLO.ELF", &[]);
    exit(103)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    exit(101)
}
