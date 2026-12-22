//! Input subsystem: unified input events (stage 5a) with the USB HID boot
//! report decoders (stage 5d).
//!
//! Every input backend (the PS/2 8042 and the USB HID interrupt-IN endpoints)
//! decodes raw hardware reports into `InputEvent`s and pushes them into one
//! 64-slot ring (capacity 63; one empty slot tells full from empty). The main
//! loop drains the ring with `pop()`, which disables interrupts around the
//! read so it cannot race the producer.
//!
//! Events carry absolute semantics: a key press *and* a key release, each
//! tagged with the backend it came from (`Source::Ps2` / `Source::Usb`), plus
//! relative mouse deltas with the button bitmask. Backends only decode and
//! enqueue (no allocation, no printing, no waiting); policy and UI live in the
//! main loop.
//!
//! PS/2 specifics: IRQ1 runs inside the interrupt gate (IF=0). `on_irq` reads
//! the status/data ports, feeds the byte to the set-1 decoder and pushes a
//! `KeyEvent` for make (bit7=0) and break (bit7=1) codes, including the
//! `0xE0`-prefixed cursor keys. The old bounded polling path and the
//! press-only queue are gone.
//!
//! USB HID specifics: the xHCI driver owns the interrupt-IN transfers and
//! hands each completed boot report to `HidKeyboardDecoder` /
//! `HidMouseDecoder` from `poll()` (thread context, IF=1). The keyboard
//! decoder diffs the six keycodes against the previous report (make/break,
//! no key repeat while held); the mouse decoder turns buttons + signed dx/dy
//! into a `MouseEvent` and drops no-op reports. Both are pure state machines
//! so the self-test can feed synthetic reports through them. `push_event()`
//! is safe from either an interrupt gate or a thread context: the producer
//! disables interrupts around the ring update.
//!
//! `init(ps2: bool)` flushes stale bytes from the output buffer and makes sure
//! the controller has port-1 interrupts enabled and translation to set-1
//! scancodes switched on. Every controller wait is bounded, so a missing or
//! wedged 8042 (e.g. modern UEFI-only machines) cannot hang boot. With
//! `ps2 == false` (`BootConfig::ps2_mode == none`) the 8042 is left untouched,
//! the PS/2 IRQ lines stay masked/unrouted and the handlers ignore traffic, so
//! only USB HID feeds the ring.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::cpu::{self, inb, outb};
use crate::kprintln;
use crate::error::{Error, Result};

const KB_DATA: u16 = 0x60;
const KB_STATUS: u16 = 0x64;
const KB_CMD: u16 = 0x64;
const ST_OBF: u8 = 0x01;
const ST_IBF: u8 = 0x02;
const ST_AUX: u8 = 0x20;

/// Ring slots; one slot stays empty to distinguish full from empty, so the
/// queue holds up to `QUEUE_LEN - 1` events.
const QUEUE_LEN: usize = 64;
const QUEUE_CAPACITY: usize = QUEUE_LEN - 1;
const WAIT_SPINS: usize = 100_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
    /// Enter/Return: starts the demo from the boot console.
    Enter,
    /// F1: toggles the boot console in the demo.
    F1,
}

