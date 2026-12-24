//! Independent Ring 3 smoke program. No kernel symbols or shared memory.
#![no_std]
#![no_main]

use snake_user_libc::{exit, getpid, write, yield_now};

snake_user_libc::entry!(main);

extern "C" fn main(initial_stack: *const u8) -> ! {
    let pid = getpid().unwrap();
    assert!(pid > 1 && (initial_stack as usize).is_multiple_of(16));
    // SAFETY: this fixture is started with the empty argv/envp ABI layout.
    // Read the words individually, without borrowing the initial stack.
    let word = |i: usize| unsafe { initial_stack.cast::<u64>().add(i).read() };
    use snake_user_libc::{abi::USER_ABI_VERSION, layout::*};
    assert!(word(0) == 0 && word(1) == 0 && word(2) == 0);
    assert!(word(3) == AT_PAGESZ && word(4) == PAGE_SIZE);
    assert!(word(5) == AT_ENTRY && word(6) == USER_BASE);
    assert!(word(7) == AT_ABI_VERSION && word(8) == USER_ABI_VERSION as u64);
    assert!(word(9) == AT_NULL && word(10) == 0);
    yield_now().unwrap();
    assert_eq!(getpid(), Ok(pid));
    let mut rest = &b"Hello from Rust on SnakeOS!\n"[..];
    while !rest.is_empty() {
        let n = write(1, rest).unwrap();
        assert!(n != 0);
        rest = &rest[n..];
    }
    exit(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    exit(101)
}
