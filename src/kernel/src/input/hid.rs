//! USB HID boot/generic report decoders and report-map parser.

use super::{
    AbsPointerEvent, InputEvent, Key, KeyEvent, LedState, MouseEvent, Source, HID_KBD_REPORT_LEN,
    HID_MAX_KEY_EVENTS, HID_MOUSE_REPORT_LEN,
};

/// USB HID boot keyboard report decoder.
///
/// Boot reports are eight bytes: modifier bitmap (byte 0: bits 0..7 are
/// LeftCtrl, LeftShift, LeftAlt, LeftMeta, RightCtrl, RightShift, RightAlt,
/// RightMeta), reserved byte, then six keycodes (HID keyboard usage IDs, 0 =
/// empty slot). The decoder keeps the previous modifier bitmap and six
/// keycodes and emits make/break events for the difference, so a held key
/// never repeats and releasing one of several keys is reported even though
/// the report does not say which slot changed. Unmapped keys are tracked
/// (they still take part in the diff) but emit nothing. Lock-key presses
/// update the decoder's `LedState`.
#[derive(Clone, Copy)]
pub struct HidKeyboardDecoder {
    prev: [u8; 6],
    prev_mods: u8,
    leds: LedState,
}

impl HidKeyboardDecoder {
    pub const fn new() -> Self {
        Self {
            prev: [0; 6],
            prev_mods: 0,
            leds: LedState::new(),
        }
    }

    /// Current lock LED state (Caps/Num/Scroll) tracked from key presses.
    #[cfg(feature = "selftest")]
    pub fn leds(&self) -> LedState {
        self.leds
    }

    /// Feed one boot report. Releases come before presses; modifier changes
    /// come first, then the six-slot key diff. Returns how many events were
    /// written to `out` (at most `HID_MAX_KEY_EVENTS`). Reports shorter than
    /// eight bytes are ignored.
    pub fn feed(&mut self, report: &[u8], out: &mut [KeyEvent; HID_MAX_KEY_EVENTS]) -> usize {
        if report.len() < HID_KBD_REPORT_LEN {
            return 0;
        }
        let mods = report[0];
        let keys = [
            report[2], report[3], report[4], report[5], report[6], report[7],
        ];
        let mut n = diff_modifiers(self.prev_mods, mods, out);
        n += diff_key_codes(&self.prev, &keys, &mut out[n..]);
        self.prev_mods = mods;
        self.prev = keys;
        for ev in out[..n].iter() {
            if ev.pressed {
                self.leds.apply_key(ev.key, true);
            }
        }
        n
    }
}

/// Emit make/break events for the modifier bitmap difference (`prev` ->
/// `now`): releases first, then presses. Returns the number of events.
fn diff_modifiers(
    prev: u8,
    now: u8,
    out: &mut [KeyEvent],
) -> usize {
    let mut n = 0usize;
    let changed = prev ^ now;
    if changed == 0 {
        return 0;
    }
    for bit in 0..8u8 {
        if changed & (1 << bit) != 0 && prev & (1 << bit) != 0 {
            if let Some(key) = map_hid_modifier(bit) {
                if n < out.len() {
                    out[n] = KeyEvent {
                        key,
                        pressed: false,
                        source: Source::Usb,
                    };
                    n += 1;
                }
            }
        }
    }
    for bit in 0..8u8 {
        if changed & (1 << bit) != 0 && now & (1 << bit) != 0 {
            if let Some(key) = map_hid_modifier(bit) {
                if n < out.len() {
                    out[n] = KeyEvent {
                        key,
                        pressed: true,
                        source: Source::Usb,
                    };
                    n += 1;
                }
            }
        }
    }
    n
}

/// Map one bit of the HID boot modifier bitmap (0..7) to its modifier key.
fn map_hid_modifier(bit: u8) -> Option<Key> {
    Some(match bit {
        0 => Key::LeftCtrl,
        1 => Key::LeftShift,
        2 => Key::LeftAlt,
        3 => Key::LeftMeta,
        4 => Key::RightCtrl,
        5 => Key::RightShift,
        6 => Key::RightAlt,
        7 => Key::RightMeta,
        _ => return None,
    })
}

