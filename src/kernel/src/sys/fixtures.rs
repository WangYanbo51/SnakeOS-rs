//! Boot-only preemption and ELF probes, separate from the normal runner.
use super::*;
use crate::{
    arch::cpu::user::{Context, SYSCALL_TRAP},
    mm::address_space::AddressSpace,
    task::{sync::Mutex, thread},
};
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};
use snake_user_abi::errno::ENOSYS;
use snake_user_abi::layout::{USER_MMAP_BASE, USER_STACK_TOP};
use snake_user_abi::syscall::{SYS_EXIT, SYS_GETPID, SYS_WAIT, SYS_WRITE, SYS_YIELD};

const KILL: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/user/x86_64-unknown-none/release/rust-kill"
));
const FORK: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/user/x86_64-unknown-none/release/rust-fork"
));
const WAIT: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/user/x86_64-unknown-none/release/rust-wait"
));
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Resources {
    slots: usize,
    tcbs: usize,
    threads: usize,
    stack: usize,
    files: usize,
    fds: usize,
    pages: usize,
    available: usize,
}

pub(super) fn resources() -> Resources {
    use crate::mm::{address_space, heap};
    let enabled = cpu::irq_save();
    let threads = thread::stats();
    let (files, fds) = fd::counts();
    let free = heap::with_phys(|p| p.stats().free_pages).unwrap();
    // Heap segments stay reserved even after all allocations are freed.
    let snapshot = Resources {
        slots: process::unreaped(),
        tcbs: threads.tcbs,
        threads: threads.live,
        stack: threads.stack_bytes_live,
        files,
        fds,
        pages: address_space::live_pages(),
        available: free + heap::stats().total_bytes / snake_user_abi::layout::PAGE_SIZE as usize,
    };
    cpu::irq_restore(enabled);
    snapshot
}

pub(super) fn sample_wait() {
    if process::unreaped() == 1 {
        let free = crate::mm::heap::with_phys(|p| p.stats().free_pages).unwrap();
        crate::report!("proc.resources", "free={},snapshot={:?}", free, resources());
    }
}

static CALLS: [AtomicU64; (snake_user_abi::syscall::SYSCALL_MAX as usize).div_ceil(64)] =
    [const { AtomicU64::new(0) }; (snake_user_abi::syscall::SYSCALL_MAX as usize).div_ceil(64)];
pub(super) fn record(nr: u64) {
    if (1..=snake_user_abi::syscall::SYSCALL_MAX).contains(&nr) {
        let bit = (nr - 1) as usize;
        CALLS[bit / 64].fetch_or(1 << (bit % 64), SeqCst);
    }
}

// Disk stress tests count individual execs. Never print over a resident shell.
pub(super) static TRACE_DISK: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

