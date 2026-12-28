//! System-call orchestration above the scheduler and memory layers.
//! Only trusted programs are supported on this single CPU.
mod devices;
mod dispatch;
mod exec;
mod fd;
mod framebuffer;
pub(crate) use framebuffer::{install as install_display, Backend as DisplayBackend};
mod channel;
#[cfg(feature = "selftest")]
mod fixtures;
mod pipe;
mod threads;
#[cfg(feature = "selftest")]
pub(crate) use fixtures::selftest;

use crate::{
    arch::{cpu, interrupts},
    error::{Error, Result},
    mm::address_space::AddressSpace,
    task::{
        process,
        user::{Image, Trap, UserThread},
    },
};
use dispatch::Outcome;
use snake_user_abi::{
    errno::{neg, ENOMEM},
    status,
};

type Output = fn(usize, &[u8]);

// Owned by the process, never by the saved CPU context. Keep the
// potentially blocking descriptor teardown outside IRQ-disabled sections.
struct ProcessResources {
    space: AddressSpace,
    files: fd::FdTable,
}

fn fork(
    thread_limit: usize,
    group: Option<i64>,
    pid: i64,
    resources: &mut ProcessResources,
    thread: &UserThread,
) -> core::result::Result<i64, snake_user_abi::Errno> {
    let child = Image {
        thread: thread.fork()?,
        space: resources.space.fork()?,
    };
    let inherited = resources.files.try_clone()?;
    process::spawn_in(pid, child, group, move |pid, image| {
        execute_with_limit(thread_limit, pid, image, inherited, |_, thread, _| {
            interrupts::irq_dispatch(&mut thread.context.frame)
        })
    })
}

fn execute(
    pid: i64,
    image: Image,
    files: fd::FdTable,
    irq: impl FnMut(i64, &mut UserThread, &mut AddressSpace),
) -> i32 {
    execute_with_limit(snake_user_abi::layout::MAX_THREADS, pid, image, files, irq)
}

fn execute_with_limit(
    thread_limit: usize,
    pid: i64,
    image: Image,
    files: fd::FdTable,
    mut irq: impl FnMut(i64, &mut UserThread, &mut AddressSpace),
) -> i32 {
    let Image { space, mut thread } = image;
    let mut resources = ProcessResources { space, files };
    let mut pool = threads::Pool::new();
    pool.limit = thread_limit;
    cpu::irq_save();
    let raw = loop {
        // IF=0 from the last cancellation check through the user transition.
        // This also covers a new child killed before its first dispatch.
        match process::prepare_user(pid) {
            Err(()) => break status::killed(),
            Ok(Some(delivery)) => {
                if pool.retrying() {
                    pool.complete();
                    thread.context.frame.rax = neg(snake_user_abi::errno::EINTR) as u64;
                }
                if thread
                    .enter_handler(&mut resources.space, delivery)
                    .is_err()
                {
                    break status::faulted(14);
                }
            }
            Ok(None) => {}
        }
        let trap = if pool.retrying() {
            Trap::Syscall
        } else {
            thread.resume(&mut resources.space)
        };
        match trap {
            Trap::Irq => irq(pid, &mut thread, &mut resources.space),
            Trap::Fault(vector) => break status::faulted(vector),
            Trap::Syscall => {
                // Kernel CR3, stack and FX state have been restored. No
                // landing pointer is live, so this thread can block or yield.
                cpu::sti();
                let result = dispatch::dispatch(pid, &mut resources, &mut thread, &mut pool);
                let enabled = cpu::irq_save();
                assert!(enabled, "syscall returned with interrupts masked");
                match result {
                    Outcome::Killed => break status::killed(),
                    Outcome::Retry => pool.retry(),
                    Outcome::Park => thread.context.frame.rax = 0,
                    Outcome::Return(value) => {
                        pool.complete();
                        thread.context.frame.rax = value.unwrap_or_else(neg) as u64
                    }
                    Outcome::Replaced => continue,
                    Outcome::Exit(code) => break status::exited(code),
                    Outcome::Fault(vector) => break status::faulted(vector),
                }
            }
        }
        pool.schedule(pid, &mut thread);
    };
    // Last-close can block on the mount mutex. Check cancellation again
    // after cleanup, before the worker publishes its exit status.
    cpu::sti();
    drop(resources.files);
    cpu::irq_save();
    // A kill delivered inside a terminal syscall takes precedence too.
    let raw = if process::killed(pid) {
        status::killed()
    } else {
        raw
    };
    drop(thread);
    drop(resources.space);
    if let Some(vector) = status::fault_vector(raw) {
        crate::report!(Error; "proc.fault", "pid={},vector={}", pid, vector);
    }
    raw
}

