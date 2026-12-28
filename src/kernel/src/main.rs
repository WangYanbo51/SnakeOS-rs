//! SnakeOS-rs kernel.
//!
//! Booted by `snake-loader` at a fixed physical address (see `linker.ld` and
//! `boot-abi`). Entry details live in `entry.rs`: `_start` switches to the
//! kernel's own stack and calls `kmain(rdi = &BootConfig)` with interrupts off.
//! `kmain` only forwards to `boot::BootContext::boot`, which sequences the
//! fixed initialization order and keeps boot-time snapshots (see `boot.rs`).
//!
//! Ground rules kept throughout:
//! - never touch the firmware's IDT/GDT/stack; build our own first,
//! - no printing or service calls after hand-off (serial + our framebuffer),
//! - interrupts stay disabled until all IF=0-only init (GDT/IDT, page tables,
//!   ACPI parsing) is done; then either the legacy 8259 PIC + PIT or the
//!   modern LAPIC + IOAPIC + LAPIC timer take over,
//! - interrupt handlers never draw, print normal logs or allocate,
//! - no static multi-megabyte buffers: memory comes from the UEFI map.
//!
//! Production boot can run an explicitly selected disk ELF. Self-tests are a
//! development tool: they are compiled only with `--features selftest` (used
//! by `scripts/check.ps1`) and must never run in a normal boot. Snake runs as a user ELF.

#![no_std]
#![no_main]

extern crate alloc;

mod arch;
mod block;
mod boot;
#[cfg(feature = "selftest")]
mod diag;
mod drivers;
mod entry;
mod error;
mod fs;
mod input;
mod log;
mod mm;
mod serial;
mod sys;
mod task;
mod ui;

// Non-loadable ELF metadata read by scripts/qemu/build_info.py.
// Magic, format version, feature bits (selftest, disk-write, source-write, persistent-root), reserved.
#[used]
#[link_section = ".snakeos.build"]
static BUILD_INFO: [u8; 12] = {
    let mut info = *b"SNAKEOS\0\x01\0\0\0";
    info[9] = cfg!(feature = "selftest") as u8
        | ((cfg!(feature = "disk-write") as u8) << 1)
        | ((cfg!(feature = "source-write") as u8) << 2)
        | ((cfg!(feature = "persistent-root") as u8) << 3);
    info
};

use core::panic::PanicInfo;

use boot_abi::BootConfig;

use arch::cpu;

// ---------------------------------------------------------------------------
// Logging macros
// ---------------------------------------------------------------------------
//
// The macros only call the `log` base (which depends on `core` alone); serial
// and console output are sinks registered by `BootContext::boot`. No layer is
// forced to reference `ui` because it logs.

#[macro_export]
macro_rules! kprint {
    ($($arg:tt)*) => {{
        $crate::log::emit(module_path!(), $crate::log::Level::Info, core::format_args!($($arg)*), false);
    }};
}

#[macro_export]
macro_rules! kprintln {
    () => { $crate::kprintln!("") };
    ($level:ident; $($arg:tt)*) => {{
        $crate::log::emit(module_path!(), $crate::log::Level::$level, core::format_args!($($arg)*), true);
    }};
    ($($arg:tt)*) => { $crate::kprintln!(Info; $($arg)*) };
}

/// Machine-readable status line: `[report] key=value`.
///
/// This is the contract regression scripts assert on. Free-form `[kernel]`
/// log lines are for humans and may be reworded at any time; reported keys
/// and their values are the stable interface (`scripts/check.ps1` parses
/// these lines into a map and checks keys/values, never prose).
#[macro_export]
macro_rules! report {
    ($level:ident; $key:literal, $($arg:tt)*) => {{
        $crate::kprintln!($level; "[report] {}={}", $key, core::format_args!($($arg)*));
    }};
    ($key:literal, $($arg:tt)*) => { $crate::report!(Info; $key, $($arg)*) };
}

/// Run a development self-test; compiled to nothing unless `selftest` is on.
#[macro_export]
macro_rules! selftest {
    ($call:expr) => {
        #[cfg(feature = "selftest")]
        if let Err(e) = $call {
            fatal(e);
        }
    };
}

#[panic_handler]
fn panic_handler(info: &PanicInfo) -> ! {
    kprintln!();
    kprintln!(Error; "[kernel] !!! PANIC !!!");
    if let Some(loc) = info.location() {
        kprintln!(Error; "[kernel] at {}:{}", loc.file(), loc.line());
    }
    kprintln!(Error; "[kernel] {}", info.message());
    cpu::halt_loop();
}

#[no_mangle]
pub extern "C" fn kmain(boot: *const BootConfig) -> ! {
    boot::BootContext::boot(boot)
}
