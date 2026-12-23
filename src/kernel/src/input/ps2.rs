//! PS/2 8042 driver, PS/2 decoders and IRQ/poll paths.

use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};
#[cfg(feature = "selftest")]
use core::sync::atomic::AtomicU32;

use crate::arch::cpu::{self, inb, outb};
use crate::kprintln;

use super::ring::{push_event_locked, push_key_locked, reset_ring, Ring, RING, USB_POINTER_ACTIVE};
use super::{InputEvent, Key, LedState, MouseEvent, Source};

const KB_DATA: u16 = 0x60;
const KB_STATUS: u16 = 0x64;
const KB_CMD: u16 = 0x64;
const ST_OBF: u8 = 0x01;
const ST_IBF: u8 = 0x02;
const ST_AUX: u8 = 0x20;
const WAIT_SPINS: usize = 100_000;

/// PS/2 mouse three-byte packet decoder (8042 aux port, stream mode).
///
/// A packet is `[flags, dx, dy]`: flags bit 3 is always 1 (used to resync
/// after a lost byte), bits 0..2 are left/right/middle, bits 4/5 are the
/// sign bits of the 9-bit two's-complement dx/dy, bits 6/7 are overflow
/// flags. PS/2 Y grows upward while `MouseEvent` uses screen coordinates, so
/// dy is negated.
#[derive(Clone, Copy)]
pub struct Ps2MouseDecoder {
    buf: [u8; 3],
    len: u8,
    prev_buttons: u8,
}

impl Ps2MouseDecoder {
    pub const fn new() -> Self {
        Self {
            buf: [0; 3],
            len: 0,
            prev_buttons: 0,
        }
    }

    pub fn feed(&mut self, byte: u8) -> Option<MouseEvent> {
        if self.len == 0 && byte & 0x08 == 0 {
            return None; // not a packet start; drop until resync
        }
        self.buf[self.len as usize] = byte;
        self.len += 1;
        if self.len < 3 {
            return None;
        }
        self.len = 0;
        let flags = self.buf[0];
        if flags & 0xC0 != 0 {
            return None; // X/Y overflow: packet unusable
        }
        let buttons = flags & 0x07;
        let dx = self.buf[1] as i16 - if flags & 0x10 != 0 { 256 } else { 0 };
        let dy = self.buf[2] as i16 - if flags & 0x20 != 0 { 256 } else { 0 };
        let dy = -dy;
        if dx == 0 && dy == 0 && buttons == self.prev_buttons {
            return None;
        }
        self.prev_buttons = buttons;
        Some(MouseEvent {
            dx,
            dy,
            buttons,
            source: Source::Ps2,
        })
    }
}

/// PS/2 set-1 scancode decoder (one instance per 8042 port).
///
/// Keeps the `0xE0` prefix state across calls because the prefix and the
/// following code can arrive in separate IRQs, and tracks the lock LED state
/// toggled by CapsLock/NumLock/ScrollLock presses. Pure state machine, so
/// the self-test can feed synthetic byte sequences through it.
#[derive(Clone, Copy)]
pub(super) struct Ps2Decoder {
    extended: bool,
    leds: LedState,
}

impl Ps2Decoder {
    pub(super) const fn new() -> Self {
        Self {
            extended: false,
            leds: LedState::new(),
        }
    }

    /// Lock LED state tracked from lock-key presses.
    #[cfg(feature = "selftest")]
    pub(super) fn leds(&self) -> LedState {
        self.leds
    }

    /// Feed one data byte from port 0x60. Returns the decoded key and whether
    /// it was a press (`true`) or release (`false`); `None` for the `0xE0`
    /// prefix itself or unmapped keys.
    pub(super) fn feed(&mut self, byte: u8) -> Option<(Key, bool)> {
        if byte == 0xE0 {
            self.extended = true;
            return None;
        }
        let pressed = byte & 0x80 == 0;
        let code = byte & 0x7F;
        let decoded = if self.extended {
            self.extended = false;
            map_extended(code).map(|k| (k, pressed))
        } else {
            map_make(code).map(|k| (k, pressed))
        };
        if let Some((key, down)) = decoded {
            self.leds.apply_key(key, down);
        }
        decoded
    }
}