/// Which input backend produced an event.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    Ps2,
    Usb,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Ps2 => "ps2",
            Source::Usb => "usb",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct KeyEvent {
    pub key: Key,
    pub pressed: bool,
    pub source: Source,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct MouseEvent {
    pub dx: i16,
    pub dy: i16,
    /// Bit 0 = left, 1 = right, 2 = middle.
    pub buttons: u8,
    pub source: Source,
}

/// Absolute pointer position (HID absolute pointer / tablet, e.g. VMware's
/// virtual USB mouse). `x`/`y` are in the device's logical range
/// `0..=x_max` / `0..=y_max`; the UI maps that range onto the screen.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct AbsPointerEvent {
    pub x: i32,
    pub y: i32,
    pub x_max: i32,
    pub y_max: i32,
    /// Bit 0 = left, 1 = right, 2 = middle.
    pub buttons: u8,
    pub source: Source,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InputEvent {
    Key(KeyEvent),
    Mouse(MouseEvent),
    PointerAbs(AbsPointerEvent),
}

/// USB HID boot keyboard report length (HID 1.11 appendix B.1).
pub const HID_KBD_REPORT_LEN: usize = 8;
/// Minimum USB HID boot mouse report length (buttons, dx, dy).
pub const HID_MOUSE_REPORT_LEN: usize = 3;
/// Most key events one keyboard report can produce: six releases (keys that
/// were held and vanished) plus six presses (new keys).
pub const HID_MAX_KEY_EVENTS: usize = 12;

/// USB HID boot keyboard report decoder.
///
/// Boot reports are eight bytes: modifier bitmap, reserved byte, then six
/// keycodes (HID keyboard usage IDs, 0 = empty slot). The decoder keeps the
/// previous six keycodes and emits make/break events for the difference, so
/// a held key never repeats and releasing one of several keys is reported
/// even though the report does not say which slot changed. Unmapped keys are
/// tracked (they still take part in the diff) but emit nothing.
#[derive(Clone, Copy)]
pub struct HidKeyboardDecoder {
    prev: [u8; 6],
}

impl HidKeyboardDecoder {
    pub const fn new() -> Self {
        Self { prev: [0; 6] }
    }

    /// Feed one boot report. Releases come before presses; returns how many
    /// events were written to `out` (at most `HID_MAX_KEY_EVENTS`). Reports
    /// shorter than eight bytes are ignored.
    pub fn feed(&mut self, report: &[u8], out: &mut [KeyEvent; HID_MAX_KEY_EVENTS]) -> usize {
        if report.len() < HID_KBD_REPORT_LEN {
            return 0;
        }
        let keys = [
            report[2], report[3], report[4], report[5], report[6], report[7],
        ];
        let mut n = 0usize;
        for &k in self.prev.iter() {
            if k != 0 && !keys.contains(&k) {
                if let Some(key) = map_hid_key(k) {
                    out[n] = KeyEvent {
                        key,
                        pressed: false,
                        source: Source::Usb,
                    };
                    n += 1;
                }
            }
        }
        for (i, &k) in keys.iter().enumerate() {
            // Skip empty slots, keys that were already held, and duplicates
            // inside the same report (a malformed device must not double-press).
            if k != 0 && !self.prev.contains(&k) && !keys[..i].contains(&k) {
                if let Some(key) = map_hid_key(k) {
                    out[n] = KeyEvent {
                        key,
                        pressed: true,
                        source: Source::Usb,
                    };
                    n += 1;
                }
            }
        }
        self.prev = keys;
        n
    }
}

/// USB HID boot mouse report decoder: buttons (bit 0 left, 1 right, 2 middle)
/// followed by signed 8-bit dx/dy (an optional fourth wheel byte is ignored).
#[derive(Clone, Copy)]
pub struct HidMouseDecoder {
    prev_buttons: u8,
}

impl HidMouseDecoder {
    pub const fn new() -> Self {
        Self { prev_buttons: 0 }
    }

    /// Feed one boot report. Returns a `MouseEvent` when the report carries
    /// movement or a button change, `None` for a no-op or short report.
    pub fn feed(&mut self, report: &[u8]) -> Option<MouseEvent> {
        if report.len() < HID_MOUSE_REPORT_LEN {
            return None;
        }
        let buttons = report[0] & 0x07;
        let dx = report[1] as i8 as i16;
        let dy = report[2] as i8 as i16;
        if dx == 0 && dy == 0 && buttons == self.prev_buttons {
            return None;
        }
        self.prev_buttons = buttons;
        Some(MouseEvent {
            dx,
            dy,
            buttons,
            source: Source::Usb,
        })
    }
}

/// Map a USB HID keyboard usage ID to a demo key. WASD use the HID usage
/// table (0x1A W, 0x04 A, 0x16 S, 0x07 D), not PS/2 set-1 scancodes; the
/// arrow keys are 0x52 up, 0x51 down, 0x50 left, 0x4F right.
fn map_hid_key(usage: u8) -> Option<Key> {
    match usage {
        0x52 | 0x1A => Some(Key::Up),
        0x51 | 0x16 => Some(Key::Down),
        0x50 | 0x04 => Some(Key::Left),
        0x4F | 0x07 => Some(Key::Right),
        0x28 => Some(Key::Enter), // Return/Enter
        0x3A => Some(Key::F1),
        _ => None,
    }
}

/// Layout of a pointer input report parsed from a HID report descriptor.
/// Generic HID mice/tablets (e.g. VMware's virtual USB mouse, which reports
/// as HID class 0x03 subclass 0) do not implement the boot protocol, so
/// their report fields have to be located from the descriptor: button bits
/// and X/Y fields with their size, logical minimum and logical maximum.
/// X/Y may be relative deltas (mouse) or absolute positions (pointer/tablet,
/// e.g. VMware interface 0 with logical range 0..=32767). Bit offsets are
/// counted from the start of the input report; report IDs are not supported
/// (the parser rejects descriptors that declare one).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct HidPointerLayout {
    /// Total size of one input report in bits (rounded up to bytes).
    pub report_bits: u16,
    pub buttons_bit: u8,
    pub buttons_count: u8,
    pub x_bit: u8,
    pub x_bits: u8,
    pub x_min: i32,
    pub x_max: i32,
    pub y_bit: u8,
    pub y_bits: u8,
    pub y_min: i32,
    pub y_max: i32,
    /// True when X/Y are absolute positions, false for relative deltas.
    pub absolute: bool,
}

/// Largest value an absolute field of `bits` bits can report when the
/// descriptor declares no usable logical maximum.
fn abs_field_max(bits: u8, logical_max: i32) -> i32 {
    if logical_max > 0 {
        logical_max
    } else if bits < 31 {
        (1i32 << bits) - 1
    } else {
        i32::MAX
    }
}

