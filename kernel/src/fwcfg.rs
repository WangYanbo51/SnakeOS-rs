//! Minimal QEMU `fw_cfg` reader (I/O port interface, selector 0x510 / data
//! 0x511) used to pass boot-time test hints from `scripts/run-qemu.py`.
//!
//! The regression harness injects two optional named files:
//!   - `opt/snakeos/mode`   = "legacy" | "apic" | "auto"
//!   - `opt/snakeos/action` = "poweroff" | "reboot"
//!
//! On real hardware (no fw_cfg) the signature check fails and every lookup
//! returns `None`, so the kernel falls back to automatic backend detection.

use crate::cpu::{inb, outw};

const PORT_SELECTOR: u16 = 0x510;
const PORT_DATA: u16 = 0x511;
const KEY_SIGNATURE: u16 = 0x0000;
const KEY_FILE_DIR: u16 = 0x0019;
const MAX_FILE_ENTRIES: u32 = 256;

#[inline]
fn select(key: u16) {
    // SAFETY: fw_cfg I/O ports; reading/writing them on real hardware without
    // fw_cfg is harmless (the signature check fails).
    unsafe { outw(PORT_SELECTOR, key) };
}

#[inline]
fn read_u8() -> u8 {
    // SAFETY: as above.
    unsafe { inb(PORT_DATA) }
}

fn read_be16() -> u16 {
    let hi = read_u8() as u16;
    let lo = read_u8() as u16;
    (hi << 8) | lo
}

fn read_be32() -> u32 {
    let mut v = 0u32;
    for _ in 0..4 {
        v = (v << 8) | read_u8() as u32;
    }
    v
}

/// Read the named fw_cfg file into `buf`. Returns the number of bytes read.
pub fn read_file(name: &str, buf: &mut [u8]) -> Option<usize> {
    select(KEY_SIGNATURE);
    let mut sig = [0u8; 4];
    for b in sig.iter_mut() {
        *b = read_u8();
    }
    if &sig != b"QEMU" {
        return None;
    }

    select(KEY_FILE_DIR);
    let count = read_be32();
    if count == 0 || count > MAX_FILE_ENTRIES {
        return None;
    }
    for _ in 0..count {
        let size = read_be32();
        let key = read_be16();
        let _reserved = read_be16();
        let mut fname = [0u8; 56];
        for b in fname.iter_mut() {
            *b = read_u8();
        }
        let flen = fname.iter().position(|&c| c == 0).unwrap_or(56);
        if &fname[..flen] == name.as_bytes() {
            let n = size as usize;
            if n > buf.len() {
                return None;
            }
            select(key);
            for b in buf[..n].iter_mut() {
                *b = read_u8();
            }
            return Some(n);
        }
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ModeHint {
    Auto,
    Legacy,
    Apic,
}

impl ModeHint {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Legacy => "legacy",
            Self::Apic => "apic",
        }
    }
}

/// Requested IRQ/timer backend. `None` when no hint was provided.
pub fn mode_hint() -> Option<ModeHint> {
    let mut buf = [0u8; 32];
    let n = read_file("opt/snakeos/mode", &mut buf)?;
    let s = core::str::from_utf8(&buf[..n]).ok()?.trim();
    match s {
        "legacy" | "pic" => Some(ModeHint::Legacy),
        "apic" => Some(ModeHint::Apic),
        "auto" => Some(ModeHint::Auto),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Poweroff,
    Reboot,
}

impl Action {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Poweroff => "poweroff",
            Self::Reboot => "reboot",
        }
    }
}

/// Requested post-init ACPI action (used by the poweroff/reboot regression).
pub fn action() -> Option<Action> {
    let mut buf = [0u8; 32];
    let n = read_file("opt/snakeos/action", &mut buf)?;
    let s = core::str::from_utf8(&buf[..n]).ok()?.trim();
    match s {
        "poweroff" => Some(Action::Poweroff),
        "reboot" => Some(Action::Reboot),
        _ => None,
    }
}
