//! QEMU `fw_cfg` file lookup (I/O port interface, selector 0x510 / data
//! 0x511), used by the regression harness to pass boot hints to the firmware
//! loader. On real hardware the signature check fails and everything returns
//! the default (`auto` / no action).
//!
//! The result is published to the kernel as explicit `BootConfig` fields
//! (`irq_mode`, `post_action`, `ps2_mode`, `flags`); the kernel never touches
//! fw_cfg itself.

use core::arch::asm;

const PORT_SELECTOR: u16 = 0x510;
const PORT_DATA: u16 = 0x511;
const KEY_SIGNATURE: u16 = 0x0000;
const KEY_FILE_DIR: u16 = 0x0019;
const MAX_FILE_ENTRIES: u32 = 256;

#[inline]
unsafe fn outw(port: u16, value: u16) {
    // SAFETY: caller guarantees ring-0 port I/O is allowed.
    unsafe { asm!("out dx, ax", in("dx") port, in("ax") value, options(nomem, nostack)) };
}

#[inline]
unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    // SAFETY: caller guarantees ring-0 port I/O is allowed.
    unsafe {
        asm!("in al, dx", out("al") value, in("dx") port, options(nomem, nostack));
    }
    value
}

fn select(key: u16) {
    // SAFETY: x86-64 UEFI runs at ring 0; fw_cfg is either present or the
    // signature probe below fails harmlessly.
    unsafe { outw(PORT_SELECTOR, key) };
}

fn read_u8() -> u8 {
    // SAFETY: as above.
    unsafe { inb(PORT_DATA) }
}

fn read_be16() -> u16 {
    ((read_u8() as u16) << 8) | read_u8() as u16
}

fn read_be32() -> u32 {
    let mut v = 0u32;
    for _ in 0..4 {
        v = (v << 8) | read_u8() as u32;
    }
    v
}

fn read_file(name: &str, buf: &mut [u8]) -> Option<usize> {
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

/// Map the harness hint onto the ABI constant. Unknown strings fall back to
/// the automatic policy rather than failing the boot.
pub fn irq_mode() -> u32 {
    let mut buf = [0u8; 32];
    let Some(n) = read_file("opt/snakeos/mode", &mut buf) else {
        return boot_abi::IRQ_MODE_AUTO;
    };
    match core::str::from_utf8(&buf[..n]).map(str::trim) {
        Ok("legacy") | Ok("pic") => boot_abi::IRQ_MODE_LEGACY,
        Ok("apic") => boot_abi::IRQ_MODE_APIC,
        _ => boot_abi::IRQ_MODE_AUTO,
    }
}

pub fn post_action() -> u32 {
    let mut buf = [0u8; 32];
    let Some(n) = read_file("opt/snakeos/action", &mut buf) else {
        return boot_abi::POST_ACTION_NONE;
    };
    match core::str::from_utf8(&buf[..n]).map(str::trim) {
        Ok("poweroff") => boot_abi::POST_ACTION_POWEROFF,
        Ok("reboot") => boot_abi::POST_ACTION_REBOOT,
        Ok("init") => boot_abi::POST_ACTION_USER_INIT,
        Ok("elf") => boot_abi::POST_ACTION_USER_ELF,
        Ok("initrd") => boot_abi::POST_ACTION_INITRD_SHELL,
        _ => boot_abi::POST_ACTION_NONE,
    }
}

pub fn name_irq_mode(mode: u32) -> &'static str {
    match mode {
        boot_abi::IRQ_MODE_LEGACY => "legacy",
        boot_abi::IRQ_MODE_APIC => "apic",
        _ => "auto",
    }
}

/// Harness hint to simulate a machine without PS/2: `opt/snakeos/ps2=none`.
/// Absent or unrecognised values keep the normal 8042/PS/2 path.
pub fn ps2_mode() -> u32 {
    let mut buf = [0u8; 32];
    let Some(n) = read_file("opt/snakeos/ps2", &mut buf) else {
        return boot_abi::PS2_MODE_AUTO;
    };
    match core::str::from_utf8(&buf[..n]).map(str::trim) {
        Ok("none") | Ok("off") => boot_abi::PS2_MODE_NONE,
        _ => boot_abi::PS2_MODE_AUTO,
    }
}

pub fn name_ps2_mode(mode: u32) -> &'static str {
    match mode {
        boot_abi::PS2_MODE_NONE => "none",
        _ => "auto",
    }
}

/// Interactive serial console hint: `opt/snakeos/serial=raw` asks the kernel
/// to stream raw TTY bytes to COM1 (ANSI colours preserved, no `[user]` tags).
pub fn boot_flags() -> u32 {
    let mut buf = [0u8; 32];
    let Some(n) = read_file("opt/snakeos/serial", &mut buf) else {
        return 0;
    };
    match core::str::from_utf8(&buf[..n]).map(str::trim) {
        Ok("raw") => boot_abi::BOOT_FLAG_RAW_SERIAL,
        _ => 0,
    }
}

pub fn name_post_action(action: u32) -> &'static str {
    match action {
        boot_abi::POST_ACTION_POWEROFF => "poweroff",
        boot_abi::POST_ACTION_REBOOT => "reboot",
        boot_abi::POST_ACTION_USER_INIT => "init",
        boot_abi::POST_ACTION_USER_ELF => "elf",
        boot_abi::POST_ACTION_INITRD_SHELL => "initrd",
        _ => "none",
    }
}