impl HidPointerLayout {
    /// Parse a HID report descriptor (HID 1.11 section 6.2.2). Returns the
    /// layout for a pointer whose X and Y are both relative (mouse) or both
    /// absolute (pointer/tablet).
    pub fn parse(desc: &[u8]) -> Option<Self> {
        let mut i = 0usize;
        let mut usage_page: u16 = 0;
        let mut logical_min: i32 = 0;
        let mut logical_max: i32 = 0;
        let mut report_size: u32 = 0;
        let mut report_count: u32 = 0;
        let mut report_id: u32 = 0;
        // Local items, reset after every Main item.
        let mut usages = [(0u16, 0u16); 16];
        let mut n_usages = 0usize;
        let mut usage_min: (u16, u16) = (0, 0);
        let mut has_range = false;
        let mut bit_pos: u32 = 0;
        let mut buttons_bit: u8 = 0;
        let mut buttons_count: u8 = 0;
        let mut have_buttons = false;
        // (bit offset, bit width, logical min, logical max, relative)
        let mut x: Option<(u8, u8, i32, i32, bool)> = None;
        let mut y: Option<(u8, u8, i32, i32, bool)> = None;

        while i < desc.len() {
            let b = desc[i];
            if b == 0xFE {
                return None; // long item
            }
            let nbytes = match b & 0x03 {
                0 => 0usize,
                1 => 1,
                2 => 2,
                _ => 4,
            };
            if i + 1 + nbytes > desc.len() {
                return None;
            }
            let mut raw: u32 = 0;
            for k in 0..nbytes {
                raw |= (desc[i + 1 + k] as u32) << (8 * k);
            }
            let sval: i32 = match nbytes {
                0 => 0,
                1 => raw as u8 as i8 as i32,
                2 => raw as u16 as i16 as i32,
                _ => raw as i32,
            };
            let btype = (b >> 2) & 0x03;
            let btag = b >> 4;
            i += 1 + nbytes;
            match btype {
                0 => {
                    // Main item
                    if btag == 0x08 {
                        // Input: bit 0 = constant, bit 1 = variable,
                        // bit 2 = relative.
                        let data = raw & 1 == 0;
                        let variable = raw & 2 != 0;
                        let relative = raw & 4 != 0;
                        for k in 0..report_count {
                            let (page, usage) = if has_range {
                                (usage_min.0, usage_min.1.wrapping_add(k as u16))
                            } else if (k as usize) < n_usages {
                                usages[k as usize]
                            } else if n_usages > 0 {
                                usages[n_usages - 1]
                            } else {
                                (usage_page, 0)
                            };
                            let bits = report_size;
                            if data && variable && bits > 0 {
                                if page == 0x09 && (1..=16).contains(&usage) {
                                    if !have_buttons {
                                        if bit_pos > 255 {
                                            return None;
                                        }
                                        buttons_bit = bit_pos as u8;
                                        have_buttons = true;
                                    }
                                    buttons_count =
                                        buttons_count.saturating_add(bits as u8).min(16);
                                } else if page == 0x01
                                    && usage == 0x30
                                    && x.is_none()
                                    && bits <= 16
                                    && bit_pos <= 255
                                {
                                    x = Some((
                                        bit_pos as u8,
                                        bits as u8,
                                        logical_min,
                                        logical_max,
                                        relative,
                                    ));
                                } else if page == 0x01
                                    && usage == 0x31
                                    && y.is_none()
                                    && bits <= 16
                                    && bit_pos <= 255
                                {
                                    y = Some((
                                        bit_pos as u8,
                                        bits as u8,
                                        logical_min,
                                        logical_max,
                                        relative,
                                    ));
                                }
                            }
                            bit_pos = bit_pos.checked_add(bits)?;
                        }
                    }
                    // Collection, End Collection, Output and Feature do not
                    // contribute to the input report layout.
                    n_usages = 0;
                    has_range = false;
                    usage_min = (0, 0);
                }
                1 => match btag {
                    0x00 => usage_page = raw as u16,
                    0x01 => logical_min = sval,
                    0x02 => logical_max = sval,
                    0x07 => report_size = raw,
                    0x08 => report_id = raw,
                    0x09 => report_count = raw,
                    0x0A | 0x0B => return None, // Push/Pop
                    _ => {}
                },
                2 => match btag {
                    0x00 => {
                        let entry = if raw > 0xFFFF {
                            ((raw >> 16) as u16, (raw & 0xFFFF) as u16)
                        } else {
                            (usage_page, raw as u16)
                        };
                        if n_usages < usages.len() {
                            usages[n_usages] = entry;
                            n_usages += 1;
                        }
                    }
                    0x01 => {
                        usage_min = (usage_page, raw as u16);
                        has_range = true;
                    }
                    0x02 => {}
                    _ => {}
                },
                _ => {}
            }
        }
        if report_id != 0 || bit_pos == 0 || bit_pos > 128 {
            return None;
        }
        let (x_bit, x_bits, x_min, x_lmax, x_rel) = x?;
        let (y_bit, y_bits, y_min, y_lmax, y_rel) = y?;
        if x_rel != y_rel || x_bits == 0 || y_bits == 0 {
            return None;
        }
        let absolute = !x_rel;
        let (x_max, y_max) = if absolute {
            (abs_field_max(x_bits, x_lmax), abs_field_max(y_bits, y_lmax))
        } else {
            (x_lmax, y_lmax)
        };
        Some(Self {
            report_bits: bit_pos as u16,
            buttons_bit,
            buttons_count,
            x_bit,
            x_bits,
            x_min,
            x_max,
            y_bit,
            y_bits,
            y_min,
            y_max,
            absolute,
        })
    }

    pub fn report_len(&self) -> usize {
        (self.report_bits as usize + 7) / 8
    }
}

/// Read `bits` bits (<= 32) starting at bit offset `bit` of a report.
fn read_report_bits(report: &[u8], bit: usize, bits: usize) -> u32 {
    let mut v = 0u32;
    for k in 0..bits.min(32) {
        let p = bit + k;
        let byte = report.get(p / 8).copied().unwrap_or(0);
        if byte & (1 << (p % 8)) != 0 {
            v |= 1 << k;
        }
    }
    v
}

/// Sign-extend a field when its logical minimum is negative.
fn read_report_field(report: &[u8], bit: usize, bits: usize, signed: bool) -> i32 {
    let raw = read_report_bits(report, bit, bits);
    if signed && bits > 0 && bits < 32 && raw & (1 << (bits - 1)) != 0 {
        (raw | (!0u32 << bits)) as i32
    } else {
        raw as i32
    }
}

/// Decoder for a generic HID pointer report (see `HidPointerLayout`).
/// Relative layouts produce `InputEvent::Mouse` (same `MouseEvent` as the
/// boot mouse decoder); absolute layouts produce `InputEvent::PointerAbs`
/// and only emit when the position or buttons actually change, so a device
/// that reports continuously at its polling interval does not flood the ring.
#[derive(Clone, Copy)]
pub struct HidPointerDecoder {
    layout: HidPointerLayout,
    prev_buttons: u8,
    prev_x: i32,
    prev_y: i32,
    have_pos: bool,
}

impl HidPointerDecoder {
    pub const fn new(layout: HidPointerLayout) -> Self {
        Self {
            layout,
            prev_buttons: 0,
            prev_x: 0,
            prev_y: 0,
            have_pos: false,
        }
    }