/// True once `init(true)` has brought up the 8042. When false (`ps2_mode =
/// none`), the IRQ handlers ignore any PS/2 traffic so only USB HID feeds the
/// ring.
static PS2_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Last LED bitmap written to the PS/2 keyboard (`0xED`), so `sync_leds`
/// only sends the command when the lock state actually changes.
static PS2_LED_SENT: AtomicU8 = AtomicU8::new(0);

/// PS/2 bring-up outcome for the boot-screen input summary (selftest builds
/// only; the same values are reported as `input.ps2_*` keys).
#[cfg(feature = "selftest")]
static PS2_IRQ_OK: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "selftest")]
static PS2_KBD_ACK: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "selftest")]
static PS2_MOUSE_OK: AtomicBool = AtomicBool::new(false);
/// Diagnostic counters (selftest builds only): port-1 bytes delivered to IRQ1
/// and the first raw byte, so the console can show whether the 8042 is
/// actually interrupting. Kept out of the production hot path.
#[cfg(feature = "selftest")]
static PS2_IRQ_HITS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "selftest")]
static PS2_FIRST_BYTE: AtomicU32 = AtomicU32::new(u32::MAX);
/// Polling fallback diagnostics: bytes read from the 8042 output buffer in
/// thread context because no IRQ1 arrived for them, and the first such byte.
#[cfg(feature = "selftest")]
static PS2_POLL_HITS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "selftest")]
static PS2_POLL_FIRST: AtomicU32 = AtomicU32::new(u32::MAX);
/// 8042 command-byte read/modify/write diagnostics (`u32::MAX` = not read):
/// value read before, value written (wanted), value read back. Written once
/// during init, read once by the boot summary (selftest builds only).
#[cfg(feature = "selftest")]
static PS2_CMD_BEFORE: AtomicU32 = AtomicU32::new(u32::MAX);
#[cfg(feature = "selftest")]
static PS2_CMD_AFTER: AtomicU32 = AtomicU32::new(u32::MAX);
#[cfg(feature = "selftest")]
static PS2_CMD_WANT: AtomicU32 = AtomicU32::new(u32::MAX);

/// (irq routed, keyboard scan-enable acknowledged, PS/2 mouse answered).
#[cfg(feature = "selftest")]
pub(crate) fn ps2_status() -> (bool, bool, bool) {
    (
        PS2_IRQ_OK.load(Ordering::Relaxed),
        PS2_KBD_ACK.load(Ordering::Relaxed),
        PS2_MOUSE_OK.load(Ordering::Relaxed),
    )
}

/// Number of port-1 bytes handled by the PS/2 keyboard IRQ handler.
#[cfg(feature = "selftest")]
pub(crate) fn ps2_irq_hits() -> u32 {
    PS2_IRQ_HITS.load(Ordering::Relaxed)
}

/// First raw scancode byte received on IRQ1, if any.
#[cfg(feature = "selftest")]
pub(crate) fn ps2_first_byte() -> Option<u8> {
    let v = PS2_FIRST_BYTE.load(Ordering::Relaxed);
    if v == u32::MAX {
        None
    } else {
        Some(v as u8)
    }
}

/// Number of port-1 bytes read by `poll_ps2()` (no IRQ1 delivered for them).
#[cfg(feature = "selftest")]
pub(crate) fn ps2_poll_hits() -> u32 {
    PS2_POLL_HITS.load(Ordering::Relaxed)
}

/// First raw scancode byte read by polling, if any.
#[cfg(feature = "selftest")]
pub(crate) fn ps2_poll_first() -> Option<u8> {
    let v = PS2_POLL_FIRST.load(Ordering::Relaxed);
    if v == u32::MAX {
        None
    } else {
        Some(v as u8)
    }
}

