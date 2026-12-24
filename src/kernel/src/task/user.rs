//! Trusted, independently mapped CPL3 programs. Each kernel thread
//! owns its stopped context and address space. Never schedule under TABLE.
use super::thread;
use crate::{
    arch::{
        cpu::{
            self,
            user::{Context, SyscallGate, SYSCALL_TRAP},
        },
        interrupts,
        sync::IrqLock,
    },
    error::{Error, Result},
    mm::address_space::AddressSpace,
};
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};
use snake_logic::process::ProcessTable;
use snake_user_abi::{
    errno::{neg, EBADF, ENOMEM, ENOSYS},
    layout::{USER_MMAP_BASE, USER_STACK_TOP},
    status,
    syscall::{SYS_EXIT, SYS_GETPID, SYS_WRITE, SYS_YIELD},
};

const HELLO: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/user/x86_64-unknown-none/release/rust-hello"
));
const FAULT: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/user/x86_64-unknown-none/release/rust-fault"
));
static RUST_OUTPUTS: AtomicU64 = AtomicU64::new(0);
static TABLE: IrqLock<Option<ProcessTable<()>>> = IrqLock::new(None);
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

// Early ASCII stdout for trusted fixtures. Limit each transfer to a
// single bounded kernel buffer until the FD and console layers arrive.
fn write(space: &mut AddressSpace, fd: i32, addr: u64, len: u64, disk: bool) -> i64 {
    if fd != 1 {
        return neg(EBADF);
    }
    if addr.checked_add(len).is_none() {
        return neg(snake_user_abi::errno::EFAULT);
    }
    let mut bytes = [0; 128];
    let count = bytes.len().min(len as usize);
    let n = match space.copy_from_user(addr, &mut bytes[..count]) {
        Ok(n) => n,
        Err(e) => return neg(e),
    };
    for b in &mut bytes[..n] {
        if !b.is_ascii_graphic() && !matches!(*b, b' ' | b'\n') {
            *b = b'?';
        }
    }
    let text = core::str::from_utf8(&bytes[..n]).unwrap();
    if disk {
        // Do not interpret guest text as structured regression reports.
        for line in text.lines() {
            crate::kprintln!("[user] {}", line);
        }
        return n as i64;
    }
    if &bytes[..n] == MESSAGE {
        OUTPUTS.fetch_add(1, SeqCst);
    }
    if &bytes[..n] == b"Hello from Rust on SnakeOS!\n" {
        RUST_OUTPUTS.fetch_add(1, SeqCst);
    }
    crate::log::write_fmt(format_args!("{}", text));
    n as i64
}

type Prepared = (AddressSpace, Context);
// One-shot handoff to the thread entry, whose signature takes no arguments.
static DISK: IrqLock<Option<Prepared>> = IrqLock::new(None);

