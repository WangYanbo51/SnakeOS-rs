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
//! hands each completed report to a decoder from `poll()` (thread context,
//! IF=1). Boot keyboard/mouse interfaces use `HidKeyboardDecoder` /
//! `HidMouseDecoder`; generic and composite interfaces use `HidReportMap` +
//! `HidMapDecoder`, which locates keyboard key arrays and pointer X/Y/button
//! fields from the HID report descriptor and dispatches reports by report ID
//! (so one endpoint can carry a keyboard collection and a mouse collection).
//! The keyboard decoder diffs the key codes against the previous report
//! (make/break, no key repeat while held); the mouse decoder turns buttons +
//! signed dx/dy into a `MouseEvent` and drops no-op reports. All decoders are
//! pure state machines so the self-test can feed synthetic reports through
//! them. `push_event()` is safe from either an interrupt gate or a thread
//! context: the producer disables interrupts around the ring update.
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
#[cfg(feature = "selftest")]
use core::sync::atomic::AtomicU32;

use crate::arch::cpu::{self, inb, outb};
use crate::kprintln;
#[cfg(feature = "selftest")]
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
#[cfg(feature = "selftest")]
const QUEUE_CAPACITY: usize = QUEUE_LEN - 1;
const WAIT_SPINS: usize = 100_000;

/// Logical key codes. Covers the full PC keyboard core (letters, digits,
/// arrows, editing/navigation keys, function keys) so the console and future
/// user-mode programs are not limited to the demo's six keys. Both the PS/2
/// set-1 decoder and the USB HID usage table map into this single model.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[allow(dead_code)]
pub enum Key {
    A, B, C, D, E, F, G, H, I, J, K, L, M, N, O, P, Q, R, S, T, U, V, W, X, Y, Z,
    Digit0, Digit1, Digit2, Digit3, Digit4, Digit5, Digit6, Digit7, Digit8, Digit9,
    Up,
    Down,
    Left,
    Right,
    /// Enter/Return: starts the demo from the boot console.
    Enter,
    Esc,
    Backspace,
    Tab,
    Space,
    /// F1: toggles the boot console in the demo.
    F1,
    F2, F3, F4, F5, F6, F7, F8, F9, F10, F11, F12,
    Insert,
    Delete,
    Home,
    End,
    PageUp,
    PageDown,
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
        let n = diff_key_codes(&self.prev, &keys, out);
        self.prev = keys;
        n
    }
}