#[cfg(feature = "selftest")]
fn opt_u8(v: u32) -> Option<u8> {
    if v == u32::MAX {
        None
    } else {
        Some(v as u8)
    }
}

/// 8042 command-byte diagnostics: (read before, wanted, read back).
#[cfg(feature = "selftest")]
pub(crate) fn ps2_cmd_debug() -> (Option<u8>, Option<u8>, Option<u8>) {
    (
        opt_u8(PS2_CMD_BEFORE.load(Ordering::Relaxed)),
        opt_u8(PS2_CMD_WANT.load(Ordering::Relaxed)),
        opt_u8(PS2_CMD_AFTER.load(Ordering::Relaxed)),
    )
}

/// Current 8042 status register (port 0x64), for boot-screen diagnostics.
#[cfg(feature = "selftest")]
pub(crate) fn ps2_port_status() -> u8 {
    // SAFETY: port I/O in ring 0.
    unsafe { inb(KB_STATUS) }
}

#[inline]
fn wait_input_empty() -> bool {
    for _ in 0..WAIT_SPINS {
        if unsafe { inb(KB_STATUS) } & ST_IBF == 0 {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

#[inline]
fn wait_output_full() -> bool {
    for _ in 0..WAIT_SPINS {
        if unsafe { inb(KB_STATUS) } & ST_OBF != 0 {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

/// Discard up to 64 stale bytes sitting in the controller's output buffer.
fn drain_output() {
    for _ in 0..64 {
        let st = unsafe { inb(KB_STATUS) };
        if st & ST_OBF == 0 {
            break;
        }
        // Read and discard the stale output byte.
        let _ = unsafe { inb(KB_DATA) };
    }
}

/// Write one command byte to the 8042 command port (bounded wait).
fn kbd_write_cmd(cmd: u8) -> bool {
    if !wait_input_empty() {
        return false;
    }
    // SAFETY: port I/O in ring 0 during single-threaded init.
    unsafe { outb(KB_CMD, cmd) };
    true
}

/// Write one data byte to the 8042 data port (bounded wait).
fn kbd_write_data(byte: u8) -> bool {
    if !wait_input_empty() {
        return false;
    }
    // SAFETY: port I/O in ring 0 during single-threaded init.
    unsafe { outb(KB_DATA, byte) };
    true
}

/// Send one command byte to the auxiliary (mouse) device through the 8042
/// (`0xD4` prefix) and check for its ACK (`0xFA`). Every wait is bounded, so
/// a missing mouse or wedged controller cannot hang boot.
fn mouse_command(cmd: u8) -> bool {
    for _ in 0..3 {
        if !kbd_write_cmd(0xD4) || !kbd_write_data(cmd) {
            return false;
        }
        if !wait_output_full() {
            return false;
        }
        let resp = unsafe { inb(KB_DATA) };
        if resp == 0xFA {
            return true;
        }
        if resp != 0xFE {
            return false;
        }
    }
    false
}

/// Send one command byte to the keyboard (port 1) and check for its ACK
/// (`0xFA`). Bounded like `mouse_command`; a `0xFE` (resend) is retried.
fn kbd_command(cmd: u8) -> bool {
    for _ in 0..3 {
        if !kbd_write_data(cmd) {
            return false;
        }
        if !wait_output_full() {
            return false;
        }
        let resp = unsafe { inb(KB_DATA) };
        if resp == 0xFA {
            return true;
        }
        if resp != 0xFE {
            return false;
        }
    }
    false
}

/// Prepare the 8042 (keyboard + mouse) and the event ring before IRQ1/IRQ12
/// are unmasked. Called with interrupts still disabled. With `ps2 == false`
/// (`BootConfig::ps2_mode == none`) the controller is left untouched and the
/// PS/2 IRQ handlers stay inert, simulating a machine without PS/2 devices.
pub fn init(ps2: bool) {
    #[cfg(feature = "selftest")]
    {
        PS2_IRQ_OK.store(false, Ordering::Relaxed);
        PS2_KBD_ACK.store(false, Ordering::Relaxed);
        PS2_MOUSE_OK.store(false, Ordering::Relaxed);
        PS2_IRQ_HITS.store(0, Ordering::Relaxed);
        PS2_FIRST_BYTE.store(u32::MAX, Ordering::Relaxed);
        PS2_POLL_HITS.store(0, Ordering::Relaxed);
        PS2_POLL_FIRST.store(u32::MAX, Ordering::Relaxed);
        PS2_CMD_BEFORE.store(u32::MAX, Ordering::Relaxed);
        PS2_CMD_AFTER.store(u32::MAX, Ordering::Relaxed);
        PS2_CMD_WANT.store(u32::MAX, Ordering::Relaxed);
    }
    if !ps2 {
        reset_ring();
        PS2_ACTIVE.store(false, Ordering::Relaxed);
        kprintln!("[kernel] input: PS/2 disabled by boot config (8042 not initialised)");
        crate::report!("input.ps2_irq", "0");
        crate::report!("input.ps2_mouse", "0");
        crate::report!("input.ps2_kbd", "0");
        return;
    }
    drain_output();
    // A missing 8042 controller reads 0xFF on the status port. Treat that as
    // "no PS/2 hardware" instead of claiming IRQ1 works on every machine.
    if unsafe { inb(KB_STATUS) } == 0xFF {
        reset_ring();
        PS2_ACTIVE.store(false, Ordering::Relaxed);
        kprintln!("[kernel] input: no 8042 controller (no PS/2 keyboard/mouse)");
        crate::report!("input.ps2_irq", "0");
        crate::report!("input.ps2_mouse", "0");
        crate::report!("input.ps2_kbd", "0");
        return;
    }

    // Read-modify-write the 8042 command byte and read it back to verify the
    // write took (some EC-emulated controllers need a retry):
    //   bit 0 = enable IRQ1 (first PS/2 port interrupt) -> set
    //   bit 1 = enable IRQ12 (second PS/2 port interrupt) -> set
    //   bit 4 = disable keyboard clock -> clear
    //   bit 5 = disable aux (mouse) clock -> clear
    //   bit 6 = translate scancodes to set 1 -> set
    // Every step is bounded; if the controller does not answer we simply move
    // on (no PS/2 devices on this machine).
    for _ in 0..3 {
        if !(kbd_write_cmd(0x20) && wait_output_full()) {
            break;
        }
        let cmd = unsafe { inb(KB_DATA) };
        let new = (cmd | 0x43) & !0x30;
        #[cfg(feature = "selftest")]
        {
            PS2_CMD_BEFORE.store(cmd as u32, Ordering::Relaxed);
            PS2_CMD_WANT.store(new as u32, Ordering::Relaxed);
        }
        if !(kbd_write_cmd(0x60) && kbd_write_data(new)) {
            continue;
        }
        if kbd_write_cmd(0x20) && wait_output_full() {
            let back = unsafe { inb(KB_DATA) };
            #[cfg(feature = "selftest")]
            PS2_CMD_AFTER.store(back as u32, Ordering::Relaxed);
            if back & 0x43 == 0x43 && back & 0x30 == 0 {
                break;
            }
        }
    }
    drain_output();

    // Explicitly enable the keyboard interface (0xAE): firmware that booted
    // from USB may have left the first PS/2 port disabled/clock-stopped.
    // Then enable scanning (0xF4): UEFI firmware can hand off with the
    // keyboard's scan-enable bit cleared, in which case no scancodes ever
    // arrive even though IRQ1 is wired correctly. Attempted even when the
    // command-byte readback failed: some EC-emulated 8042s accept 0xAE/0xF4
    // without answering 0x20.
    // Best effort: some EC-emulated 8042s do not acknowledge these commands.
    let _ = kbd_write_cmd(0xAE);
    let _ = wait_input_empty();
    drain_output();
    let mut kbd_ack = kbd_command(0xF4);
    if !kbd_ack {
        // 0xF6 (set defaults) also enables scanning on keyboards that
        // answer it when 0xF4 is ignored.
        kbd_ack = kbd_command(0xF6);
    }
    drain_output();

    // Enable the aux port and start mouse data reporting (0xF4). Defaults
    // (100 Hz, 4 counts/mm, 1:1 scaling) are fine for the demo.
    let mouse_ok = kbd_write_cmd(0xA8) && mouse_command(0xF4);
    drain_output();

    reset_ring();
    PS2_ACTIVE.store(true, Ordering::Relaxed);
    PS2_LED_SENT.store(0, Ordering::Relaxed);
    #[cfg(feature = "selftest")]
    {
        PS2_IRQ_OK.store(true, Ordering::Relaxed);
        PS2_KBD_ACK.store(kbd_ack, Ordering::Relaxed);
        PS2_MOUSE_OK.store(mouse_ok, Ordering::Relaxed);
    }

    if mouse_ok {
        kprintln!(
            "[kernel] input: PS/2 keyboard on IRQ1 (scan-enable ack {}), PS/2 mouse on IRQ12 (8042 aux, 3-byte stream)",
            u8::from(kbd_ack)
        );
    } else {
        kprintln!(
            "[kernel] input: PS/2 keyboard on IRQ1 (scan-enable ack {}), no PS/2 mouse answered",
            u8::from(kbd_ack)
        );
    }
    crate::report!("input.ps2_irq", "1");
    crate::report!("input.ps2_mouse", "{}", u8::from(mouse_ok));
    crate::report!("input.ps2_kbd", "{}", u8::from(kbd_ack));
}

/// Feed one port-1 (keyboard) byte through the PS/2 set-1 decoder and push
/// the resulting key event. The caller already holds the ring cell. Must stay
/// allocation-free and print-free.
fn feed_keyboard_byte(r: &mut Ring, byte: u8) {
    if let Some((key, pressed)) = r.ps2.feed(byte) {
        push_key_locked(r, key, pressed, Source::Ps2);
    }
}

/// IRQ1 handler: read one byte from the controller and decode make/break into
/// a `KeyEvent`. Must stay allocation-free, print-free and fast.
pub fn on_irq() {
    let status = unsafe { inb(KB_STATUS) };
    if status & ST_OBF == 0 {
        return;
    }
    let byte = unsafe { inb(KB_DATA) };
    if !PS2_ACTIVE.load(Ordering::Relaxed) {
        // PS/2 disabled by boot config: drain the stale byte, never decode.
        return;
    }
    if status & ST_AUX != 0 {
        // Aux byte: handled by IRQ12 (`on_mouse_irq`); drop it here.
        return;
    }
    #[cfg(feature = "selftest")]
    {
        PS2_IRQ_HITS.fetch_add(1, Ordering::Relaxed);
        // Selftest diagnostic only: keep the first byte seen, ignore the CAS result.
        let _ = PS2_FIRST_BYTE.compare_exchange(
            u32::MAX,
            byte as u32,
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
    }
    let mut r = RING.lock();
    feed_keyboard_byte(&mut r, byte);
}

/// Mirror the input layer's lock LED state onto the PS/2 keyboard using the
/// set-LEDs command (`0xED`, then the LED bitmap: bit 0 Scroll Lock, bit 1
/// Num Lock, bit 2 Caps Lock). Runs in thread context with interrupts masked
/// and only when the state changed; every controller wait is bounded, so a
/// wedged 8042 cannot hang the main loop.
fn sync_leds() {
    let want = crate::input::leds();
    let bits = want.bits();
    if bits == PS2_LED_SENT.load(Ordering::Relaxed) {
        return;
    }
    // Translate the logical bit layout (NUM=1, CAPS=2, SCROLL=4) into the
    // PS/2 LED bitmap (SCROLL=1, NUM=2, CAPS=4).
    let mut mask = 0u8;
    if want.scroll_lock() {
        mask |= 1;
    }
    if want.num_lock() {
        mask |= 2;
    }
    if want.caps_lock() {
        mask |= 4;
    }
    let was = cpu::irq_save();
    drain_output();
    let ok = kbd_write_data(0xED)
        && wait_output_full()
        && unsafe { inb(KB_DATA) } == 0xFA
        && kbd_write_data(mask)
        && wait_output_full()
        && unsafe { inb(KB_DATA) } == 0xFA;
    cpu::irq_restore(was);
    if ok {
        PS2_LED_SENT.store(bits, Ordering::Relaxed);
    }
}

/// Poll the 8042 output buffer from thread context. This is a fallback for
/// machines whose 8042 raises OBF but whose IRQ1 never reaches the LAPIC /
/// IOAPIC: the byte is still decoded and delivered (and counted separately
/// so the boot console can tell "no IRQ" from "no keyboard data at all").
/// Also pushes lock-LED changes to the keyboard. Returns true when a byte
/// was consumed.
pub fn poll_ps2() -> bool {
    if !PS2_ACTIVE.load(Ordering::Relaxed) {
        return false;
    }
    let got = {
        let mut r = RING.lock();
        let status = unsafe { inb(KB_STATUS) };
        let mut got = false;
        if status & ST_OBF != 0 {
            let byte = unsafe { inb(KB_DATA) };
            if status & ST_AUX != 0 {
                // Aux (mouse) byte: decode it like IRQ12 would, unless a USB
                // pointer already owns the cursor.
                if let Some(ev) = r.ps2_mouse.feed(byte) {
                    if !USB_POINTER_ACTIVE.load(Ordering::Relaxed) {
                        push_event_locked(&mut r, InputEvent::Mouse(ev));
                    }
                }
            } else {
                #[cfg(feature = "selftest")]
                {
                    PS2_POLL_HITS.fetch_add(1, Ordering::Relaxed);
                    // Selftest diagnostic only: keep the first polled byte.
                    let _ = PS2_POLL_FIRST.compare_exchange(
                        u32::MAX,
                        byte as u32,
                        Ordering::Relaxed,
                        Ordering::Relaxed,
                    );
                }
                feed_keyboard_byte(&mut r, byte);
            }
            got = true;
        }
        got
    };
    sync_leds();
    got
}

/// IRQ12 handler: read one aux (mouse) byte and feed the 3-byte packet
/// decoder. Allocation-free, print-free, fast.
pub fn on_mouse_irq() {
    let status = unsafe { inb(KB_STATUS) };
    if status & ST_OBF == 0 || status & ST_AUX == 0 {
        return;
    }
    let byte = unsafe { inb(KB_DATA) };
    if !PS2_ACTIVE.load(Ordering::Relaxed) {
        // PS/2 disabled by boot config: drain the stale byte, never decode.
        return;
    }
    let mut r = RING.lock();
    if let Some(ev) = r.ps2_mouse.feed(byte) {
        // A USB pointer has taken over (see `USB_POINTER_ACTIVE`): keep
        // draining/decoding PS/2 packets but do not push duplicate motion.
        if !USB_POINTER_ACTIVE.load(Ordering::Relaxed) {
            push_event_locked(&mut r, InputEvent::Mouse(ev));
        }
    }
}

/// Set 1 make codes (after the controller's translation) mapped to logical
/// keys: the main typing block (letters, digits, punctuation, Enter, Esc,
/// Backspace, Tab, Space), modifiers (Ctrl/Shift/Alt), lock keys, F1..F12,
/// and the keypad cluster (non-extended codes). `E0`-prefixed codes are
/// handled by `map_extended`.
fn map_make(sc: u8) -> Option<Key> {
    Some(match sc {
        0x01 => Key::Esc,
        0x02 => Key::Digit1,
        0x03 => Key::Digit2,
        0x04 => Key::Digit3,
        0x05 => Key::Digit4,
        0x06 => Key::Digit5,
        0x07 => Key::Digit6,
        0x08 => Key::Digit7,
        0x09 => Key::Digit8,
        0x0A => Key::Digit9,
        0x0B => Key::Digit0,
        0x0C => Key::Minus,
        0x0D => Key::Equal,
        0x0E => Key::Backspace,
        0x0F => Key::Tab,
        0x10 => Key::Q,
        0x11 => Key::W,
        0x12 => Key::E,
        0x13 => Key::R,
        0x14 => Key::T,
        0x15 => Key::Y,
        0x16 => Key::U,
        0x17 => Key::I,
        0x18 => Key::O,
        0x19 => Key::P,
        0x1A => Key::LeftBracket,
        0x1B => Key::RightBracket,
        0x1C => Key::Enter,
        0x1D => Key::LeftCtrl,
        0x1E => Key::A,
        0x1F => Key::S,
        0x20 => Key::D,
        0x21 => Key::F,
        0x22 => Key::G,
        0x23 => Key::H,
        0x24 => Key::J,
        0x25 => Key::K,
        0x26 => Key::L,
        0x27 => Key::Semicolon,
        0x28 => Key::Apostrophe,
        0x29 => Key::Grave,
        0x2A => Key::LeftShift,
        0x2B => Key::Backslash,
        0x2C => Key::Z,
        0x2D => Key::X,
        0x2E => Key::C,
        0x2F => Key::V,
        0x30 => Key::B,
        0x31 => Key::N,
        0x32 => Key::M,
        0x33 => Key::Comma,
        0x34 => Key::Period,
        0x35 => Key::Slash,
        0x36 => Key::RightShift,
        0x37 => Key::NumPadMultiply,
        0x38 => Key::LeftAlt,
        0x39 => Key::Space,
        0x3A => Key::CapsLock,
        0x3B => Key::F1,
        0x3C => Key::F2,
        0x3D => Key::F3,
        0x3E => Key::F4,
        0x3F => Key::F5,
        0x40 => Key::F6,
        0x41 => Key::F7,
        0x42 => Key::F8,
        0x43 => Key::F9,
        0x44 => Key::F10,
        0x45 => Key::NumLock,
        0x46 => Key::ScrollLock,
        0x47 => Key::NumPad7,
        0x48 => Key::NumPad8,
        0x49 => Key::NumPad9,
        0x4A => Key::NumPadMinus,
        0x4B => Key::NumPad4,
        0x4C => Key::NumPad5,
        0x4D => Key::NumPad6,
        0x4E => Key::NumPadPlus,
        0x4F => Key::NumPad1,
        0x50 => Key::NumPad2,
        0x51 => Key::NumPad3,
        0x52 => Key::NumPad0,
        0x53 => Key::NumPadDecimal,
        0x56 => Key::IntlBackslash,
        0x57 => Key::F11,
        0x58 => Key::F12,
        _ => return None,
    })
}

/// Second byte after an `0xE0` prefix: navigation cluster, right-side
/// modifiers, the Meta/Menu keys, and the extended editing/keypad keys
/// (keypad `/`, keypad Enter, PrintScreen). `Pause` (the `0xE1` sequence) is
/// not decoded.
fn map_extended(sc: u8) -> Option<Key> {
    Some(match sc {
        0x1C => Key::NumPadEnter,
        0x1D => Key::RightCtrl,
        0x35 => Key::NumPadDivide,
        0x37 => Key::PrintScreen,
        0x38 => Key::RightAlt,
        0x47 => Key::Home,
        0x48 => Key::Up,
        0x49 => Key::PageUp,
        0x4B => Key::Left,
        0x4D => Key::Right,
        0x4F => Key::End,
        0x50 => Key::Down,
        0x51 => Key::PageDown,
        0x52 => Key::Insert,
        0x53 => Key::Delete,
        0x5B => Key::LeftMeta,
        0x5C => Key::RightMeta,
        0x5D => Key::Menu,
        _ => return None,
    })
}