enum Program {
    Disk,
    Preempt(u64),
    Rust(&'static [u8]),
}

fn worker(program_kind: Program) {
    let (mut space, mut context) = match program_kind {
        Program::Preempt(_) => {
            let mut space = AddressSpace::new().unwrap();
            space.install_fixture(program()).unwrap();
            (space, Context::new(USER_MMAP_BASE, USER_STACK_TOP))
        }
        Program::Disk => DISK.lock().take().expect("prepared disk image"),
        Program::Rust(elf) => AddressSpace::from_elf(elf).unwrap(),
    };
    let pid = TABLE.lock().as_mut().unwrap().spawn(1, || Ok(())).unwrap();
    context.frame.rflags = 0x202;
    let kernel = cpu::read_cr3();
    let mut ticks = 0;
    let mut remaining = 5 * interrupts::TICK_HZ;
    let was = cpu::irq_save();
    let status = loop {
        // SAFETY: trusted test program, IF disabled until IRET/SYSRET. All traps
        // return on this thread's kernel stack before any scheduler call.
        unsafe {
            space.run_fixture(&mut context);
        }
        assert_eq!(cpu::read_cr3(), kernel);
        assert!(!cpu::interrupts_enabled());
        match context.frame.vector {
            32..=63 => {
                let Program::Preempt(bit) = program_kind else {
                    interrupts::irq_dispatch(&mut context.frame);
                    if context.frame.vector == 32 {
                        remaining -= 1;
                        if remaining == 0 {
                            break status::killed();
                        }
                    }
                    continue;
                };
                // Only count timer interrupts after GETPID has returned
                // via SYSRET and the program has saved its result.
                let timer = context.frame.vector == 32 && context.frame.r12 == pid as u64;
                assert_eq!((context.frame.cs, context.ss), (0x23, 0x1b));
                if timer {
                    ticks += 1;
                    assert!(ticks < 100, "no user preemption");
                    TIMER_MASK.fetch_or(bit, SeqCst);
                }
                let before = TIMER_MASK.load(SeqCst);
                interrupts::irq_dispatch(&mut context.frame);
                if timer && before != 3 && TIMER_MASK.load(SeqCst) == 3 {
                    SWITCHED.store(1, SeqCst);
                }
                if SWITCHED.load(SeqCst) == 1 && ticks != 0 {
                    space.write_record(USER_STACK_TOP - 16, &[1]).unwrap();
                }
            }
            14 => {
                if space
                    .user_fault(context.cr2, context.frame.error_code)
                    .is_err()
                {
                    break status::faulted(14);
                }
            }
            SYSCALL_TRAP => {
                if !context.prepare_sysret() {
                    break status::faulted(13);
                }
                let f = &mut context.frame;
                let result = match f.rax {
                    SYS_GETPID => pid,
                    SYS_YIELD => {
                        thread::yield_now();
                        0
                    }
                    SYS_EXIT => break status::exited(f.rdi as i32),
                    SYS_WRITE => write(
                        &mut space,
                        f.rdi as i32,
                        f.rsi,
                        f.rdx,
                        matches!(program_kind, Program::Disk),
                    ),
                    _ => {
                        UNKNOWN.fetch_add(1, SeqCst);
                        neg(ENOSYS)
                    }
                };
                if result == neg(ENOMEM) {
                    break status::faulted(14);
                }
                f.rax = result as u64;
            }
            vector @ 0..=31 => break status::faulted(vector as u8),
            other => panic!(
                "unexpected user trap {} rip={:#x}",
                other, context.frame.rip
            ),
        }
    };
    cpu::irq_restore(was);

    drop(space);
    TABLE.lock().as_mut().unwrap().exit(pid, status).unwrap();
}

pub fn selftest() -> Result<()> {
    let mut invalid = Context::new(u64::MAX, USER_STACK_TOP);
    invalid.frame.vector = SYSCALL_TRAP;
    assert!(!invalid.prepare_sysret());
    invalid.frame.rip = USER_MMAP_BASE;
    invalid.rsp = 0;
    assert!(!invalid.prepare_sysret());
    let baseline = thread::stats();
    *TABLE.lock() = Some(ProcessTable::new(()).map_err(|_| Error::exhausted("user table"))?);
    // SAFETY: only the fixed programs can enter user mode in this test.
    let gate = unsafe { SyscallGate::install() };
    let a = thread::spawn(|| worker(Program::Preempt(1)))?;
    let b = thread::spawn(|| worker(Program::Preempt(2)))?;
    thread::join(a)?;
    thread::join(b)?;
    // A faulting user ELF must not prevent the next program from running.
    thread::join(thread::spawn(|| worker(Program::Rust(FAULT)))?)?;
    assert_eq!(RUST_OUTPUTS.load(SeqCst), 0);
    thread::join(thread::spawn(|| worker(Program::Rust(HELLO)))?)?;
    drop(gate);
    let mut table = TABLE.lock().take().unwrap();
    for (pid, expected) in [
        (2, status::exited(2)),
        (3, status::exited(3)),
        (4, status::faulted(6)),
        (5, status::exited(0)),
    ] {
        assert_eq!(
            table.try_wait(1, pid, |_, raw| {
                assert_eq!(raw, expected);
                Ok(())
            }),
            Ok(Some(pid))
        );
    }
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

/// # Safety
/// Only run a trusted, explicitly selected QEMU test program. The early
/// syscall gate and scheduler are single-CPU boot fixtures, not a sandbox.
pub(crate) unsafe fn run_disk(bytes: &[u8]) -> Result<i32> {
    let image = AddressSpace::from_elf(bytes).map_err(|e| {
        if e == ENOMEM {
            Error::exhausted("disk ELF mapping")
        } else {
            Error::invalid("unsupported disk ELF")
        }
    })?;
    let table = ProcessTable::new(()).map_err(|_| Error::exhausted("disk process table"))?;
    let before = thread::stats();
    *TABLE.lock() = Some(table);
    *DISK.lock() = Some(image);
    let gate = SyscallGate::install();
    let result = thread::spawn(|| worker(Program::Disk)).and_then(thread::join);
    drop(gate);
    let mut table = TABLE.lock().take().unwrap();
    let pending = DISK.lock().take();
    result?;
    if pending.is_some()
        || thread::stats().live != before.live
        || thread::stats().stack_bytes_live != before.stack_bytes_live
    {
        return Err(Error::corrupt("disk worker did not release its stack"));
    }
    let mut status = None;
    table
        .try_wait(1, -1, |_, raw| {
            status = Some(raw);
            Ok(())
        })
        .map_err(|_| Error::missing("disk child"))?;
    status.ok_or(Error::missing("disk exit status"))
}