    pub fn feed(&mut self, report: &[u8]) -> Option<InputEvent> {
        if report.len() < self.layout.report_len() {
            return None;
        }
        let buttons = (read_report_bits(
            report,
            self.layout.buttons_bit as usize,
            self.layout.buttons_count as usize,
        ) as u8)
            & 0x07;
        let x = read_report_field(
            report,
            self.layout.x_bit as usize,
            self.layout.x_bits as usize,
            self.layout.x_min < 0,
        );
        let y = read_report_field(
            report,
            self.layout.y_bit as usize,
            self.layout.y_bits as usize,
            self.layout.y_min < 0,
        );
        if self.layout.absolute {
            let x = (x - self.layout.x_min).clamp(0, self.layout.x_max);
            let y = (y - self.layout.y_min).clamp(0, self.layout.y_max);
            if self.have_pos
                && x == self.prev_x
                && y == self.prev_y
                && buttons == self.prev_buttons
            {
                return None;
            }
            self.prev_x = x;
            self.prev_y = y;
            self.prev_buttons = buttons;
            self.have_pos = true;
            return Some(InputEvent::PointerAbs(AbsPointerEvent {
                x,
                y,
                x_max: self.layout.x_max,
                y_max: self.layout.y_max,
                buttons,
                source: Source::Usb,
            }));
        }
        let dx = x.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
        let dy = y.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
        if dx == 0 && dy == 0 && buttons == self.prev_buttons {
            return None;
        }
        self.prev_buttons = buttons;
        Some(InputEvent::Mouse(MouseEvent {
            dx,
            dy,
            buttons,
            source: Source::Usb,
        }))
    }
}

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
/// following code can arrive in separate IRQs. Pure state machine, so the
/// self-test can feed synthetic byte sequences through it.
#[derive(Clone, Copy)]
struct Ps2Decoder {
    extended: bool,
}

impl Ps2Decoder {
    const fn new() -> Self {
        Self { extended: false }
    }

    /// Feed one data byte from port 0x60. Returns the decoded key and whether
    /// it was a press (`true`) or release (`false`); `None` for the `0xE0`
    /// prefix itself or unmapped keys.
    fn feed(&mut self, byte: u8) -> Option<(Key, bool)> {
        if byte == 0xE0 {
            self.extended = true;
            return None;
        }
        let pressed = byte & 0x80 == 0;
        let code = byte & 0x7F;
        if self.extended {
            self.extended = false;
            map_extended(code).map(|k| (k, pressed))
        } else {
            map_make(code).map(|k| (k, pressed))
        }
    }
}

struct Ring {
    slots: [Option<InputEvent>; QUEUE_LEN],
    head: usize,
    tail: usize,
    ps2: Ps2Decoder,
    ps2_mouse: Ps2MouseDecoder,
    /// Events dropped because the ring was full (newest dropped).
    dropped: u32,
}

struct RingCell(UnsafeCell<Ring>);
// SAFETY: single-core. The producer either runs inside an interrupt gate
// (IF=0: IRQ1/xHCI) or in the single consumer thread between `pop()` calls;
// the consumer (`pop`) disables interrupts around the read. `init` and the
// self-test touch the ring only with interrupts disabled.
unsafe impl Sync for RingCell {}

static RING: RingCell = RingCell(UnsafeCell::new(Ring {
    slots: [None; QUEUE_LEN],
    head: 0,
    tail: 0,
    ps2: Ps2Decoder::new(),
    ps2_mouse: Ps2MouseDecoder::new(),
    dropped: 0,
}));

/// True once `init(true)` has brought up the 8042. When false (`ps2_mode =
/// none`), the IRQ handlers ignore any PS/2 traffic so only USB HID feeds the
/// ring.
static PS2_ACTIVE: AtomicBool = AtomicBool::new(false);

/// True once a USB pointer (boot mouse, generic relative pointer or generic
/// absolute pointer such as VMware's virtual USB mouse) has produced an
/// event. From then on PS/2 mouse deltas are ignored so the two backends
/// cannot fight over the cursor when a hypervisor exposes both (VMware with
/// `mouse.vusb.enable = TRUE` keeps the PS/2 keyboard but feeds the mouse
/// through USB). PS/2 keyboard events are unaffected.
static USB_POINTER_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Producer side: push one event. Never waits; drops the newest event when
/// the ring is full (`Ring::dropped` counts them). Safe to call from an
/// interrupt gate (IF=0) or a thread context (IF=1): interrupts are disabled
/// around the ring update so a thread-context producer (xHCI `poll()`) cannot
/// be preempted by IRQ1 halfway through a push.
pub fn push_event(ev: InputEvent) {
    let was_enabled = cpu::irq_save();
    if matches!(
        ev,
        InputEvent::PointerAbs(_) | InputEvent::Mouse(MouseEvent { source: Source::Usb, .. })
    ) {
        USB_POINTER_ACTIVE.store(true, Ordering::Relaxed);
    }
    // SAFETY: interrupts are disabled, so no other producer can run.
    let r = unsafe { &mut *RING.0.get() };
    // Coalesce consecutive absolute pointer reports: only the newest position
    // matters, so overwrite the pending one instead of filling the ring while
    // the pointer moves at the device's polling rate.
    if matches!(ev, InputEvent::PointerAbs(_)) && r.head != r.tail {
        let last = (r.tail + QUEUE_LEN - 1) % QUEUE_LEN;
        if matches!(r.slots[last], Some(InputEvent::PointerAbs(_))) {
            r.slots[last] = Some(ev);
            cpu::irq_restore(was_enabled);
            return;
        }
    }
    let next = (r.tail + 1) % QUEUE_LEN;
    if next == r.head {
        r.dropped = r.dropped.wrapping_add(1);
    } else {
        r.slots[r.tail] = Some(ev);
        r.tail = next;
    }
    cpu::irq_restore(was_enabled);
}

/// Push a decoded key event (PS/2 IRQ path, USB poll path, self-test).
fn push_key(key: Key, pressed: bool, source: Source) {
    push_event(InputEvent::Key(KeyEvent {
        key,
        pressed,
        source,
    }));
}

/// Pop the oldest input event. Safe to call with interrupts enabled.
pub fn pop() -> Option<InputEvent> {
    let was_enabled = cpu::irq_save();
    // SAFETY: interrupts are disabled, so no producer can run.
    let r = unsafe { &mut *RING.0.get() };
    let ev = if r.head == r.tail {
        None
    } else {
        let ev = r.slots[r.head].take();
        r.head = (r.head + 1) % QUEUE_LEN;
        ev
    };
    cpu::irq_restore(was_enabled);
    ev
}