/// # Safety
/// The boot caller must explicitly select a trusted program.
pub(crate) unsafe fn run_disk(
    bytes: &[u8],
    path: &str,
    init: bool,
    output: Output,
    poll: fn(),
    geometry: (u16, u16),
) -> Result<i32> {
    #[cfg(feature = "selftest")]
    let before = {
        fixtures::take_coverage();
        fixtures::resources()
    };
    let image = Image::load(bytes, &[path.as_bytes()]).map_err(|e| {
        if e == ENOMEM {
            Error::exhausted("disk ELF mapping")
        } else {
            Error::invalid("unsupported disk ELF")
        }
    })?;
    process::ensure_supervisor().map_err(|_| Error::exhausted("process table"))?;
    let name = process::Name::new(path);
    let mut files =
        fd::FdTable::try_standard(output).map_err(|_| Error::exhausted("standard descriptors"))?;
    files.poll = poll;
    files.geometry = geometry;
    let run = move |pid, image| {
        process::set_name(pid, name);
        execute(pid, image, files, |_, thread, _| {
            interrupts::irq_dispatch(&mut thread.context.frame)
        })
    };
    #[cfg(feature = "selftest")]
    fixtures::TRACE_DISK.store(true, core::sync::atomic::Ordering::Relaxed);
    let result = if init {
        process::run_init(image, run)
    } else {
        process::supervise(image, run)
    };
    #[cfg(feature = "selftest")]
    fixtures::TRACE_DISK.store(false, core::sync::atomic::Ordering::Relaxed);
    devices::reset();
    let raw = result.map_err(|e| {
        if e == ENOMEM {
            Error::exhausted("disk worker")
        } else {
            Error::corrupt("disk process lifecycle")
        }
    })?;
    #[cfg(feature = "selftest")]
    {
        process::assert_idle();
        fd::assert_idle();
        assert_eq!(before, fixtures::resources());
        crate::report!("syscall.disk_coverage", "{}", fixtures::take_coverage());
        crate::report!("proc.disk_reaped", "ok");
    }
    if init {
        crate::report!("user.init.status", "{}", raw);
    }
    Ok(raw)
}

/// Run `/init` from the mounted initramfs root as PID 1 and join it.
///
/// `argv` is chosen by the boot policy (normal resident mode or `verify`).
/// PID 1's lifecycle (`process::run_init`) drains any remaining children
/// before returning, so callers can safely decide on ACPI poweroff/fallback.
///
/// # Safety
/// The boot caller must explicitly select the trusted initramfs image.
pub(crate) unsafe fn run_initrd_init(
    bytes: &[u8],
    argv: &[&[u8]],
    output: Output,
    poll: fn(),
    geometry: (u16, u16),
) -> Result<i32> {
    let image = Image::load(bytes, argv).map_err(|e| {
        if e == ENOMEM {
            Error::exhausted("initrd init ELF mapping")
        } else {
            Error::invalid("unsupported initrd init ELF")
        }
    })?;
    process::ensure_supervisor().map_err(|_| Error::exhausted("process table"))?;
    let name = process::Name::new("/init");
    let mut files =
        fd::FdTable::try_standard(output).map_err(|_| Error::exhausted("standard descriptors"))?;
    files.poll = poll;
    files.geometry = geometry;
    let run = move |pid, image| {
        process::set_name(pid, name);
        execute(pid, image, files, |_, thread, _| {
            interrupts::irq_dispatch(&mut thread.context.frame)
        })
    };
    let result = process::run_init(image, run);
    devices::reset();
    let raw = result.map_err(|e| {
        if e == ENOMEM {
            Error::exhausted("initrd init worker")
        } else {
            Error::corrupt("initrd init process lifecycle")
        }
    })?;
    #[cfg(feature = "selftest")]
    fd::assert_idle();
    crate::report!("user.init.status", "{}", raw);
    Ok(raw)
}
