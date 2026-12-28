//! One-shot Ring 3 service. FD 3 is the only inherited application endpoint.
//! Add the bytes of a delegated read-only file to a shared accumulator.
#![no_std]
#![no_main]
use core::sync::atomic::{AtomicU64, Ordering};
use snake_user_libc::{layout::PAGE_SIZE, types::*, *};
use snake_user_libipc::{receive_packet, send_packet, LIMIT};

snake_user_libc::entry!(main);
const PORT: i32 = 3;

extern "C" fn main(_: *const u8) -> ! {
    assert_eq!(getuid(), Ok(UID_GUEST));
    assert_eq!(getgid(), Ok(UID_GUEST));
    assert_eq!(open(b"/dev/kmsg", O_RDONLY), Err(errno::EACCES));
    let mut packet = [0; LIMIT];
    let request = receive_packet(PORT, &mut packet).unwrap().unwrap();
    assert_eq!((request.op, request.data), (1, b"sum".as_slice()));
    let input = recv_fd(PORT).unwrap();
    let shared = recv_fd(PORT).unwrap();
    assert_eq!(fcntl(input, F_GETFD, 0), Ok(O_CLOEXEC));
    assert_eq!(fcntl(shared, F_GETFD, 0), Ok(O_CLOEXEC));
    assert_eq!(write(input, b"x"), Err(errno::EBADF));
    let addr = mmap_file(shared, PAGE_SIZE, PAGE_SIZE, PROT_READ | PROT_WRITE).unwrap();
    close(shared).unwrap();
    let mut bytes = [0; 128];
    let mut sum = 0u64;
    loop {
        let n = read(input, &mut bytes).unwrap();
        if n == 0 {
            break;
        }
        sum += bytes[..n].iter().map(|b| *b as u64).sum::<u64>();
    }
    close(input).unwrap();
    // SAFETY: both processes access the aligned word only as AtomicU64.
    unsafe {
        (*(addr as *const AtomicU64)).fetch_add(sum, Ordering::SeqCst);
        munmap(addr, PAGE_SIZE).unwrap();
    }
    send_packet(PORT, 2, request.id, b"done").unwrap();
    exit(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    exit(101)
}