/// Clear queued events, decoder state and the drop counter (IF=0 callers).
fn reset_ring() {
    // SAFETY: callers hold interrupts disabled (init, self-test, start).
    let r = unsafe { &mut *RING.0.get() };
    r.slots = [None; QUEUE_LEN];
    r.head = 0;
    r.tail = 0;
    r.ps2 = Ps2Decoder::new();
    r.ps2_mouse = Ps2MouseDecoder::new();
    r.dropped = 0;
    USB_POINTER_ACTIVE.store(false, Ordering::Relaxed);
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
    if !kbd_write_cmd(0xD4) || !kbd_write_data(cmd) {
        return false;
    }
    if !wait_output_full() {
        return false;
    }
    let resp = unsafe { inb(KB_DATA) };
    resp == 0xFA
}

/// Send one command byte to the keyboard (port 1) and check for its ACK
/// (`0xFA`). Bounded like `mouse_command`.
fn kbd_command(cmd: u8) -> bool {
    if !kbd_write_data(cmd) {
        return false;
    }
    if !wait_output_full() {
        return false;
    }
    (unsafe { inb(KB_DATA) }) == 0xFA
}

/// Prepare the 8042 (keyboard + mouse) and the event ring before IRQ1/IRQ12
/// are unmasked. Called with interrupts still disabled. With `ps2 == false`
/// (`BootConfig::ps2_mode == none`) the controller is left untouched and the
/// PS/2 IRQ handlers stay inert, simulating a machine without PS/2 devices.
pub fn init(ps2: bool) {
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

    // Read-modify-write the 8042 command byte:
    //   bit 0 = enable IRQ1 (first PS/2 port interrupt) -> set
    //   bit 1 = enable IRQ12 (second PS/2 port interrupt) -> set
    //   bit 4 = disable keyboard clock -> clear
    //   bit 5 = disable aux (mouse) clock -> clear
    //   bit 6 = translate scancodes to set 1 -> set
    // Every step is bounded; if the controller does not answer we simply move
    // on (no PS/2 devices on this machine).
    let mut cmd_ok = false;
    if kbd_write_cmd(0x20) && wait_output_full() {
        let cmd = unsafe { inb(KB_DATA) };
        let new = (cmd | 0x43) & !0x30;
        if kbd_write_cmd(0x60) && kbd_write_data(new) {
            cmd_ok = true;
        }
    }
    drain_output();

    // Explicitly enable the keyboard interface (0xAE): firmware that booted
    // from USB may have left the first PS/2 port disabled/clock-stopped.
    // Then enable scanning (0xF4): UEFI firmware can hand off with the
    // keyboard's scan-enable bit cleared, in which case no scancodes ever
    // arrive even though IRQ1 is wired correctly.
    let mut kbd_ack = false;
    if cmd_ok {
        let _ = kbd_write_cmd(0xAE);
        let _ = wait_input_empty();
        drain_output();
        kbd_ack = kbd_command(0xF4);
        drain_output();
    }

    // Enable the aux port and start mouse data reporting (0xF4). Defaults
    // (100 Hz, 4 counts/mm, 1:1 scaling) are fine for the demo.
    let mouse_ok = cmd_ok && kbd_write_cmd(0xA8) && mouse_command(0xF4);
    drain_output();

    reset_ring();
    PS2_ACTIVE.store(true, Ordering::Relaxed);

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

    // Feed the state machine with IF=0, then release the ring borrow before
    // pushing the decoded event (never two live `&mut Ring`).
    let decoded = {
        // SAFETY: runs inside IRQ1, IF=0.
        let r = unsafe { &mut *RING.0.get() };
        r.ps2.feed(byte)
    };
    if let Some((key, pressed)) = decoded {
        push_key(key, pressed, Source::Ps2);
    }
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
    let decoded = {
        // SAFETY: runs inside IRQ12, IF=0.
        let r = unsafe { &mut *RING.0.get() };
        r.ps2_mouse.feed(byte)
    };
    if let Some(ev) = decoded {
        // A USB pointer has taken over (see `USB_POINTER_ACTIVE`): keep
        // draining/decoding PS/2 packets but do not push duplicate motion.
        if !USB_POINTER_ACTIVE.load(Ordering::Relaxed) {
            push_event(InputEvent::Mouse(ev));
        }
    }
}

/// Set 1 make codes (after the controller's translation): WASD.
fn map_make(sc: u8) -> Option<Key> {
    match sc {
        0x11 => Some(Key::Up),    // W
        0x1F => Some(Key::Down),  // S
        0x1E => Some(Key::Left),  // A
        0x20 => Some(Key::Right), // D
        0x1C => Some(Key::Enter), // Enter
        0x3B => Some(Key::F1),    // F1
        _ => None,
    }
}

/// Second byte after an `0xE0` prefix (cursor keys), with bit 7 stripped.
fn map_extended(sc: u8) -> Option<Key> {
    match sc {
        0x48 => Some(Key::Up),
        0x50 => Some(Key::Down),
        0x4B => Some(Key::Left),
        0x4D => Some(Key::Right),
        _ => None,
    }
}

/// Self-test for the event ring, the PS/2 decoder and the USB HID boot
/// report decoders. Interrupts are disabled across the check so the IRQ1
/// producer cannot interleave; the ring is left empty afterwards. Logs one
/// line on success.
pub fn selftest() -> Result<()> {
    let was_enabled = cpu::irq_save();
    let result = selftest_inner();
    reset_ring();
    cpu::irq_restore(was_enabled);
    result?;
    kprintln!(
        "[kernel] input: event queue ok (63 entries, full drops newest, FIFO, press/release, ps2/usb sources)"
    );
    kprintln!(
        "[kernel] input: HID boot report decoders ok (keyboard 6-key diff, WASD/arrows, mouse signed dx/dy + buttons, generic relative/absolute pointer layout)"
    );
    kprintln!(
        "[kernel] input: PS/2 mouse decoder ok (3-byte packets, 9-bit signed deltas, Y inverted, resync, overflow drop)"
    );
    crate::report!("input.selftest", "ok");
    crate::report!("input.hid", "ok");
    crate::report!("input.queue_capacity", "{}", QUEUE_CAPACITY);
    Ok(())
}

