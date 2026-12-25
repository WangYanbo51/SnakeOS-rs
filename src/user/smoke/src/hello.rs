//! Independent Ring 3 smoke program. No kernel symbols or shared memory.
#![no_std]
#![no_main]

use snake_user_libc::{exit, getpid, write, yield_now};

snake_user_libc::entry!(main);

fn check_descriptors() -> i32 {
    use snake_user_libc::{
        close, dup2,
        errno::{EBADF, EINVAL, ESPIPE},
        fcntl,
        layout::MAX_FDS,
        lseek,
        types::*,
    };
    assert_eq!(write(0, &[]), Err(EBADF));
    assert_eq!(write(2, &[]), Ok(0));
    assert_eq!(lseek(1, 0, SEEK_CUR), Err(ESPIPE));
    assert_eq!(fcntl(1, 99, 0), Err(EINVAL));
    assert_eq!(fcntl(1, F_SETFD, u32::MAX), Ok(0));
    assert_eq!(dup2(1, 1), Ok(1));
    assert_eq!(fcntl(1, F_GETFD, 0), Ok(O_CLOEXEC));
    assert_eq!(dup2(1, MAX_FDS as i32), Err(EBADF));
    assert_eq!(dup2(-1, 1), Err(EBADF));
    let alias = dup2(1, 7).unwrap();
    assert_eq!(alias, 7);
    assert_eq!(fcntl(alias, F_GETFD, 0), Ok(0));
    assert_eq!(fcntl(alias, F_SETFL, u32::MAX), Ok(0));
    assert_eq!(fcntl(1, F_GETFL, 0), Ok(O_WRONLY | O_NONBLOCK));
    assert_eq!(fcntl(2, F_GETFL, 0), Ok(O_WRONLY));
    assert_eq!(close(1), Ok(()));
    assert_eq!(close(1), Err(EBADF));
    assert_eq!(dup2(1, 1), Err(EBADF));
    assert_eq!(write(1, &[]), Err(EBADF));
    alias
}

extern "C" fn main(initial_stack: *const u8) -> ! {
    let pid = getpid().unwrap();
    assert!(pid > 1 && (initial_stack as usize).is_multiple_of(16));
    use snake_user_libc::{abi::USER_ABI_VERSION, layout::*};
    // SAFETY: the kernel supplies an aligned ABI frame. Bound argc before
    // indexing the fixed header and check string ranges before reading them.
    let word = |i: usize| unsafe { initial_stack.cast::<u64>().add(i).read() };
    let argc = word(0) as usize;
    assert!(argc < MAX_ARGS);
    assert!(word(argc + 1) == 0 && word(argc + 2) == 0);
    let aux = |i: usize| word(argc + 3 + i);
    assert!(aux(0) == AT_PAGESZ && aux(1) == PAGE_SIZE);
    assert!(aux(2) == AT_ENTRY && aux(3) == USER_BASE);
    assert!(aux(4) == AT_ABI_VERSION && aux(5) == USER_ABI_VERSION as u64);
    assert!(aux(6) == AT_NULL && aux(7) == 0);
    let arg = |i: usize, len: usize| {
        let addr = word(i + 1);
        assert!(addr >= initial_stack as u64 + (argc as u64 + 11) * 8);
        assert!(addr < USER_STACK_TOP - len as u64);
        // SAFETY: the bytes and terminator lie in the initial stack.
        let bytes = unsafe { core::slice::from_raw_parts(addr as *const u8, len + 1) };
        assert_eq!(bytes[len], 0);
        &bytes[..len]
    };
    match argc {
        0 => (),
        1 => assert!(arg(0, 14) == b"/BIN/HELLO.ELF"),
        3 => {
            assert!(arg(0, 5) == b"hello" && arg(1, 0).is_empty());
            assert!(arg(2, MAX_ARG_BYTES - 8).iter().all(|&b| b == b'x'));
            exit(42)
        }
        _ => exit(101),
    }
    let alias = check_descriptors();
    yield_now().unwrap();
    assert_eq!(getpid(), Ok(pid));
    let mut rest = &b"Hello from Rust on SnakeOS!\n"[..];
    while !rest.is_empty() {
        let n = write(alias, rest).unwrap();
        assert!(n != 0);
        rest = &rest[n..];
    }
    exit(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    exit(101)
}
