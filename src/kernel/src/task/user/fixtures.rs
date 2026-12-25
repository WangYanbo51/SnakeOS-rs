//! Boot-only preemption and ELF probes. No fixture bytes in production.
use super::*;
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};
use snake_user_abi::layout::{USER_MMAP_BASE, USER_STACK_TOP};

const WAIT: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/user/x86_64-unknown-none/release/rust-wait"
));
static BLOCKED: AtomicU64 = AtomicU64::new(0);
pub(super) fn blocked() {
    BLOCKED.fetch_add(1, SeqCst);
}
pub(super) fn unknown() {
    UNKNOWN.fetch_add(1, SeqCst);
}

const HELLO: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/user/x86_64-unknown-none/release/rust-hello"
));
const FAULT: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/user/x86_64-unknown-none/release/rust-fault"
));
static RUST_OUTPUTS: AtomicU64 = AtomicU64::new(0);
static TIMER_MASK: AtomicU64 = AtomicU64::new(0);
static SWITCHED: AtomicU64 = AtomicU64::new(0);
const MESSAGE: &[u8] = b"hello from user\n";
static OUTPUTS: AtomicU64 = AtomicU64::new(0);
static UNKNOWN: AtomicU64 = AtomicU64::new(0);

// Each process stores its PID on its private stack and in XMM1. It spins
// without yielding until a timer IRQ has switched to the other program.
// Deliberately set DF before SYSCALL to verify return flag sanitization.
core::arch::global_asm!(r#"
    .section .rodata
    .global snake_program_start
snake_program_start:
    mov eax, {getpid}
    syscall
    mov r12, rax
    movq xmm1, rax
    push rax
2:
    pause
    cmp byte ptr [rsp - 8], 0
    je 2b
    std
    mov eax, {unknown}
    syscall
    cmp rax, {enosys}
    jne 3f
    pushfq
    pop rbx
    and ebx, 0x600
    cmp ebx, 0x200
    jne 3f
    xor eax,eax
    syscall
    cmp rax,{enosys}
    jne 3f
    mov eax,{pending}
    syscall
    cmp rax,{enosys}
    jne 3f
    mov eax, {write}
    mov edi, 1
    lea rsi, [rip + 4f]
    mov edx, {length}
    syscall
    cmp rax, {length}
    jne 3f
    mov eax, {yield_nr}
    syscall
    test rax, rax
    jne 3f
    pop rbx
    cmp rbx, r12
    jne 3f
    movq rdi, xmm1
    cmp rdi, r12
    jne 3f
    mov eax, {exit}
    syscall
3:
    ud2
4:
    .ascii "hello from user\n"
    .global snake_program_end
snake_program_end:
    .section .text
"#,
length=const MESSAGE.len(),
pending=const snake_user_abi::syscall::SYS_SLEEP_MS,
getpid=const SYS_GETPID,write=const SYS_WRITE,exit=const SYS_EXIT,
yield_nr=const SYS_YIELD,unknown=const snake_user_abi::syscall::SYSCALL_MAX+1,enosys=const neg(ENOSYS));

fn program() -> &'static [u8] {
    extern "C" {
        static snake_program_start: u8;
        static snake_program_end: u8;
    }
    let start = core::ptr::addr_of!(snake_program_start);
    let end = core::ptr::addr_of!(snake_program_end);
    // SAFETY: immutable linker-delimited bytes in the same rodata section.
    unsafe { core::slice::from_raw_parts(start, end as usize - start as usize) }
}

pub(super) fn output(bytes: &[u8]) {
    if bytes == MESSAGE {
        OUTPUTS.fetch_add(1, SeqCst);
    }
    if bytes == b"Hello from Rust on SnakeOS!\n" {
        RUST_OUTPUTS.fetch_add(1, SeqCst);
    }
}

pub(super) fn preempt(
    bit: u64,
    ticks: &mut u64,
    pid: i64,
    context: &mut Context,
    space: &mut AddressSpace,
) {
    // Only count timer interrupts after GETPID has returned
    // via SYSRET and the program has saved its result.
    let timer = context.frame.vector == 32 && context.frame.r12 == pid as u64;
    assert_eq!((context.frame.cs, context.ss), (0x23, 0x1b));
    if timer {
        *ticks += 1;
        assert!(*ticks < 100, "no user preemption");
        TIMER_MASK.fetch_or(bit, SeqCst);
    }
    let before = TIMER_MASK.load(SeqCst);
    interrupts::irq_dispatch(&mut context.frame);
    if timer && before != 3 && TIMER_MASK.load(SeqCst) == 3 {
        SWITCHED.store(1, SeqCst);
    }
    if SWITCHED.load(SeqCst) == 1 && *ticks != 0 {
        space.write_record(USER_STACK_TOP - 16, &[1]).unwrap();
    }
}

fn probe(bit: u64) -> Image {
    let mut space = AddressSpace::new().unwrap();
    space.install_fixture(program()).unwrap();
    Image {
        space,
        context: Context::new(USER_MMAP_BASE, USER_STACK_TOP),
        mode: Mode::Preempt(bit),
    }
}

fn elf(bytes: &[u8]) -> Image {
    Image::load(bytes, Mode::Test).unwrap()
}

pub fn selftest() -> Result<()> {
    let mut invalid = Context::new(u64::MAX, USER_STACK_TOP);
    invalid.frame.vector = SYSCALL_TRAP;
    assert!(!invalid.prepare_sysret());
    invalid.frame.rip = USER_MMAP_BASE;
    invalid.rsp = 0;
    assert!(!invalid.prepare_sysret());
    let baseline = thread::stats();

    registry::ensure_supervisor().unwrap();
    // SAFETY: all workers run fixed programs and are reaped before gate restoration.
    let gate = unsafe { SyscallGate::install() };
    let a = registry::spawn(1, probe(1)).unwrap();
    let b = registry::spawn(1, probe(2)).unwrap();
    for pid in [a, b] {
        assert_eq!(reap(pid)?, status::exited(pid as i32));
    }

    // Publish the family together, in FIFO order, so the parent can enter
    // WAIT before the fault. No test syscall or kernel-side status copy.
    let parent = elf(WAIT);
    let bad = elf(FAULT);
    let good = elf(HELLO);
    let was = cpu::irq_save();
    let pid = registry::spawn(1, parent).unwrap();
    assert_eq!(registry::spawn(pid, bad), Ok(pid + 1));
    assert_eq!(registry::spawn(pid, good), Ok(pid + 2));
    cpu::irq_restore(was);
    assert_eq!(reap(pid)?, status::exited(0));
    assert!(BLOCKED.load(SeqCst) > 0);
    registry::assert_idle();
    drop(gate);
    crate::report!("user.wait", "ok");
    let after = thread::stats();
    assert_eq!(after.live, baseline.live);
    assert_eq!(after.stack_bytes_live, baseline.stack_bytes_live);
    assert_eq!(SWITCHED.load(SeqCst), 1);
    assert_eq!(UNKNOWN.load(SeqCst), 6);
    assert_eq!(OUTPUTS.load(SeqCst), 2);
    crate::report!("user.stdout", "{}", OUTPUTS.load(SeqCst));
    crate::report!("syscall.unknown", "{}", UNKNOWN.load(SeqCst));
    assert_eq!(RUST_OUTPUTS.load(SeqCst), 1);
    crate::report!("user.rust", "ok");
    crate::report!("user.preempt", "ok");
    crate::report!("user.syscall", "ok");
    Ok(())
}