pub(super) fn take_coverage() -> u32 {
    CALLS
        .iter()
        .map(|word| word.swap(0, SeqCst).count_ones())
        .sum()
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
    mov rax,{wide}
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
wide=const (1u64<<32)|SYS_GETPID,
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

fn output(_: usize, bytes: &[u8]) {
    // This is reached via SYS_WRITE. A sleeping lock would panic if
    // dispatch still ran on the IF=0 trap path.
    static CONSOLE: Mutex<()> = Mutex::new(());
    let _guard = CONSOLE.lock();
    crate::kprint!("{}", core::str::from_utf8(bytes).unwrap());
    if bytes == MESSAGE {
        OUTPUTS.fetch_add(1, SeqCst);
    }
    if bytes == b"Hello from Rust on SnakeOS!\n" {
        RUST_OUTPUTS.fetch_add(1, SeqCst);
    }
}

fn preempt(bit: u64, ticks: &mut u64, pid: i64, context: &mut Context, space: &mut AddressSpace) {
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

fn probe() -> Image {
    let mut space = AddressSpace::new().unwrap();
    space.install_fixture(program()).unwrap();
    let mut context = Context::new(USER_MMAP_BASE, USER_STACK_TOP);
    context.frame.rflags = 0x202;
    Image {
        space,
        thread: super::UserThread::new(context),
    }
}

fn elf(bytes: &[u8]) -> Image {
    Image::load(bytes, &[]).unwrap()
}

fn run_probe<const BIT: u64>(pid: i64, image: Image) -> i32 {
    let mut ticks = 0;
    execute(
        pid,
        image,
        fd::FdTable::standard(output),
        |pid, thread, space| preempt(BIT, &mut ticks, pid, &mut thread.context, space),
    )
}

fn run_test(pid: i64, image: Image) -> i32 {
    execute(pid, image, fd::FdTable::standard(output), |_, thread, _| {
        interrupts::irq_dispatch(&mut thread.context.frame)
    })
}

fn reap(pid: i64) -> Result<i32> {
    let mut raw = 0;
    process::wait(process::SUPERVISOR, pid, |status| {
        raw = status;
        Ok(())
    })
    .map_err(|_| Error::missing("test child"))?
    .expect("supervisor cannot be killed");
    Ok(raw)
}

// Force materialization failure during status delivery. The zombie must
// survive the failed copy, then become waitable by the supervisor.
fn wait_oom(pid: i64, mut image: Image) -> i32 {
    let child = process::spawn(pid, elf(FAULT), |_, _| status::exited(19)).unwrap();
    image.space.fail_next_frame = true;
    image.thread.context.frame.rax = SYS_WAIT;
    image.thread.context.frame.rdi = child as u64;
    image.thread.context.frame.rsi = snake_user_abi::layout::USER_STACK_BASE;
    assert!(matches!(
        dispatch::dispatch(
            pid,
            &mut super::ProcessResources {
                space: image.space,
                files: fd::FdTable::standard(output)
            },
            &mut image.thread,
            &mut super::threads::Pool::new()
        ),
        Outcome::Fault(14)
    ));
    // A failed copy may neither reap nor change the zombie. Leave it
    // behind so the supervisor must collect it after this parent exits.
    assert_eq!(
        process::wait(pid, child, |raw| {
            assert!(cpu::interrupts_enabled());
            assert_eq!(raw, status::exited(19));
            // Model a second reaper during the unlocked status copy.
            assert_eq!(
                process::try_wait(pid, child, |_| unreachable!()),
                Ok(Some(0))
            );
            Err(snake_user_abi::errno::EFAULT)
        }),
        Err(snake_user_abi::errno::EFAULT)
    );
    status::faulted(14)
}

pub(crate) fn selftest() -> Result<()> {
    fd::selftest();
    super::devices::selftest(&mut elf(HELLO).space);
    exec::test_rollback(HELLO, FAULT);
    let mut invalid = Context::new(u64::MAX, USER_STACK_TOP);
    invalid.frame.vector = SYSCALL_TRAP;
    assert!(!invalid.prepare_sysret());
    invalid.frame.rip = USER_MMAP_BASE;
    invalid.rsp = 0;
    assert!(!invalid.prepare_sysret());
    let baseline = thread::stats();

    process::ensure_supervisor().unwrap();
    // A failed worker publication leaves a sole COW owner able to write.
    let Image {
        space,
        thread: caller,
    } = elf(HELLO);
    let mut original = super::ProcessResources {
        space,
        files: fd::FdTable::standard(output),
    };
    let rsp = caller.context.rsp;
    let was = cpu::irq_save();
    thread::fail_next_tcb();
    let result = super::fork(
        snake_user_abi::layout::MAX_THREADS,
        None,
        process::SUPERVISOR,
        &mut original,
        &caller,
    );
    cpu::irq_restore(was);
    assert_eq!(result, Err(ENOMEM));
    original
        .space
        .write_record(rsp, &0u64.to_le_bytes())
        .unwrap();
    drop((original, caller));
    process::assert_idle();
    fd::assert_idle();
    crate::report!("proc.fork_rollback", "ok");
    // Fail after stack allocation, before publication of either TID or PID.
    let free_pages = || crate::mm::heap::with_phys(|p| p.stats().free_pages).unwrap();
    let before_failure = free_pages();
    let was = cpu::irq_save();
    thread::fail_next_tcb();
    assert_eq!(
        process::spawn(process::SUPERVISOR, probe(), run_probe::<1>),
        Err(ENOMEM)
    );
    cpu::irq_restore(was);
    let failed = thread::stats();
    assert_eq!(free_pages(), before_failure);
    assert_eq!(failed.spawned, baseline.spawned);
    assert_eq!(failed.stack_bytes_live, baseline.stack_bytes_live);
    process::assert_idle();
    let a = process::spawn(process::SUPERVISOR, probe(), run_probe::<1>).unwrap();
    let b = process::spawn(process::SUPERVISOR, probe(), run_probe::<2>).unwrap();
    for pid in [a, b] {
        assert_eq!(reap(pid)?, status::exited(pid as i32));
    }

    assert_eq!(
        process::supervise(elf(FAULT), wait_oom),
        Ok(status::faulted(14))
    );
    process::assert_idle();
    crate::report!("proc.rollback", "ok");
    // Fill the top page with strings, forcing the header into the page below.
    static FILL: [u8; snake_user_abi::layout::MAX_ARG_BYTES - 8] =
        [b'x'; snake_user_abi::layout::MAX_ARG_BYTES - 8];
    let args = Image::load(HELLO, &[b"hello", b"", &FILL]).unwrap();
    assert_eq!(process::supervise(args, run_test), Ok(status::exited(42)));
    crate::report!("user.argv", "ok");
    let mut files = fd::FdTable::standard(output);
    assert_eq!(files.input(b"ABCD"), Ok(3));
    let result = process::supervise(elf(FORK), move |pid, image| {
        execute(pid, image, files, |_, thread, _| {
            interrupts::irq_dispatch(&mut thread.context.frame)
        })
    });
    assert_eq!(result, Ok(status::exited(0)));
    process::assert_idle();
    fd::assert_idle();
    crate::report!("user.fork", "ok");
    // No other process spawns in this test. The only fork takes the next PID.
    let waiter = process::spawn(process::SUPERVISOR, elf(KILL), run_test).unwrap();
    let sleeper = waiter + 1;
    for _ in 0..64 {
        if process::parked(waiter) && process::parked(sleeper) {
            break;
        }
        thread::yield_now();
    }
    assert!(process::parked(waiter) && process::parked(sleeper));
    assert_eq!(process::kill(process::SUPERVISOR, waiter), Ok(0));
    assert_eq!(reap(waiter)?, status::killed());
    assert!(process::parked(sleeper));
    assert_eq!(process::kill(process::SUPERVISOR, sleeper), Ok(0));
    assert_eq!(reap(sleeper)?, status::killed());
    process::assert_idle();
    fd::assert_idle();
    crate::report!("user.kill_wait", "ok");
    let prior = process::blocked_waits();
    // Publish the family together, in FIFO order, so the parent can enter
    // WAIT before the fault. No test syscall or kernel-side status copy.
    let parent = elf(WAIT);
    let bad = elf(FAULT);
    let good = elf(HELLO);
    let was = cpu::irq_save();
    let pid = process::spawn(process::SUPERVISOR, parent, run_test).unwrap();
    assert_eq!(process::spawn(pid, bad, run_test), Ok(pid + 1));
    assert_eq!(process::spawn(pid, good, run_test), Ok(pid + 2));
    cpu::irq_restore(was);
    assert_eq!(reap(pid)?, status::exited(0));
    assert!(process::blocked_waits() > prior);
    process::assert_idle();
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
    fd::assert_idle();
    crate::report!("user.fd", "ok");
    crate::report!("user.rust", "ok");
    crate::report!("user.preempt", "ok");
    crate::report!("user.syscall", "ok");
    Ok(())
}