fn selftest_inner() -> Result<()> {
    reset_ring();

    // 1. FIFO order and full event content (press/release/source/mouse).
    let seq = [
        InputEvent::Key(KeyEvent {
            key: Key::Left,
            pressed: true,
            source: Source::Ps2,
        }),
        InputEvent::Key(KeyEvent {
            key: Key::Left,
            pressed: false,
            source: Source::Ps2,
        }),
        InputEvent::Key(KeyEvent {
            key: Key::Right,
            pressed: true,
            source: Source::Usb,
        }),
        InputEvent::Mouse(MouseEvent {
            dx: 3,
            dy: -2,
            buttons: 0x1,
            source: Source::Usb,
        }),
    ];
    for ev in seq {
        push_event(ev);
    }
    for ev in seq {
        if pop() != Some(ev) {
            return Err(Error::corrupt("input selftest: FIFO order/content mismatch"));
        }
    }
    if pop().is_some() {
        return Err(Error::corrupt("input selftest: queue not empty after draining"));
    }

    // 2. PS/2 set-1 decoder: make/break for WASD and 0xE0-prefixed arrows.
    let mut dec = Ps2Decoder::new();
    let cases: [(u8, Option<(Key, bool)>); 16] = [
        (0xE0, None),
        (0x4B, Some((Key::Left, true))),
        (0xE0, None),
        (0xCB, Some((Key::Left, false))),
        (0xE0, None),
        (0x48, Some((Key::Up, true))),
        (0xE0, None),
        (0xC8, Some((Key::Up, false))),
        (0x1E, Some((Key::Left, true))),  // A
        (0x9E, Some((Key::Left, false))), // A release
        (0x11, Some((Key::Up, true))),    // W
        (0x9F, Some((Key::Down, false))), // S release
        (0x20, Some((Key::Right, true))), // D
        (0xE0, None),
        (0x5E, None), // unmapped extended key
        (0x1D, None), // unmapped control key
    ];
    for &(byte, want) in cases.iter() {
        if dec.feed(byte) != want {
            return Err(Error::corrupt("input selftest: PS/2 decode mismatch"));
        }
    }

    // 3. Capacity: 63 events fit (no drops), further events are dropped
    //    (newest), and the oldest 63 stay in FIFO order.
    for _ in 0..QUEUE_CAPACITY {
        push_event(InputEvent::Key(KeyEvent {
            key: Key::Up,
            pressed: true,
            source: Source::Ps2,
        }));
    }
    {
        // SAFETY: self-test holds interrupts disabled.
        let r = unsafe { &*RING.0.get() };
        if r.dropped != 0 {
            return Err(Error::corrupt("input selftest: capacity smaller than QUEUE_LEN - 1"));
        }
    }
    push_event(InputEvent::Key(KeyEvent {
        key: Key::Down,
        pressed: true,
        source: Source::Usb,
    }));
    push_event(InputEvent::Key(KeyEvent {
        key: Key::Down,
        pressed: true,
        source: Source::Usb,
    }));
    {
        // SAFETY: self-test holds interrupts disabled.
        let r = unsafe { &*RING.0.get() };
        if r.dropped != 2 {
            return Err(Error::corrupt("input selftest: full ring did not drop newest events"));
        }
    }
    let mut count = 0usize;
    while let Some(ev) = pop() {
        match ev {
            InputEvent::Key(k) if k.key == Key::Up && k.pressed && k.source == Source::Ps2 => {}
            _ => return Err(Error::corrupt("input selftest: FIFO corrupted while full")),
        }
        count += 1;
    }
    if count != QUEUE_CAPACITY {
        return Err(Error::corrupt("input selftest: drained count mismatch"));
    }

    // 4. USB HID boot report decoders (stage 5d): keyboard make/break diff
    //    over the six keycode slots and mouse signed deltas / buttons.
    let usb_key = |key: Key, pressed: bool| KeyEvent {
        key,
        pressed,
        source: Source::Usb,
    };
    let mut kbd = HidKeyboardDecoder::new();
    let mut out = [usb_key(Key::Up, false); HID_MAX_KEY_EVENTS];

    // W + Right arrow pressed together -> two presses in one report.
    let n = kbd.feed(&[0, 0, 0x1A, 0x4F, 0, 0, 0, 0], &mut out);
    if n != 2 || out[0] != usb_key(Key::Up, true) || out[1] != usb_key(Key::Right, true) {
        return Err(Error::corrupt("input selftest: HID keyboard press decode mismatch"));
    }
    // Same report again: a held key must not repeat.
    if kbd.feed(&[0, 0, 0x1A, 0x4F, 0, 0, 0, 0], &mut out) != 0 {
        return Err(Error::corrupt("input selftest: HID keyboard repeated a held key"));
    }
    // W released and Right arrow released, A pressed, unmapped '1' (0x1E)
    // pressed -> releases come first (in previous-slot order), then the press.
    let n = kbd.feed(&[0, 0, 0x04, 0x1E, 0, 0, 0, 0], &mut out);
    if n != 3
        || out[0] != usb_key(Key::Up, false)
        || out[1] != usb_key(Key::Right, false)
        || out[2] != usb_key(Key::Left, true)
    {
        return Err(Error::corrupt("input selftest: HID keyboard rollover mismatch"));
    }
    // All released: only the mapped A emits a release; the unmapped key is
    // ignored but still tracked.
    let n = kbd.feed(&[0, 0, 0, 0, 0, 0, 0, 0], &mut out);
    if n != 1 || out[0] != usb_key(Key::Left, false) {
        return Err(Error::corrupt("input selftest: HID keyboard release mismatch"));
    }
    // S + D -> Down + Right; Down arrow + Left arrow next -> four events
    // (releases first, then presses).
    let n = kbd.feed(&[0, 0, 0x16, 0x07, 0, 0, 0, 0], &mut out);
    if n != 2 || out[0] != usb_key(Key::Down, true) || out[1] != usb_key(Key::Right, true) {
        return Err(Error::corrupt("input selftest: HID WASD decode mismatch"));
    }
    let n = kbd.feed(&[0, 0, 0x51, 0x50, 0, 0, 0, 0], &mut out);
    if n != 4
        || out[0] != usb_key(Key::Down, false)
        || out[1] != usb_key(Key::Right, false)
        || out[2] != usb_key(Key::Down, true)
        || out[3] != usb_key(Key::Left, true)
    {
        return Err(Error::corrupt("input selftest: HID arrow decode mismatch"));
    }
    // Short report is ignored and leaves the decoder state untouched.
    if kbd.feed(&[0, 0, 0x51], &mut out) != 0 {
        return Err(Error::corrupt("input selftest: HID short keyboard report accepted"));
    }

    let mut mouse = HidMouseDecoder::new();
    let want = MouseEvent {
        dx: 5,
        dy: -5,
        buttons: 0x1,
        source: Source::Usb,
    };
    if mouse.feed(&[0x01, 0x05, 0xFB]) != Some(want) {
        return Err(Error::corrupt("input selftest: HID mouse delta/button decode mismatch"));
    }
    // No movement and no button change -> no event.
    if mouse.feed(&[0x01, 0x00, 0x00]).is_some() {
        return Err(Error::corrupt("input selftest: HID mouse no-op report produced an event"));
    }
    // Extremes of the signed 8-bit range and a button release.
    let want = MouseEvent {
        dx: -128,
        dy: 127,
        buttons: 0x0,
        source: Source::Usb,
    };
    if mouse.feed(&[0x00, 0x80, 0x7F]) != Some(want) {
        return Err(Error::corrupt("input selftest: HID mouse signed delta mismatch"));
    }
    if mouse.feed(&[0x00]).is_some() {
        return Err(Error::corrupt("input selftest: HID short mouse report accepted"));
    }

    // 5. Generic HID pointer (report-descriptor layout): the two interfaces
    //    of VMware's virtual USB mouse (0e0f:0003). Interface 0 is the
    //    absolute pointer (16 buttons, 16-bit X/Y with logical range
    //    0..=32767); interface 1 is the relative mouse (16 buttons, 16-bit
    //    signed X/Y, wheel, pan). Both descriptors must parse.
    let abs_desc: [u8; 66] = [
        0x05, 0x01, 0x09, 0x02, 0xa1, 0x01, 0x09, 0x01, 0xa1, 0x00, 0x05, 0x09, 0x19, 0x01, 0x29,
        0x10, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x10, 0x81, 0x02, 0x05, 0x01, 0x09, 0x30,
        0x09, 0x31, 0x15, 0x00, 0x27, 0xff, 0x7f, 0x00, 0x00, 0x75, 0x10, 0x95, 0x02, 0x81, 0x02,
        0x09, 0x38, 0x15, 0x81, 0x25, 0x7f, 0x75, 0x08, 0x95, 0x01, 0x81, 0x06, 0x05, 0x0c, 0x0a,
        0x38, 0x02, 0x81, 0x06, 0xc0, 0xc0,
    ];
    let rel_desc: [u8; 65] = [
        0x05, 0x01, 0x09, 0x02, 0xa1, 0x01, 0x09, 0x01, 0xa1, 0x00, 0x05, 0x09, 0x19, 0x01, 0x29,
        0x10, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x10, 0x81, 0x02, 0x05, 0x01, 0x09, 0x30,
        0x09, 0x31, 0x16, 0x01, 0x80, 0x26, 0xff, 0x7f, 0x75, 0x10, 0x95, 0x02, 0x81, 0x06, 0x09,
        0x38, 0x15, 0x81, 0x25, 0x7f, 0x75, 0x08, 0x95, 0x01, 0x81, 0x06, 0x05, 0x0c, 0x0a, 0x38,
        0x02, 0x81, 0x06, 0xc0, 0xc0,
    ];
    let abs_layout = match HidPointerLayout::parse(&abs_desc) {
        Some(l) => l,
        None => return Err(Error::corrupt("input selftest: absolute pointer descriptor rejected")),
    };
    if abs_layout.report_len() != 8
        || abs_layout.buttons_bit != 0
        || abs_layout.buttons_count != 16
        || abs_layout.x_bit != 16
        || abs_layout.x_bits != 16
        || abs_layout.x_min != 0
        || abs_layout.x_max != 32767
        || abs_layout.y_bit != 32
        || abs_layout.y_bits != 16
        || abs_layout.y_min != 0
        || abs_layout.y_max != 32767
        || !abs_layout.absolute
    {
        return Err(Error::corrupt("input selftest: absolute pointer layout mismatch"));
    }
    let mut abs = HidPointerDecoder::new(abs_layout);
    // Report captured from VMware's virtual USB mouse: X = 0x46f1 (18161),
    // Y = 0x3d2f (15663), no buttons.
    let want = InputEvent::PointerAbs(AbsPointerEvent {
        x: 0x46f1,
        y: 0x3d2f,
        x_max: 32767,
        y_max: 32767,
        buttons: 0,
        source: Source::Usb,
    });
    if abs.feed(&[0x00, 0x00, 0xf1, 0x46, 0x2f, 0x3d, 0x00, 0x00]) != Some(want) {
        return Err(Error::corrupt("input selftest: absolute pointer report decode mismatch"));
    }
    // Same position and buttons again -> no event (the device keeps
    // reporting at its polling rate even when the pointer is idle).
    if abs.feed(&[0x00, 0x00, 0xf1, 0x46, 0x2f, 0x3d, 0x00, 0x00]).is_some() {
        return Err(Error::corrupt("input selftest: absolute pointer no-op produced an event"));
    }
    // Same position with the left button pressed -> button-only event.
    let want = InputEvent::PointerAbs(AbsPointerEvent {
        x: 0x46f1,
        y: 0x3d2f,
        x_max: 32767,
        y_max: 32767,
        buttons: 0x1,
        source: Source::Usb,
    });
    if abs.feed(&[0x01, 0x00, 0xf1, 0x46, 0x2f, 0x3d, 0x00, 0x00]) != Some(want) {
        return Err(Error::corrupt("input selftest: absolute pointer button mismatch"));
    }
    // Out-of-range coordinates clamp to the logical maximum.
    let want = InputEvent::PointerAbs(AbsPointerEvent {
        x: 32767,
        y: 0,
        x_max: 32767,
        y_max: 32767,
        buttons: 0x1,
        source: Source::Usb,
    });
    if abs.feed(&[0x01, 0x00, 0xff, 0xff, 0x00, 0x00, 0x00, 0x00]) != Some(want) {
        return Err(Error::corrupt("input selftest: absolute pointer range clamp mismatch"));
    }
    let layout = match HidPointerLayout::parse(&rel_desc) {
        Some(l) => l,
        None => return Err(Error::corrupt("input selftest: relative pointer descriptor rejected")),
    };
    if layout.report_len() != 8
        || layout.buttons_bit != 0
        || layout.buttons_count != 16
        || layout.x_bit != 16
        || layout.x_bits != 16
        || layout.x_min != -32767
        || layout.x_max != 32767
        || layout.y_bit != 32
        || layout.y_bits != 16
        || layout.y_min != -32767
        || layout.y_max != 32767
        || layout.absolute
    {
        return Err(Error::corrupt("input selftest: pointer layout mismatch"));
    }
    let mut ptr = HidPointerDecoder::new(layout);
    // buttons = 0x0001, dx = +5, dy = -5, wheel = 0, pan = 0
    let want = InputEvent::Mouse(MouseEvent {
        dx: 5,
        dy: -5,
        buttons: 0x1,
        source: Source::Usb,
    });
    if ptr.feed(&[0x01, 0x00, 0x05, 0x00, 0xfb, 0xff, 0x00, 0x00]) != Some(want) {
        return Err(Error::corrupt("input selftest: pointer report decode mismatch"));
    }
    // No motion and no button change -> no event.
    if ptr.feed(&[0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]).is_some() {
        return Err(Error::corrupt("input selftest: pointer no-op report produced an event"));
    }
    // 16-bit extremes: dx = -32767, dy = +32767, left button released,
    // right button (bit 1) pressed.
    let want = InputEvent::Mouse(MouseEvent {
        dx: -32767,
        dy: 32767,
        buttons: 0x2,
        source: Source::Usb,
    });
    if ptr.feed(&[0x02, 0x00, 0x01, 0x80, 0xff, 0x7f, 0x00, 0x00]) != Some(want) {
        return Err(Error::corrupt("input selftest: pointer 16-bit delta mismatch"));
    }
    if ptr.feed(&[0x00, 0x00, 0x01, 0x80, 0xff, 0x7f]).is_some() {
        return Err(Error::corrupt("input selftest: short pointer report accepted"));
    }

    // 6. PS/2 mouse 3-byte packets: 9-bit signed deltas, Y inverted to
    //    screen coordinates, buttons, resync on a missing bit-3 marker and
    //    overflow packets dropped.
    let mut ps2m = Ps2MouseDecoder::new();
    if ps2m.feed(0x08).is_some() || ps2m.feed(0x05).is_some() {
        return Err(Error::corrupt("input selftest: PS/2 mouse packet ended early"));
    }
    let want = MouseEvent {
        dx: 5,
        dy: -3,
        buttons: 0,
        source: Source::Ps2,
    };
    if ps2m.feed(0x03) != Some(want) {
        return Err(Error::corrupt("input selftest: PS/2 mouse delta decode mismatch"));
    }
    // Left button + negative dx/dy (sign bits 0x10/0x20): dx = -5, dy = +5.
    let want = MouseEvent {
        dx: -5,
        dy: 5,
        buttons: 0x1,
        source: Source::Ps2,
    };
    if ps2m.feed(0x39).is_some()
        || ps2m.feed(0xFB).is_some()
        || ps2m.feed(0xFB) != Some(want)
    {
        return Err(Error::corrupt("input selftest: PS/2 mouse signed/button mismatch"));
    }
    // Same position and buttons again -> no event.
    if ps2m.feed(0x09).is_some() || ps2m.feed(0x00).is_some() || ps2m.feed(0x00).is_some() {
        return Err(Error::corrupt("input selftest: PS/2 mouse no-op produced an event"));
    }
    // Stray byte without the bit-3 marker is dropped; the next packet parses.
    let mut resync = Ps2MouseDecoder::new();
    if resync.feed(0x00).is_some()
        || resync.feed(0x08).is_some()
        || resync.feed(0x04).is_some()
    {
        return Err(Error::corrupt("input selftest: PS/2 mouse resync state wrong"));
    }
    let want = MouseEvent {
        dx: 4,
        dy: -2,
        buttons: 0,
        source: Source::Ps2,
    };
    if resync.feed(0x02) != Some(want) {
        return Err(Error::corrupt("input selftest: PS/2 mouse resync decode mismatch"));
    }
    // Overflow packet (flags bit 6) is dropped.
    let mut ovf = Ps2MouseDecoder::new();
    if ovf.feed(0x48).is_some() || ovf.feed(0x05).is_some() || ovf.feed(0x05).is_some() {
        return Err(Error::corrupt("input selftest: PS/2 mouse overflow accepted"));
    }
    Ok(())
}
