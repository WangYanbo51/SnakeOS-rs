//! Boot and runtime diagnostics (the single consumer of driver/input internals).
//!
//! Compiled only with `--features selftest`: production builds carry no
//! diagnostic summary, no per-frame polling and no sample buffers. `main` and
//! the former `ui::demo_host` used to reach into `drivers::xhci` and `input` diagnostic
//! accessors directly, and the demo loop locked the xHCI controller every
//! frame to look for new HID samples. Diagnostics now live behind this module:
//! the boot summary is printed once from `main`, and the main loop calls
//! [`poll`] (a single atomic check when nothing new arrived) plus [`watch_ps2`]
//! during the boot console hold. Drivers and input keep their accessors
//! crate-private.
//!
//! This module only depends on `arch`, `drivers` and `input`; it never draws
//! or manipulates UI state.

use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::acpi::AcpiInfo;
use crate::drivers::xhci;
use crate::input;
use crate::kprintln;

/// Verify the static log ring captured the boot log and replays exactly its
/// current occupancy; report capacity/bytes/lost.
pub fn selftest_log() -> crate::error::Result<()> {
    let stats = crate::log::ring_stats();
    if stats.bytes == 0 || stats.capacity != crate::log::RING_SIZE {
        return Err(crate::error::Error::corrupt(
            "log: ring empty or bad capacity",
        ));
    }
    let mut replayed = 0usize;
    crate::log::replay(|chunk| replayed += chunk.len());
    if replayed != stats.bytes {
        return Err(crate::error::Error::corrupt(
            "log: replay length differs from ring occupancy",
        ));
    }
    crate::report!("log.ring", "ok");
    crate::report!("log.ring.capacity", "{}", stats.capacity);
    crate::report!("log.ring.bytes", "{}", stats.bytes);
    crate::report!("log.ring.lost", "{}", stats.lost);
    Ok(())
}

/// One-shot flags for the boot-console PS/2 arrival lines.
static PS2_IRQ_SEEN: AtomicBool = AtomicBool::new(false);
static PS2_POLL_SEEN: AtomicBool = AtomicBool::new(false);

/// Print the persistent boot-screen diagnostics near the end of boot: input
/// readiness, 8042 status/command byte, the IOAPIC GSI used for ISA IRQ1 and
/// the xHCI/HID endpoint dump.
pub fn boot_summary(acpi: &AcpiInfo) {
    let (ps2_irq, ps2_kbd, ps2_mouse) = input::ps2_status();
    let (usb_ep, usb_kbd, usb_mouse) = xhci::ready_summary();
    kprintln!(
        "[input] ready: PS/2 irq {} scan-ack {} mouse {}; USB endpoints {} (keyboard {}, mouse {})",
        u8::from(ps2_irq),
        u8::from(ps2_kbd),
        u8::from(ps2_mouse),
        usb_ep,
        u8::from(usb_kbd),
        u8::from(usb_mouse)
    );
    // Persistent diagnostics at the bottom of the boot screen (the earlier
    // init lines scroll away): 8042 status/command byte and the IOAPIC GSI
    // used for ISA IRQ1, then one line per USB HID endpoint describing its
    // decoder and report map.
    let (cmd_before, cmd_want, cmd_after) = input::ps2_cmd_debug();
    let ps2_st = input::ps2_port_status();
    let (gsi_kbd, gsi_flags) = acpi.isa_gsi(1);
    let (cb, cw, ca) = (
        cmd_before.unwrap_or(0xFF),
        cmd_want.unwrap_or(0xFF),
        cmd_after.unwrap_or(0xFF),
    );
    let cmd_ok = cmd_before.is_some() && cmd_after.is_some() && cmd_after == cmd_want;
    kprintln!(
        "[input] ps2: 8042 status {:#04x}, cmd {:#04x} -> {:#04x} -> readback {:#04x} ({}), ISA IRQ1 -> GSI{} flags {:#06x}, x2apic {} lapic id {}",
        ps2_st,
        cb,
        cw,
        ca,
        if cmd_ok { "ok" } else { "mismatch" },
        gsi_kbd,
        gsi_flags,
        u8::from(crate::arch::apic::x2apic_enabled()),
        crate::arch::apic::lapic_id()
    );
    xhci::dump_input();
    let dropped = crate::log::dropped();
    if dropped != 0 {
        kprintln!(
            "[kernel] log: {} line(s) dropped before a sink was registered",
            dropped
        );
    }
}

/// Print any new HID samples once. Cheap when nothing new arrived.
pub fn poll() {
    xhci::dump_new_samples();
}

/// One-shot boot-console diagnostics for PS/2 traffic: show as soon as the
/// keyboard actually delivers a byte to IRQ1 (and which scancode), or when
/// bytes only arrive through the polling fallback.
pub fn watch_ps2() {
    if !PS2_IRQ_SEEN.load(Ordering::Relaxed) {
        let hits = input::ps2_irq_hits();
        if hits > 0 {
            PS2_IRQ_SEEN.store(true, Ordering::Relaxed);
            if let Some(byte) = input::ps2_first_byte() {
                kprintln!(
                    "[input] PS/2 IRQ1 active: {} byte(s), first scancode {:#04x}",
                    hits,
                    byte
                );
            }
        }
    }
    if !PS2_POLL_SEEN.load(Ordering::Relaxed) {
        let hits = input::ps2_poll_hits();
        if hits > 0 {
            PS2_POLL_SEEN.store(true, Ordering::Relaxed);
            if let Some(byte) = input::ps2_poll_first() {
                kprintln!(
                    "[input] PS/2 data via polling (IRQ1 not delivered): {} byte(s), first scancode {:#04x}",
                    hits,
                    byte
                );
            }
        }
    }
}
