//! Shared checks for independent exec test images.
use snake_user_libc::layout::*;

pub(super) fn decimal(mut value: u64, out: &mut [u8; 20]) -> &[u8] {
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

/// SAFETY: stack is the kernel-supplied initial frame at _start.
pub(super) unsafe fn check(stack: *const u8, args: &[&[u8]], entry: u64, envc: usize) {
    assert!((stack as u64).is_multiple_of(USER_STACK_ALIGN));
    let word = |i: usize| unsafe { stack.cast::<u64>().add(i).read() };
    let n = args.len();
    assert_eq!(word(0), n as u64);
    assert_eq!(word(n + 1), 0);
    assert_eq!(word(n + 2 + envc), 0);
    assert!(word(n + 5 + envc) == AT_ENTRY && word(n + 6 + envc) == entry);
    for (i, expected) in args.iter().enumerate() {
        let addr = word(i + 1);
        assert!(addr >= stack as u64 + (n as u64 + envc as u64 + 11) * 8);
        assert!(addr < USER_STACK_TOP - expected.len() as u64);
        let bytes = unsafe { core::slice::from_raw_parts(addr as *const u8, expected.len() + 1) };
        assert!(&bytes[..expected.len()] == *expected && bytes[expected.len()] == 0);
    }
}