/// Diff two six-slot key-code arrays and emit make/break events for the
/// mapped keys. Releases come before presses; returns the number of events
/// written to `out` (at most `HID_MAX_KEY_EVENTS`). Empty slots (0) and
/// duplicate usages inside one report are ignored; unmapped usages still
/// take part in the diff so their release is tracked.
fn diff_key_codes(
    prev: &[u8; 6],
    keys: &[u8; 6],
    out: &mut [KeyEvent; HID_MAX_KEY_EVENTS],
) -> usize {
    let mut n = 0usize;
    for &k in prev.iter() {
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
        if k != 0 && !prev.contains(&k) && !keys[..i].contains(&k) {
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
    n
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

/// Map a USB HID keyboard usage ID (usage page 0x07) to a logical key.
/// Letters are 0x04..=0x1D (A..Z), digits 0x1E..=0x27 (1..9,0), Enter/Esc/
/// Backspace/Tab/Space 0x28..=0x2C, F1..F12 0x3A..=0x45, navigation keys
/// 0x49..=0x52.
fn map_hid_key(usage: u8) -> Option<Key> {
    Some(match usage {
        0x04 => Key::A,
        0x05 => Key::B,
        0x06 => Key::C,
        0x07 => Key::D,
        0x08 => Key::E,
        0x09 => Key::F,
        0x0A => Key::G,
        0x0B => Key::H,
        0x0C => Key::I,
        0x0D => Key::J,
        0x0E => Key::K,
        0x0F => Key::L,
        0x10 => Key::M,
        0x11 => Key::N,
        0x12 => Key::O,
        0x13 => Key::P,
        0x14 => Key::Q,
        0x15 => Key::R,
        0x16 => Key::S,
        0x17 => Key::T,
        0x18 => Key::U,
        0x19 => Key::V,
        0x1A => Key::W,
        0x1B => Key::X,
        0x1C => Key::Y,
        0x1D => Key::Z,
        0x1E => Key::Digit1,
        0x1F => Key::Digit2,
        0x20 => Key::Digit3,
        0x21 => Key::Digit4,
        0x22 => Key::Digit5,
        0x23 => Key::Digit6,
        0x24 => Key::Digit7,
        0x25 => Key::Digit8,
        0x26 => Key::Digit9,
        0x27 => Key::Digit0,
        0x28 => Key::Enter,
        0x29 => Key::Esc,
        0x2A => Key::Backspace,
        0x2B => Key::Tab,
        0x2C => Key::Space,
        0x3A => Key::F1,
        0x3B => Key::F2,
        0x3C => Key::F3,
        0x3D => Key::F4,
        0x3E => Key::F5,
        0x3F => Key::F6,
        0x40 => Key::F7,
        0x41 => Key::F8,
        0x42 => Key::F9,
        0x43 => Key::F10,
        0x44 => Key::F11,
        0x45 => Key::F12,
        0x49 => Key::Insert,
        0x4A => Key::Home,
        0x4B => Key::PageUp,
        0x4C => Key::Delete,
        0x4D => Key::End,
        0x4E => Key::PageDown,
        0x4F => Key::Right,
        0x50 => Key::Left,
        0x51 => Key::Down,
        0x52 => Key::Up,
        _ => return None,
    })
}

/// Layout of a pointer input report parsed from a HID report descriptor.
/// Generic HID mice/tablets (e.g. VMware's virtual USB mouse, which reports
/// as HID class 0x03 subclass 0) do not implement the boot protocol, so
/// their report fields have to be located from the descriptor: button bits
/// and X/Y fields with their size, logical minimum and logical maximum.
/// X/Y may be relative deltas (mouse) or absolute positions (pointer/tablet,
/// e.g. VMware interface 0 with logical range 0..=32767). Bit offsets are
/// counted from the start of the report body; when the descriptor declares
/// report IDs, `report_id` is the ID byte that prefixes the report and the
/// body starts after it (a report ID of 0 means no ID prefix).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct HidPointerLayout {
    /// HID report ID prefix, 0 when the descriptor declares none.
    pub report_id: u8,
    /// Total size of one input report body in bits (rounded up to bytes).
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

/// Layout of a keyboard input report parsed from a HID report descriptor:
/// the key-code array (6 usages of 8 bits in the standard boot layout) and
/// where it starts inside the report body. Used for generic HID keyboards
/// and for composite interfaces whose keyboard and pointer collections live
/// behind separate report IDs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct HidKeyboardLayout {
    /// HID report ID prefix, 0 when the descriptor declares none.
    pub report_id: u8,
    /// Total size of one input report body in bits.
    pub report_bits: u16,
    /// Bit offset of the first key code inside the report body.
    pub keys_bit: u8,
    /// Number of key-code slots (usually 6).
    pub keys_count: u8,
    /// Width of one key code in bits (8 in every keyboard seen so far).
    pub keys_bits: u8,
}

/// One decoded input report layout: a keyboard or a pointer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HidReportLayout {
    Keyboard(HidKeyboardLayout),
    Pointer(HidPointerLayout),
}

/// How many report IDs one descriptor may define (keyboard + mouse + extra
/// feature reports; real devices stay well below this).
pub const HID_MAX_REPORTS: usize = 8;

/// All decodable input reports of a HID interface, keyed by report ID.
/// A composite keyboard+mouse interface has one entry per collection (e.g.
/// report ID 1 = keyboard, report ID 2 = mouse); a plain mouse or keyboard
/// has a single entry with `report_id == 0`.
#[derive(Clone, Copy)]
pub struct HidReportMap {
    entries: [Option<HidReportLayout>; HID_MAX_REPORTS],
    len: usize,
}

/// Working state for one report while parsing a descriptor.
#[derive(Clone, Copy)]
struct ReportBuild {
    id: u8,
    bits: u16,
    buttons_bit: u8,
    buttons_count: u8,
    have_buttons: bool,
    /// (bit offset, bit width, logical min, logical max, relative)
    x: Option<(u8, u8, i32, i32, bool)>,
    y: Option<(u8, u8, i32, i32, bool)>,
    keys_bit: u8,
    keys_count: u8,
    keys_bits: u8,
    have_keys: bool,
}

impl ReportBuild {
    const EMPTY: Self = Self {
        id: 0,
        bits: 0,
        buttons_bit: 0,
        buttons_count: 0,
        have_buttons: false,
        x: None,
        y: None,
        keys_bit: 0,
        keys_count: 0,
        keys_bits: 0,
        have_keys: false,
    };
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

impl HidReportMap {
    /// Parse a HID report descriptor (HID 1.11 section 6.2.2) into the set of
    /// decodable input reports. Supports descriptors without report IDs
    /// (single mouse/keyboard) and composite descriptors with report IDs
    /// where e.g. report ID 1 is a keyboard collection and report ID 2 a
    /// pointer collection on the same interrupt-IN endpoint. Returns `None`
    /// when no keyboard or pointer collection is found.
    pub fn parse(desc: &[u8]) -> Option<Self> {
        let mut reports = [ReportBuild::EMPTY; HID_MAX_REPORTS];
        let mut n_reports = 1usize;
        let mut cur = 0usize;
        let mut i = 0usize;
        let mut usage_page: u16 = 0;
        let mut logical_min: i32 = 0;
        let mut logical_max: i32 = 0;
        let mut report_size: u32 = 0;
        let mut report_count: u32 = 0;
        // Local items, reset after every Main item.
        let mut usages = [(0u16, 0u16); 16];
        let mut n_usages = 0usize;
        let mut usage_min: (u16, u16) = (0, 0);
        let mut has_range = false;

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
                        if report_count > 1024 {
                            return None;
                        }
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
                            let r = &mut reports[cur];
                            let bit_pos = r.bits as u32;
                            if data && variable && bits > 0 {
                                if page == 0x09 && (1..=16).contains(&usage) {
                                    if !r.have_buttons {
                                        if bit_pos > 255 {
                                            return None;
                                        }
                                        r.buttons_bit = bit_pos as u8;
                                        r.have_buttons = true;
                                    }
                                    r.buttons_count =
                                        r.buttons_count.saturating_add(bits as u8).min(16);
                                } else if page == 0x01
                                    && usage == 0x30
                                    && r.x.is_none()
                                    && bits <= 16
                                    && bit_pos <= 255
                                {
                                    r.x = Some((
                                        bit_pos as u8,
                                        bits as u8,
                                        logical_min,
                                        logical_max,
                                        relative,
                                    ));
                                } else if page == 0x01
                                    && usage == 0x31
                                    && r.y.is_none()
                                    && bits <= 16
                                    && bit_pos <= 255
                                {
                                    r.y = Some((
                                        bit_pos as u8,
                                        bits as u8,
                                        logical_min,
                                        logical_max,
                                        relative,
                                    ));
                                }
                            } else if data
                                && !variable
                                && bits == 8
                                && page == 0x07
                                && !r.have_keys
                            {
                                // Keyboard key-code array (Usage Page 0x07,
                                // Input Array, 8-bit usages). Key codes live
                                // in the low byte of each field.
                                if bit_pos > 255 {
                                    return None;
                                }
                                r.keys_bit = bit_pos as u8;
                                r.keys_count = report_count.min(8) as u8;
                                r.keys_bits = 8;
                                r.have_keys = true;
                            }
                            let next = bit_pos.checked_add(bits)?;
                            // One report body is capped at 64 bytes; larger
                            // descriptors cannot be buffered by the xHCI slots.
                            if next > 512 {
                                return None;
                            }
                            r.bits = next as u16;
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
                    0x08 => {
                        // Report ID switches the report the following Input
                        // items belong to; each ID has its own bit offset.
                        if raw > 255 {
                            return None;
                        }
                        let id = raw as u8;
                        let idx = match (0..n_reports).find(|&j| reports[j].id == id) {
                            Some(j) => j,
                            None => {
                                if n_reports >= HID_MAX_REPORTS {
                                    return None;
                                }
                                reports[n_reports] = ReportBuild::EMPTY;
                                reports[n_reports].id = id;
                                let j = n_reports;
                                n_reports += 1;
                                j
                            }
                        };
                        cur = idx;
                    }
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

        let mut map = Self {
            entries: [None; HID_MAX_REPORTS],
            len: 0,
        };
        for r in reports.iter().take(n_reports) {
            if r.bits == 0 {
                continue;
            }
            let layout = if let (Some(x), Some(y)) = (r.x, r.y) {
                if x.4 != y.4 || x.1 == 0 || y.1 == 0 {
                    None
                } else {
                    let absolute = !x.4;
                    let (x_max, y_max) = if absolute {
                        (abs_field_max(x.1, x.3), abs_field_max(y.1, y.3))
                    } else {
                        (x.3, y.3)
                    };
                    Some(HidReportLayout::Pointer(HidPointerLayout {
                        report_id: r.id,
                        report_bits: r.bits,
                        buttons_bit: r.buttons_bit,
                        buttons_count: r.buttons_count,
                        x_bit: x.0,
                        x_bits: x.1,
                        x_min: x.2,
                        x_max,
                        y_bit: y.0,
                        y_bits: y.1,
                        y_min: y.2,
                        y_max,
                        absolute,
                    }))
                }
            } else if r.have_keys {
                Some(HidReportLayout::Keyboard(HidKeyboardLayout {
                    report_id: r.id,
                    report_bits: r.bits,
                    keys_bit: r.keys_bit,
                    keys_count: r.keys_count,
                    keys_bits: r.keys_bits,
                }))
            } else {
                None
            };
            if let Some(layout) = layout {
                if map.len < HID_MAX_REPORTS {
                    map.entries[map.len] = Some(layout);
                    map.len += 1;
                }
            }
        }
        if map.len == 0 {
            None
        } else {
            Some(map)
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn get(&self, index: usize) -> Option<HidReportLayout> {
        self.entries.get(index).copied().flatten()
    }

    pub fn has_keyboard(&self) -> bool {
        (0..self.len).any(|i| matches!(self.entries[i], Some(HidReportLayout::Keyboard(_))))
    }

    pub fn has_pointer(&self) -> bool {
        (0..self.len).any(|i| matches!(self.entries[i], Some(HidReportLayout::Pointer(_))))
    }

    /// True when the descriptor uses report ID prefixes; reports then start
    /// with the ID byte and the layout offsets apply to the bytes after it.
    pub fn uses_report_ids(&self) -> bool {
        (0..self.len).any(|i| match self.entries[i] {
            Some(HidReportLayout::Keyboard(k)) => k.report_id != 0,
            Some(HidReportLayout::Pointer(p)) => p.report_id != 0,
            None => false,
        })
    }

    /// Largest input report in bytes, including the report ID prefix byte
    /// when the descriptor declares one.
    pub fn max_report_len(&self) -> usize {
        let mut max = 0usize;
        for i in 0..self.len {
            let (id, bits) = match self.entries[i] {
                Some(HidReportLayout::Keyboard(k)) => (k.report_id, k.report_bits),
                Some(HidReportLayout::Pointer(p)) => (p.report_id, p.report_bits),
                None => continue,
            };
            let bytes = (bits as usize + 7) / 8 + if id != 0 { 1 } else { 0 };
            if bytes > max {
                max = bytes;
            }
        }
        max
    }

    /// Split an input report into (entry index, report body). Reports with
    /// report IDs are matched by their first byte; descriptors without IDs
    /// use the single entry at index 0.
    fn match_report<'a>(&self, report: &'a [u8]) -> Option<(usize, &'a [u8])> {
        if self.uses_report_ids() {
            let id = *report.first()?;
            let idx = (0..self.len).find(|&i| match self.entries[i] {
                Some(HidReportLayout::Keyboard(k)) => k.report_id == id,
                Some(HidReportLayout::Pointer(p)) => p.report_id == id,
                None => false,
            })?;
            Some((idx, &report[1..]))
        } else {
            Some((0, report))
        }
    }
}

impl HidPointerLayout {
    /// Parse a HID report descriptor and return its first pointer layout
    /// (mouse or tablet). Kept as a convenience wrapper for single-report
    /// descriptors; composite descriptors go through `HidReportMap::parse`.
    #[cfg(feature = "selftest")]
    pub fn parse(desc: &[u8]) -> Option<Self> {
        let map = HidReportMap::parse(desc)?;
        for i in 0..map.len() {
            if let Some(HidReportLayout::Pointer(p)) = map.get(i) {
                return Some(p);
            }
        }
        None
    }

    pub fn report_len(&self) -> usize {
        (self.report_bits as usize + 7) / 8
    }
}

impl HidKeyboardLayout {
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

/// State of one generic pointer decoder (relative or absolute).
#[derive(Clone, Copy)]
struct PointerState {
    prev_buttons: u8,
    prev_x: i32,
    prev_y: i32,
    have_pos: bool,
}

impl PointerState {
    const fn new() -> Self {
        Self {
            prev_buttons: 0,
            prev_x: 0,
            prev_y: 0,
            have_pos: false,
        }
    }
}

/// Decode one pointer report body according to `layout`. Relative layouts
/// produce `InputEvent::Mouse`; absolute layouts produce
/// `InputEvent::PointerAbs` and only emit when the position or buttons
/// actually change, so a device that reports continuously at its polling
/// interval does not flood the ring.
fn decode_pointer(
    layout: &HidPointerLayout,
    state: &mut PointerState,
    report: &[u8],
) -> Option<InputEvent> {
    if report.len() < layout.report_len() {
        return None;
    }
    let buttons = (read_report_bits(
        report,
        layout.buttons_bit as usize,
        layout.buttons_count as usize,
    ) as u8)
        & 0x07;
    let x = read_report_field(
        report,
        layout.x_bit as usize,
        layout.x_bits as usize,
        layout.x_min < 0,
    );
    let y = read_report_field(
        report,
        layout.y_bit as usize,
        layout.y_bits as usize,
        layout.y_min < 0,
    );
    if layout.absolute {
        let x = (x - layout.x_min).clamp(0, layout.x_max);
        let y = (y - layout.y_min).clamp(0, layout.y_max);
        if state.have_pos
            && x == state.prev_x
            && y == state.prev_y
            && buttons == state.prev_buttons
        {
            return None;
        }
        state.prev_x = x;
        state.prev_y = y;
        state.prev_buttons = buttons;
        state.have_pos = true;
        return Some(InputEvent::PointerAbs(AbsPointerEvent {
            x,
            y,
            x_max: layout.x_max,
            y_max: layout.y_max,
            buttons,
            source: Source::Usb,
        }));
    }
    let dx = x.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
    let dy = y.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
    if dx == 0 && dy == 0 && buttons == state.prev_buttons {
        return None;
    }
    state.prev_buttons = buttons;
    Some(InputEvent::Mouse(MouseEvent {
        dx,
        dy,
        buttons,
        source: Source::Usb,
    }))
}

/// Decoder for a single generic HID pointer report (see `HidPointerLayout`).
#[cfg(feature = "selftest")]
#[derive(Clone, Copy)]
pub struct HidPointerDecoder {
    layout: HidPointerLayout,
    state: PointerState,
}

#[cfg(feature = "selftest")]
impl HidPointerDecoder {
    pub const fn new(layout: HidPointerLayout) -> Self {
        Self {
            layout,
            state: PointerState::new(),
        }
    }

    pub fn feed(&mut self, report: &[u8]) -> Option<InputEvent> {
        decode_pointer(&self.layout, &mut self.state, report)
    }
}

/// Decoder for a HID interface described by a `HidReportMap`: dispatches
/// each report by its report ID and decodes keyboard collections into key
/// events and pointer collections into mouse/pointer events. This is what
/// lets a composite keyboard+mouse endpoint (report ID 1 = keyboard, report
/// ID 2 = mouse) drive both input paths from one interrupt-IN endpoint.
#[derive(Clone, Copy)]
pub struct HidMapDecoder {
    map: HidReportMap,
    kbd_prev: [[u8; 6]; HID_MAX_REPORTS],
    ptr_state: [PointerState; HID_MAX_REPORTS],
}

impl HidMapDecoder {
    pub const fn new(map: HidReportMap) -> Self {
        Self {
            map,
            kbd_prev: [[0; 6]; HID_MAX_REPORTS],
            ptr_state: [PointerState::new(); HID_MAX_REPORTS],
        }
    }

    /// Boot-screen diagnostics (selftest builds only): (decodable reports,
    /// report IDs used, largest report in bytes, keyboard collection present,
    /// pointer present).
    #[cfg(feature = "selftest")]
    pub fn summary(&self) -> (usize, bool, usize, bool, bool) {
        (
            self.map.len(),
            self.map.uses_report_ids(),
            self.map.max_report_len(),
            self.map.has_keyboard(),
            self.map.has_pointer(),
        )
    }

    /// True when this raw report (including its report ID byte, if any)
    /// belongs to a pointer collection of the map.
    #[cfg(feature = "selftest")]
    pub fn is_pointer_report(&self, report: &[u8]) -> bool {
        matches!(
            self.map.match_report(report),
            Some((idx, _)) if matches!(self.map.get(idx), Some(HidReportLayout::Pointer(_)))
        )
    }

    /// Number of decodable input reports in the map (boot-screen diagnostics).
    #[cfg(feature = "selftest")]
    pub fn map_len(&self) -> usize {
        self.map.len()
    }

    /// True when reports on this endpoint start with a report ID byte.
    #[cfg(feature = "selftest")]
    pub fn uses_report_ids(&self) -> bool {
        self.map.uses_report_ids()
    }

    /// Layout of the `index`-th decodable input report (diagnostics).
    #[cfg(feature = "selftest")]
    pub fn map_get(&self, index: usize) -> Option<HidReportLayout> {
        self.map.get(index)
    }

    /// Feed one raw input report (including the report ID byte when the
    /// descriptor declares report IDs). Key events are written to `out` and
    /// the count is returned; a pointer event, if any, is returned in the
    /// second tuple element.
    pub fn feed(
        &mut self,
        report: &[u8],
        out: &mut [KeyEvent; HID_MAX_KEY_EVENTS],
    ) -> (usize, Option<InputEvent>) {
        let Some((idx, body)) = self.map.match_report(report) else {
            return (0, None);
        };
        match self.map.get(idx) {
            Some(HidReportLayout::Keyboard(layout)) => {
                if body.len() < layout.report_len() || layout.keys_count == 0 {
                    return (0, None);
                }
                let mut keys = [0u8; 6];
                let slots = layout.keys_count.min(6) as usize;
                for i in 0..slots {
                    keys[i] = read_report_bits(
                        body,
                        layout.keys_bit as usize + i * layout.keys_bits as usize,
                        layout.keys_bits as usize,
                    ) as u8;
                }
                let n = diff_key_codes(&self.kbd_prev[idx], &keys, out);
                self.kbd_prev[idx] = keys;
                (n, None)
            }
            Some(HidReportLayout::Pointer(layout)) => {
                let ev = decode_pointer(&layout, &mut self.ptr_state[idx], body);
                (0, ev)
            }
            None => (0, None),
        }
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
/// the resulting key event. Must stay allocation-free and print-free.
fn feed_keyboard_byte(byte: u8) {
    // Feed the state machine with IF=0, then release the ring borrow before
    // pushing the decoded event (never two live `&mut Ring`).
    let decoded = {
        // SAFETY: runs with IF=0 (IRQ1 or poll_ps2's critical section).
        let r = unsafe { &mut *RING.0.get() };
        r.ps2.feed(byte)
    };
    if let Some((key, pressed)) = decoded {
        push_key(key, pressed, Source::Ps2);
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
        let _ = PS2_FIRST_BYTE.compare_exchange(
            u32::MAX,
            byte as u32,
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
    }
    feed_keyboard_byte(byte);
}

/// Poll the 8042 output buffer from thread context. This is a fallback for
/// machines whose 8042 raises OBF but whose IRQ1 never reaches the LAPIC /
/// IOAPIC: the byte is still decoded and delivered (and counted separately
/// so the boot console can tell "no IRQ" from "no keyboard data at all").
/// Returns true when a byte was consumed.
pub fn poll_ps2() -> bool {
    if !PS2_ACTIVE.load(Ordering::Relaxed) {
        return false;
    }
    let was = crate::arch::cpu::irq_save();
    let status = unsafe { inb(KB_STATUS) };
    let mut got = false;
    if status & ST_OBF != 0 {
        let byte = unsafe { inb(KB_DATA) };
        if status & ST_AUX != 0 {
            // Aux (mouse) byte: decode it like IRQ12 would, unless a USB
            // pointer already owns the cursor.
            let decoded = {
                // SAFETY: IF=0 critical section.
                let r = unsafe { &mut *RING.0.get() };
                r.ps2_mouse.feed(byte)
            };
            if let Some(ev) = decoded {
                if !USB_POINTER_ACTIVE.load(Ordering::Relaxed) {
                    push_event(InputEvent::Mouse(ev));
                }
            }
        } else {
            #[cfg(feature = "selftest")]
            {
                PS2_POLL_HITS.fetch_add(1, Ordering::Relaxed);
                let _ = PS2_POLL_FIRST.compare_exchange(
                    u32::MAX,
                    byte as u32,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                );
            }
            feed_keyboard_byte(byte);
        }
        got = true;
    }
    crate::arch::cpu::irq_restore(was);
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

/// Set 1 make codes (after the controller's translation) mapped to logical
/// keys: letters, digits, editing keys, space, F1..F12.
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
        0x1C => Key::Enter,
        0x1E => Key::A,
        0x1F => Key::S,
        0x20 => Key::D,
        0x21 => Key::F,
        0x22 => Key::G,
        0x23 => Key::H,
        0x24 => Key::J,
        0x25 => Key::K,
        0x26 => Key::L,
        0x2C => Key::Z,
        0x2D => Key::X,
        0x2E => Key::C,
        0x2F => Key::V,
        0x30 => Key::B,
        0x31 => Key::N,
        0x32 => Key::M,
        0x39 => Key::Space,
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
        0x57 => Key::F11,
        0x58 => Key::F12,
        _ => return None,
    })
}

/// Second byte after an `0xE0` prefix (arrows and navigation cluster), with
/// bit 7 stripped.
fn map_extended(sc: u8) -> Option<Key> {
    Some(match sc {
        0x48 => Key::Up,
        0x50 => Key::Down,
        0x4B => Key::Left,
        0x4D => Key::Right,
        0x52 => Key::Insert,
        0x53 => Key::Delete,
        0x47 => Key::Home,
        0x4F => Key::End,
        0x49 => Key::PageUp,
        0x51 => Key::PageDown,
        _ => return None,
    })
}

#[cfg(feature = "selftest")]
mod selftest;
#[cfg(feature = "selftest")]
pub use selftest::selftest;
