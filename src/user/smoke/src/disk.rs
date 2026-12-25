//! Built by mkuser.py and supplied on a separate FAT32 volume only.
//! Exercises initial FAT32 load and two successful `SYS_EXEC` replacements.
#![no_std]
#![no_main]

use snake_user_libc::{
    close, dup2, errno, exec, exec_raw, exit, fcntl, getpid,
    layout::{MAX_ARGS, MAX_ARG_BYTES, MAX_PATH},
    lseek,
    types::*,
    write, yield_now,
};

snake_user_libc::entry!(main);

fn word(stack: *const u8, index: usize) -> u64 {
    // SAFETY: caller passes indices inside the initial ABI stack header.
    unsafe { stack.cast::<u64>().add(index).read() }
}

fn arg(stack: *const u8, index: usize) -> &'static [u8] {
    let ptr = word(stack, index + 1) as *const u8;
    let mut len = 0usize;
    while len < MAX_ARG_BYTES {
        // SAFETY: exec wrote this NUL-terminated string into our own stack.
        if unsafe { ptr.add(len).read() } == 0 {
            // SAFETY: bytes before NUL lie in the initial stack.
            return unsafe { core::slice::from_raw_parts(ptr, len) };
        }
        len += 1;
    }
    exit(111)
}

fn decimal(mut value: u64, out: &mut [u8; 20]) -> &[u8] {
    let mut i = out.len();
    loop {
        i -= 1;
        out[i] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            return &out[i..];
        }
    }
}

fn parse_decimal(bytes: &[u8]) -> u64 {
    let mut value = 0u64;
    for &b in bytes {
        if !b.is_ascii_digit() {
            exit(112);
        }
        value = value * 10 + u64::from(b - b'0');
    }
    value
}

fn say(fd: i32, bytes: &[u8]) {
    assert_eq!(write(fd, bytes), Ok(bytes.len()));
}

fn initial_stage() -> ! {
    let pid = getpid().unwrap();
    assert!(pid > 1);
    assert_eq!(yield_now(), Ok(()));
    assert_eq!(getpid(), Ok(pid));
    assert_eq!(dup2(1, 3), Ok(3));
    assert_eq!(fcntl(3, F_SETFD, O_CLOEXEC), Ok(0));
    assert_eq!(dup2(1, 4), Ok(4));

    assert_eq!(exec(b"/BIN/NOPE.ELF", &[b"x"]), Err(errno::ENOENT));
    assert_eq!(exec(b"/BIN", &[b"x"]), Err(errno::EISDIR));
    assert_eq!(exec(b"/BIN/../BIN", &[b"x"]), Err(errno::EISDIR));
    assert_eq!(exec(b"BIN/HELLO.ELF", &[b"x"]), Err(errno::EINVAL));
    assert_eq!(exec(b"", &[b"x"]), Err(errno::EINVAL));
    assert_eq!(exec(b"/BIN/TXT.ELF", &[b"x"]), Err(errno::ENOEXEC));
    let many = [b"x".as_slice(); MAX_ARGS];
    assert_eq!(exec(b"/BIN/HELLO.ELF", &many), Err(errno::E2BIG));

    let target = b"/BIN/HELLO.ELF";
    let (tp, tl) = (target.as_ptr() as u64, target.len() as u64);
    assert_eq!(unsafe { exec_raw(tp, tl, 0, 1) }, Err(errno::EINVAL));
    assert_eq!(unsafe { exec_raw(0, 4, 0, 0) }, Err(errno::EFAULT));
    assert_eq!(
        unsafe { exec_raw(tp, (MAX_PATH + 1) as u64, 0, 0) },
        Err(errno::EINVAL)
    );
    assert_eq!(unsafe { exec_raw(tp, tl, 1, 1) }, Err(errno::EFAULT));
    let bad_string = [1u64];
    assert_eq!(
        unsafe { exec_raw(tp, tl, bad_string.as_ptr() as u64, 1) },
        Err(errno::EFAULT)
    );
    assert_eq!(unsafe { exec_raw(tp, tl, 1, u64::MAX) }, Err(errno::E2BIG));
    let wide = [b'a'; MAX_ARG_BYTES];
    let wide_ptr = [wide.as_ptr() as u64];
    assert_eq!(
        unsafe { exec_raw(tp, tl, wide_ptr.as_ptr() as u64, 1) },
        Err(errno::E2BIG)
    );

    assert_eq!(getpid(), Ok(pid));
    assert_eq!(fcntl(3, F_GETFD, 0), Ok(O_CLOEXEC));
    assert_eq!(fcntl(4, F_GETFD, 0), Ok(0));
    say(1, b"exec errors preserved\n");

    let mut pid_buf = [0u8; 20];
    let _ = exec(
        b"/BIN/INIT.ELF",
        &[b"exec-child", decimal(pid, &mut pid_buf)],
    );
    exit(102)
}

fn after_init_exec(stack: *const u8) -> ! {
    assert_eq!(getpid().unwrap(), parse_decimal(arg(stack, 1)));
    assert_eq!(fcntl(3, F_GETFD, 0), Err(errno::EBADF));
    assert_eq!(close(3), Err(errno::EBADF));
    assert_eq!(fcntl(4, F_GETFD, 0), Ok(0));
    assert_eq!(lseek(4, 0, SEEK_CUR), Err(errno::ESPIPE));
    say(4, b"exec CLOEXEC ok\n");
    assert_eq!(dup2(4, 1), Ok(1));
    let _ = exec(b"/BIN/HELLO.ELF", &[]);
    exit(103)
}

fn after_empty_exec() -> ! {
    say(1, b"Hello from FAT32 on SnakeOS!\n");
    say(1, b"exec argc0 ok\n");
    exit(0)
}

extern "C" fn main(initial_stack: *const u8) -> ! {
    assert!((initial_stack as usize).is_multiple_of(16));
    let argc = word(initial_stack, 0) as usize;
    assert!(
        argc < MAX_ARGS && word(initial_stack, argc + 1) == 0 && word(initial_stack, argc + 2) == 0
    );
    if argc == 1 && arg(initial_stack, 0) == b"/BIN/HELLO.ELF" {
        initial_stage()
    } else if argc == 2 && arg(initial_stack, 0) == b"exec-child" {
        after_init_exec(initial_stack)
    } else if argc == 0 {
        after_empty_exec()
    } else {
        exit(105)
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    exit(101)
}