/// Diff two six-slot key-code arrays and emit make/break events for the
/// mapped keys. Releases come before presses; returns the number of events
/// written to `out` (at most `HID_MAX_KEY_EVENTS`). Empty slots (0) and
/// duplicate usages inside one report are ignored; unmapped usages still
/// take part in the diff so their release is tracked.
fn diff_key_codes(
    prev: &[u8; 6],
    keys: &[u8; 6],
    out: &mut [KeyEvent],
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
/// Covers the complete keyboard/keypad usage range 0x04..=0x73 (letters,
/// digits, punctuation, Enter/Esc/Backspace/Tab/Space, lock keys, F1..F24,
/// print/pause/menu/power, navigation cluster, keypad, international
/// backslash) plus the modifier usages 0xE0..=0xE7.
pub fn map_hid_key(usage: u8) -> Option<Key> {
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
        0x2D => Key::Minus,
        0x2E => Key::Equal,
        0x2F => Key::LeftBracket,
        0x30 => Key::RightBracket,
        0x31 => Key::Backslash,
        0x32 => Key::NonUsHash,
        0x33 => Key::Semicolon,
        0x34 => Key::Apostrophe,
        0x35 => Key::Grave,
        0x36 => Key::Comma,
        0x37 => Key::Period,
        0x38 => Key::Slash,
        0x39 => Key::CapsLock,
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
        0x46 => Key::PrintScreen,
        0x47 => Key::ScrollLock,
        0x48 => Key::Pause,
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
        0x53 => Key::NumLock,
        0x54 => Key::NumPadDivide,
        0x55 => Key::NumPadMultiply,
        0x56 => Key::NumPadMinus,
        0x57 => Key::NumPadPlus,
        0x58 => Key::NumPadEnter,
        0x59 => Key::NumPad1,
        0x5A => Key::NumPad2,
        0x5B => Key::NumPad3,
        0x5C => Key::NumPad4,
        0x5D => Key::NumPad5,
        0x5E => Key::NumPad6,
        0x5F => Key::NumPad7,
        0x60 => Key::NumPad8,
        0x61 => Key::NumPad9,
        0x62 => Key::NumPad0,
        0x63 => Key::NumPadDecimal,
        0x64 => Key::IntlBackslash,
        0x65 => Key::Menu,
        0x66 => Key::Power,
        0x67 => Key::NumPadEqual,
        0x68 => Key::F13,
        0x69 => Key::F14,
        0x6A => Key::F15,
        0x6B => Key::F16,
        0x6C => Key::F17,
        0x6D => Key::F18,
        0x6E => Key::F19,
        0x6F => Key::F20,
        0x70 => Key::F21,
        0x71 => Key::F22,
        0x72 => Key::F23,
        0x73 => Key::F24,
        0xE0 => Key::LeftCtrl,
        0xE1 => Key::LeftShift,
        0xE2 => Key::LeftAlt,
        0xE3 => Key::LeftMeta,
        0xE4 => Key::RightCtrl,
        0xE5 => Key::RightShift,
        0xE6 => Key::RightAlt,
        0xE7 => Key::RightMeta,
        _ => return None,
    })
}

// Report layouts and the descriptor parser live in `snake_logic::hid` so the
// host tests can exercise them; the decoders below consume these layouts.
pub use snake_logic::hid::{HidPointerLayout, HidReportLayout, HidReportMap, HID_MAX_REPORTS};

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
    kbd_prev_mods: [u8; HID_MAX_REPORTS],
    kbd_leds: [LedState; HID_MAX_REPORTS],
    ptr_state: [PointerState; HID_MAX_REPORTS],
}

impl HidMapDecoder {
    pub const fn new(map: HidReportMap) -> Self {
        Self {
            map,
            kbd_prev: [[0; 6]; HID_MAX_REPORTS],
            kbd_prev_mods: [0; HID_MAX_REPORTS],
            kbd_leds: [LedState::new(); HID_MAX_REPORTS],
            ptr_state: [PointerState::new(); HID_MAX_REPORTS],
        }
    }

    /// Aggregate lock LED state tracked across the keyboard collections.
    #[cfg(feature = "selftest")]
    pub fn leds(&self) -> LedState {
        let mut bits = 0u8;
        for s in self.kbd_leds.iter() {
            bits |= s.bits();
        }
        LedState::from_bits(bits)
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
                let mods = if layout.mods_count > 0 {
                    read_report_bits(
                        body,
                        layout.mods_bit as usize,
                        layout.mods_count as usize,
                    ) as u8
                } else {
                    0
                };
                let mut keys = [0u8; 6];
                let slots = layout.keys_count.min(6) as usize;
                for (i, slot) in keys.iter_mut().enumerate().take(slots) {
                    *slot = read_report_bits(
                        body,
                        layout.keys_bit as usize + i * layout.keys_bits as usize,
                        layout.keys_bits as usize,
                    ) as u8;
                }
                let mut n = diff_modifiers(self.kbd_prev_mods[idx], mods, out);
                n += diff_key_codes(&self.kbd_prev[idx], &keys, &mut out[n..]);
                self.kbd_prev_mods[idx] = mods;
                self.kbd_prev[idx] = keys;
                for ev in out[..n].iter() {
                    if ev.pressed {
                        self.kbd_leds[idx].apply_key(ev.key, true);
                    }
                }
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

