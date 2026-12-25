//! Ring 3 memory and fork probe. The boot harness supplies FD 3 containing ABCD.
#![no_std]
#![no_main]
use core::ptr::{read_volatile, write_volatile};
use snake_user_libc::{
    brk, close,
    errno::{EFAULT, EINVAL, ENOMEM},
    exit, fcntl, fork, getpid,
    layout::{PAGE_SIZE as P, USER_MMAP_BASE as BASE, USER_MMAP_TOP as TOP},
    lseek, mmap, munmap, read_raw, status,
    types::*,
    wait,
};

snake_user_libc::entry!(main);

const PRIVATE: u32 = MAP_ANONYMOUS | MAP_PRIVATE;
const SHARED: u32 = MAP_ANONYMOUS | MAP_SHARED;

fn reap(pid: i64, expected: i32) {
    let mut raw = -1;
    assert_eq!(wait(pid, Some(&mut raw)), Ok(pid));
    assert_eq!(raw, expected);
}

extern "C" fn main(_: *const u8) -> ! {
    // SAFETY: only raw addresses returned by the kernel are accessed.
    // The parent waits for child completion before observing shared writes.
    unsafe { exercise() }
}

unsafe fn exercise() -> ! {
    let start = brk(0).unwrap();
    assert_eq!(brk(start + 1), Err(EINVAL));
    assert_eq!(brk(start - P), Err(EINVAL));
    assert_eq!(brk(start + P), Ok(start + P));
    let heap = start as *mut u8;
    assert_eq!(read_volatile(heap), 0);
    write_volatile(heap, 13);
    assert_eq!(brk(start), Ok(start));
    brk(start + P).unwrap();
    assert_eq!(read_volatile(heap), 0);
    write_volatile(heap, 17);

    assert_eq!(mmap(1, 0, PROT_READ, PRIVATE), Err(EINVAL));
    assert_eq!(mmap(0, P, PROT_WRITE | PROT_EXEC, PRIVATE), Err(EINVAL));
    assert_eq!(mmap(0, P, 0, PRIVATE | MAP_SHARED), Err(EINVAL));
    let private = mmap(u64::MAX, P + 1, PROT_WRITE, PRIVATE).unwrap();
    assert_eq!(private, BASE);
    let shared = mmap(0, 2 * P, PROT_WRITE, SHARED).unwrap();
    assert_eq!(shared, BASE + 2 * P);
    let ro = mmap(0, P, PROT_READ, PRIVATE).unwrap();
    assert_eq!(mmap(0, TOP - BASE, 0, PRIVATE), Err(ENOMEM));
    write_volatile(private as *mut u8, 11);
    write_volatile(shared as *mut u8, 12);
    assert_eq!(read_volatile(ro as *const u8), 0);
    assert_eq!(fcntl(3, F_SETFD, O_CLOEXEC), Ok(0));
    let parent = getpid().unwrap();
    let child = fork().unwrap();
    if child == 0 {
        assert_ne!(getpid().unwrap(), parent);
        assert_eq!(brk(0), Ok(start + P));
        assert_eq!(read_volatile(heap), 17);
        write_volatile(heap, 88);
        assert_eq!(read_volatile(heap), 88);
        assert_eq!(read_volatile(shared as *const u8), 12);
        write_volatile(shared as *mut u8, 21);
        write_volatile((shared + P) as *mut u8, 22);
        munmap(shared, 2 * P).unwrap();
        assert_eq!(fcntl(3, F_GETFD, 0), Ok(O_CLOEXEC));
        fcntl(3, F_SETFD, 0).unwrap();
        fcntl(3, F_SETFL, O_NONBLOCK).unwrap();
        assert_eq!(read_raw(3, ro, 1), Err(EFAULT));
        assert_eq!(lseek(3, 0, SEEK_CUR), Ok(0));
        assert_eq!(read_raw(3, private, 1), Ok(1));
        assert_eq!(read_volatile(private as *const u8), b'A');
        assert_eq!(read_raw(3, private + P, 1), Ok(1));
        assert_eq!(read_volatile((private + P) as *const u8), b'B');
        assert_eq!(read_raw(3, private + 2 * P - 1, 2), Ok(1));
        close(3).unwrap();
        exit(37);
    }
    reap(child, status::exited(37));
    assert_eq!(read_volatile(heap), 17);
    assert_eq!(read_volatile(private as *const u8), 11);
    assert_eq!(read_volatile((private + P) as *const u8), 0);
    assert_eq!(read_volatile(shared as *const u8), 21);
    assert_eq!(read_volatile((shared + P) as *const u8), 22);
    assert_eq!(fcntl(3, F_GETFD, 0), Ok(O_CLOEXEC));
    assert_eq!(fcntl(3, F_GETFL, 0), Ok(O_RDONLY | O_NONBLOCK));
    assert_eq!(lseek(3, 0, SEEK_CUR), Ok(3));
    assert_eq!(read_raw(3, private, 1), Ok(1));
    assert_eq!(read_volatile(private as *const u8), b'D');
    assert_eq!(
        mmap(private + P, 2 * P, PROT_WRITE, PRIVATE | MAP_FIXED),
        Ok(private + P)
    );
    assert_eq!(read_volatile(shared as *const u8), 0);
    assert_eq!(read_volatile((shared + P) as *const u8), 22);
    let bad = fork().unwrap();
    if bad == 0 {
        // Deliberate user protection fault, with no Rust reference.
        core::arch::asm!("mov byte ptr [{}], 1", in(reg) ro, options(nostack));
        exit(99);
    }
    reap(bad, status::faulted(14));
    munmap(private, 5 * P).unwrap();
    munmap(private, P).unwrap();
    brk(start).unwrap();
    exit(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    exit(101)
}
