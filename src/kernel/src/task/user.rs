//! Single-CPU execution of trusted user programs. PID 1 is the boot
//! supervisor until an explicit init boot hands it a user image.
#[cfg(feature = "selftest")]
mod fixtures;
mod registry;
use super::thread;
use crate::{
    arch::{
        cpu::{
            self,
            user::{Context, SyscallGate, SYSCALL_TRAP},
        },
        interrupts,
    },
    error::{Error, Result},
    mm::address_space::AddressSpace,
};
#[cfg(feature = "selftest")]
pub use fixtures::selftest;
use snake_user_abi::{
    errno::{neg, EBADF, EFAULT, ENOMEM, ENOSYS},
    status,
    syscall::{SYS_EXIT, SYS_GETPID, SYS_WAIT, SYS_WRITE, SYS_YIELD},
    Errno,
};

enum Mode {
    Disk,
    #[cfg(feature = "selftest")]
    Preempt(u64),
    #[cfg(feature = "selftest")]
    Test,
}

struct Image {
    space: AddressSpace,
    context: Context,
    mode: Mode,
}
impl Image {
    fn load(bytes: &[u8], mode: Mode) -> core::result::Result<Self, Errno> {
        let (space, context) = AddressSpace::from_elf(bytes)?;
        Ok(Self {
            space,
            context,
            mode,
        })
    }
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
    #[cfg(feature = "selftest")]
    fixtures::output(&bytes[..n]);
    crate::log::write_fmt(format_args!("{}", text));
    n as i64
}

fn worker() {
    let (pid, image) = registry::take_image();
    let raw = execute(pid, image);
    registry::exit(pid, raw)
}

/// Runs on the owning scheduler thread. Returns with IF clear so a worker
/// can publish exit and switch stacks without a preemption window.
fn execute(pid: i64, image: Image) -> i32 {
    let Image {
        mut space,
        mut context,
        mode,
    } = image;
    context.frame.rflags = 0x202;
    let kernel = cpu::read_cr3();
    #[cfg(feature = "selftest")]
    let mut ticks = 0;
    let mut remaining = 5 * interrupts::TICK_HZ;
    cpu::irq_save();
    let status = loop {
        // SAFETY: trusted program, IF disabled until IRET/SYSRET. All traps
        // return on this thread's kernel stack before any scheduler call.
        unsafe {
            space.run_user(&mut context);
        }
        assert_eq!(cpu::read_cr3(), kernel);
        assert!(!cpu::interrupts_enabled());
        match context.frame.vector {
            32..=63 => {
                #[cfg(feature = "selftest")]
                if let Mode::Preempt(bit) = mode {
                    fixtures::preempt(bit, &mut ticks, pid, &mut context, &mut space);
                    continue;
                }
                interrupts::irq_dispatch(&mut context.frame);
                if context.frame.vector == 32 {
                    remaining -= 1;
                    if remaining == 0 {
                        break status::killed();
                    }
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
                    SYS_WAIT => registry::wait(pid, f.rdi as i64, |raw| {
                        if f.rsi != 0 {
                            space
                                .write_record(f.rsi, &raw.to_le_bytes())
                                .map_err(|_| EFAULT)?;
                        }
                        Ok(())
                    })
                    .unwrap_or_else(neg),
                    SYS_WRITE => write(
                        &mut space,
                        f.rdi as i32,
                        f.rsi,
                        f.rdx,
                        matches!(mode, Mode::Disk),
                    ),
                    _ => {
                        #[cfg(feature = "selftest")]
                        fixtures::unknown();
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

    // Back on the kernel root. Destroy mappings before publishing the
    // zombie. Only a different thread can reclaim the detached stack.
    drop(space);
    if let Some(vector) = status::fault_vector(status) {
        crate::report!("proc.fault", "pid={},vector={}", pid, vector);
    }
    status
}

fn reap(pid: i64) -> Result<i32> {
    let mut raw = 0;
    registry::wait(1, pid, |status| {
        raw = status;
        Ok(())
    })
    .map_err(|_| Error::missing("user child"))?;
    Ok(raw)
}

/// # Safety
/// Only run trusted boot programs on the single CPU. This is not a sandbox.
pub(crate) unsafe fn run_disk(bytes: &[u8], init: bool) -> Result<i32> {
    let image = Image::load(bytes, Mode::Disk).map_err(|e| {
        if e == ENOMEM {
            Error::exhausted("disk ELF mapping")
        } else {
            Error::invalid("unsupported disk ELF")
        }
    })?;
    registry::ensure_supervisor().map_err(|_| Error::exhausted("disk process table"))?;
    let gate = SyscallGate::install();
    let result = if init {
        // PID 1 already owns the boot thread. Never turn it into a zombie
        // or try to reclaim its static kernel stack.
        let was = cpu::irq_save();
        let raw = execute(1, image);
        cpu::irq_restore(was);
        crate::report!("user.init.status", "{}", raw);
        Ok(raw)
    } else {
        registry::spawn(1, image)
            .map_err(|_| Error::exhausted("disk worker"))
            .and_then(reap)
    };
    registry::assert_idle();
    drop(gate);
    result
}
