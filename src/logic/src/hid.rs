//! HID report descriptor parser (HID 1.11 section 6.2.2), the report layouts
//! it produces, and the pure boot/generic report decoders (keyboard, mouse,
//! pointer, composite report-ID map). Pure byte-slice logic shared by the
//! kernel `input` module and host tests.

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
    /// Bit offset of the modifier bitmap inside the report body (0 when the
    /// descriptor declares no modifier usages).
    pub mods_bit: u8,
    /// Number of modifier bits (0 = no modifier collection, usually 8).
    pub mods_count: u8,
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
    mods_bit: u8,
    mods_count: u8,
    have_mods: bool,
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
        mods_bit: 0,
        mods_count: 0,
        have_mods: false,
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
                                } else if page == 0x07
                                    && (0xE0..=0xE7).contains(&usage)
                                    && bits <= 8
                                    && bit_pos <= 255
                                {
                                    // Modifier bitmap (Usage Page 0x07,
                                    // usages 0xE0..=0xE7, 1-bit variables).
                                    if !r.have_mods {
                                        r.mods_bit = bit_pos as u8;
                                        r.have_mods = true;
                                    }
                                    r.mods_count = r.mods_count.saturating_add(bits as u8).min(8);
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
                            } else if data && !variable && bits == 8 && page == 0x07 && !r.have_keys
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
                    mods_bit: r.mods_bit,
                    mods_count: r.mods_count,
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

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn get(&self, index: usize) -> Option<HidReportLayout> {
        self.entries.get(index).copied().flatten()
    }

    pub fn has_keyboard(&self) -> bool {
        self.entries[..self.len]
            .iter()
            .any(|e| matches!(e, Some(HidReportLayout::Keyboard(_))))
    }

    pub fn has_pointer(&self) -> bool {
        self.entries[..self.len]
            .iter()
            .any(|e| matches!(e, Some(HidReportLayout::Pointer(_))))
    }

    /// True when the descriptor uses report ID prefixes; reports then start
    /// with the ID byte and the layout offsets apply to the bytes after it.
    pub fn uses_report_ids(&self) -> bool {
        self.entries[..self.len].iter().any(|e| match e {
            Some(HidReportLayout::Keyboard(k)) => k.report_id != 0,
            Some(HidReportLayout::Pointer(p)) => p.report_id != 0,
            None => false,
        })
    }

    /// Largest input report in bytes, including the report ID prefix byte
    /// when the descriptor declares one.
    pub fn max_report_len(&self) -> usize {
        let mut max = 0usize;
        for entry in &self.entries[..self.len] {
            let (id, bits) = match entry {
                Some(HidReportLayout::Keyboard(k)) => (k.report_id, k.report_bits),
                Some(HidReportLayout::Pointer(p)) => (p.report_id, p.report_bits),
                None => continue,
            };
            let bytes = (bits as usize).div_ceil(8) + if id != 0 { 1 } else { 0 };
            if bytes > max {
                max = bytes;
            }
        }
        max
    }

    /// Split an input report into (entry index, report body). Reports with
    /// report IDs are matched by their first byte; descriptors without IDs
    /// use the single entry at index 0.
    pub fn match_report<'a>(&self, report: &'a [u8]) -> Option<(usize, &'a [u8])> {
        if self.uses_report_ids() {
            let id = *report.first()?;
            let idx = self.entries[..self.len].iter().position(|e| match e {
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
        (self.report_bits as usize).div_ceil(8)
    }
}

impl HidKeyboardLayout {
    pub fn report_len(&self) -> usize {
        (self.report_bits as usize).div_ceil(8)
    }
}
use crate::input::{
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
#[derive(Clone, Copy, Default)]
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
fn diff_modifiers(prev: u8, now: u8, out: &mut [KeyEvent]) -> usize {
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
fn diff_key_codes(prev: &[u8; 6], keys: &[u8; 6], out: &mut [KeyEvent]) -> usize {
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
#[derive(Clone, Copy, Default)]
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
        if state.have_pos && x == state.prev_x && y == state.prev_y && buttons == state.prev_buttons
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
#[derive(Clone, Copy)]
pub struct HidPointerDecoder {
    layout: HidPointerLayout,
    state: PointerState,
}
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
    pub fn is_pointer_report(&self, report: &[u8]) -> bool {
        matches!(
            self.map.match_report(report),
            Some((idx, _)) if matches!(self.map.get(idx), Some(HidReportLayout::Pointer(_)))
        )
    }

    /// Number of decodable input reports in the map (boot-screen diagnostics).
    pub fn map_len(&self) -> usize {
        self.map.len()
    }

    /// True when reports on this endpoint start with a report ID byte.
    pub fn uses_report_ids(&self) -> bool {
        self.map.uses_report_ids()
    }

    /// Layout of the `index`-th decodable input report (diagnostics).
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
                    read_report_bits(body, layout.mods_bit as usize, layout.mods_count as usize)
                        as u8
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

#[cfg(test)]
mod tests {
    use super::*;

    const BOOT_KEYBOARD: &[u8] = &[
        0x05, 0x01, 0x09, 0x06, 0xA1,
        0x01, // Usage Page (Generic Desktop), Usage (Keyboard), Collection (Application)
        0x05, 0x07, 0x19, 0xE0, 0x29,
        0xE7, // Usage Page (Key Codes), Usage Min (224), Usage Max (231)
        0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x08, 0x81, 0x02, // 8 modifier bits
        0x95, 0x01, 0x75, 0x08, 0x81, 0x01, // reserved byte
        0x95, 0x05, 0x75, 0x01, 0x05, 0x08, 0x19, 0x01, 0x29, 0x05, 0x91, 0x02, // LEDs
        0x95, 0x01, 0x75, 0x03, 0x91, 0x01, // LED padding
        0x95, 0x06, 0x75, 0x08, 0x15, 0x00, 0x25, 0x65, // 6 key codes
        0x05, 0x07, 0x19, 0x00, 0x29, 0x65, 0x81, 0x00, 0xC0,
    ];

    const BOOT_MOUSE: &[u8] = &[
        0x05, 0x01, 0x09, 0x02, 0xA1, 0x01, // Generic Desktop, Mouse, Collection
        0x09, 0x01, 0xA1, 0x00, // Pointer collection
        0x05, 0x09, 0x19, 0x01, 0x29, 0x03, // 3 buttons
        0x15, 0x00, 0x25, 0x01, 0x95, 0x03, 0x75, 0x01, 0x81, 0x02, 0x95, 0x01, 0x75, 0x05, 0x81,
        0x01, // padding
        0x05, 0x01, 0x09, 0x30, 0x09, 0x31, // X, Y
        0x15, 0x81, 0x25, 0x7F, 0x75, 0x08, 0x95, 0x02, 0x81, 0x06, 0xC0, 0xC0,
    ];

    #[test]
    fn parses_boot_keyboard() {
        let map = HidReportMap::parse(BOOT_KEYBOARD).unwrap();
        assert_eq!(map.len(), 1);
        assert!(map.has_keyboard());
        assert!(!map.has_pointer());
        assert!(!map.uses_report_ids());
        assert_eq!(map.max_report_len(), 8);
        match map.get(0).unwrap() {
            HidReportLayout::Keyboard(k) => {
                assert_eq!(k.report_id, 0);
                assert_eq!(k.report_bits, 64);
                assert_eq!(k.mods_bit, 0);
                assert_eq!(k.mods_count, 8);
                assert_eq!(k.keys_bit, 16);
                assert_eq!(k.keys_count, 6);
                assert_eq!(k.keys_bits, 8);
            }
            other => panic!("expected keyboard layout, got {other:?}"),
        }
        let p = HidPointerLayout::parse(BOOT_KEYBOARD);
        assert!(p.is_none());
    }

    #[test]
    fn parses_boot_mouse() {
        let map = HidReportMap::parse(BOOT_MOUSE).unwrap();
        assert_eq!(map.len(), 1);
        assert!(map.has_pointer());
        assert!(!map.has_keyboard());
        assert_eq!(map.max_report_len(), 3);
        match map.get(0).unwrap() {
            HidReportLayout::Pointer(p) => {
                assert_eq!(p.report_id, 0);
                assert_eq!(p.report_bits, 24);
                assert_eq!(p.buttons_bit, 0);
                assert_eq!(p.buttons_count, 3);
                assert_eq!(p.x_bit, 8);
                assert_eq!(p.x_bits, 8);
                assert_eq!(p.x_min, -127);
                assert_eq!(p.x_max, 127);
                assert_eq!(p.y_bit, 16);
                assert!(!p.absolute);
                assert_eq!(p.report_len(), 3);
            }
            other => panic!("expected pointer layout, got {other:?}"),
        }
        assert_eq!(HidPointerLayout::parse(BOOT_MOUSE).unwrap().x_bits, 8);
    }

    #[test]
    fn parses_composite_report_ids() {
        // Keyboard collection under report ID 1, mouse collection under ID 2.
        let mut desc: Vec<u8> = Vec::new();
        desc.extend_from_slice(&[
            0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, 0x85, 0x01, // keyboard, report ID 1
            0x05, 0x07, 0x19, 0xE0, 0x29, 0xE7, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x08,
            0x81, 0x02, 0x95, 0x01, 0x75, 0x08, 0x81, 0x01, 0x95, 0x06, 0x75, 0x08, 0x15, 0x00,
            0x25, 0x65, 0x05, 0x07, 0x19, 0x00, 0x29, 0x65, 0x81, 0x00, 0xC0, 0x05, 0x01, 0x09,
            0x02, 0xA1, 0x01, 0x85, 0x02, // mouse, report ID 2
            0x09, 0x01, 0xA1, 0x00, 0x05, 0x09, 0x19, 0x01, 0x29, 0x03, 0x15, 0x00, 0x25, 0x01,
            0x95, 0x03, 0x75, 0x01, 0x81, 0x02, 0x95, 0x01, 0x75, 0x05, 0x81, 0x01, 0x05, 0x01,
            0x09, 0x30, 0x09, 0x31, 0x15, 0x81, 0x25, 0x7F, 0x75, 0x08, 0x95, 0x02, 0x81, 0x06,
            0xC0, 0xC0,
        ]);
        let map = HidReportMap::parse(&desc).unwrap();
        assert_eq!(map.len(), 2);
        assert!(map.uses_report_ids());
        assert!(map.has_keyboard());
        assert!(map.has_pointer());
        assert_eq!(map.max_report_len(), 9); // 8-byte keyboard body + ID byte
        let k = map.match_report(&[1, 0, 0, 0, 0, 0, 0, 0, 0]).unwrap();
        assert_eq!(k.0, 0);
        assert_eq!(k.1.len(), 8);
        let m = map.match_report(&[2, 0, 0, 0]).unwrap();
        assert_eq!(m.0, 1);
        assert_eq!(m.1.len(), 3);
        assert!(map.match_report(&[3, 0, 0, 0]).is_none());
    }

    #[test]
    fn absolute_pointer_uses_logical_range() {
        let desc: &[u8] = &[
            0x05, 0x01, 0x09, 0x02, 0xA1, 0x01, 0x09, 0x01, 0xA1, 0x00, 0x05, 0x09, 0x19, 0x01,
            0x29, 0x01, 0x15, 0x00, 0x25, 0x01, 0x95, 0x01, 0x75, 0x01, 0x81, 0x02, 0x95, 0x01,
            0x75, 0x07, 0x81, 0x01, 0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x15, 0x00, 0x26, 0xFF,
            0x7F, 0x75, 0x10, 0x95, 0x02, 0x81, 0x02, 0xC0, 0xC0,
        ];
        let map = HidReportMap::parse(desc).unwrap();
        match map.get(0).unwrap() {
            HidReportLayout::Pointer(p) => {
                assert!(p.absolute);
                assert_eq!(p.x_min, 0);
                assert_eq!(p.x_max, 0x7FFF);
                assert_eq!(p.y_max, 0x7FFF);
                assert_eq!(p.report_bits, 40);
            }
            other => panic!("expected pointer layout, got {other:?}"),
        }
    }

    #[test]
    fn parses_boot_mouse_with_report_ids() {
        // Mouse collection under report ID 2 as sent by the MCHOSE G3 V2:
        // interface 0 advertises the boot-mouse subclass but keeps sending
        // report-protocol reports. 16 buttons, 16-bit relative X/Y, wheel and
        // AC pan: an 8-byte body plus the ID byte = 9 bytes on the wire.
        let desc: &[u8] = &[
            0x05, 0x01, 0x09, 0x02, 0xa1, 0x01, 0x85, 0x02, 0x09, 0x01, 0xa1, 0x00, 0x05, 0x09,
            0x19, 0x01, 0x29, 0x10, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x10, 0x81, 0x02,
            0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x16, 0x00, 0x80, 0x26, 0xff, 0x7f, 0x75, 0x10,
            0x95, 0x02, 0x81, 0x06, 0x09, 0x38, 0x15, 0x81, 0x25, 0x7f, 0x75, 0x08, 0x95, 0x01,
            0x81, 0x06, 0x05, 0x0c, 0x0a, 0x38, 0x02, 0x95, 0x01, 0x81, 0x06, 0xc0, 0xc0,
        ];
        let map = HidReportMap::parse(desc).unwrap();
        assert_eq!(map.len(), 1);
        assert!(map.uses_report_ids());
        assert!(map.has_pointer());
        assert!(!map.has_keyboard());
        assert_eq!(map.max_report_len(), 9);
        match map.get(0).unwrap() {
            HidReportLayout::Pointer(p) => {
                assert_eq!(p.report_id, 2);
                assert_eq!(p.report_bits, 64);
                assert_eq!(p.buttons_bit, 0);
                assert_eq!(p.buttons_count, 16);
                assert_eq!(p.x_bit, 16);
                assert_eq!(p.x_bits, 16);
                assert_eq!(p.x_min, -32768);
                assert_eq!(p.x_max, 32767);
                assert_eq!(p.y_bit, 32);
                assert_eq!(p.y_bits, 16);
                assert_eq!(p.y_min, -32768);
                assert_eq!(p.y_max, 32767);
                assert!(!p.absolute);
                assert_eq!(p.report_len(), 8);
            }
            other => panic!("expected pointer layout, got {other:?}"),
        }
        let (idx, body) = map
            .match_report(&[0x02, 0x00, 0x00, 0xff, 0xff, 0, 0, 0, 0])
            .unwrap();
        assert_eq!(idx, 0);
        assert_eq!(body.len(), 8);
        // The boot-keyboard report ID (1) is not part of this collection.
        assert!(map.match_report(&[0x01, 0, 0, 0, 0, 0, 0, 0, 0]).is_none());
    }

    #[test]
    fn rejects_unusable_descriptors() {
        assert!(HidReportMap::parse(&[]).is_none());
        assert!(HidReportMap::parse(&[0xFE, 0x01, 0x00]).is_none()); // long item
                                                                     // Truncated item: usage page declares 2 data bytes but only 1 follows.
        assert!(HidReportMap::parse(&[0x06, 0x00]).is_none());
        // Valid descriptor without any input report fields.
        let only_collection = [0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, 0xC0];
        assert!(HidReportMap::parse(&only_collection).is_none());
        // Push/Pop items are rejected.
        assert!(HidReportMap::parse(&[0x05, 0x01, 0xA4]).is_none());
    }
}

#[cfg(test)]
mod decoder_tests {
    use super::*;
    use crate::input::{AbsPointerEvent, Key, KeyEvent, MouseEvent, Source, HID_MAX_KEY_EVENTS};

    fn usb_key(key: Key, pressed: bool) -> KeyEvent {
        KeyEvent {
            key,
            pressed,
            source: Source::Usb,
        }
    }

    #[test]
    fn boot_keyboard_diff_modifiers_and_leds() {
        let mut kbd = HidKeyboardDecoder::new();
        let mut out = [usb_key(Key::Up, false); HID_MAX_KEY_EVENTS];
        let n = kbd.feed(&[0, 0, 0x1A, 0, 0, 0, 0, 0], &mut out);
        assert_eq!(n, 1);
        assert_eq!(out[0], usb_key(Key::W, true));
        // Same report: no key repeat while held.
        assert_eq!(kbd.feed(&[0, 0, 0x1A, 0, 0, 0, 0, 0], &mut out), 0);
        // Modifier press plus key release in one report: modifier changes
        // come first, then the key-slot diff.
        let n = kbd.feed(&[0x02, 0, 0, 0, 0, 0, 0, 0], &mut out);
        assert_eq!(n, 2);
        assert_eq!(out[0], usb_key(Key::LeftShift, true));
        assert_eq!(out[1], usb_key(Key::W, false));
        // Short report ignored.
        assert_eq!(kbd.feed(&[0; 7], &mut out), 0);
        // Lock keys toggle the decoder's LED state on press only.
        let _ = kbd.feed(&[0; 8], &mut out);
        let n = kbd.feed(&[0, 0, 0x39, 0, 0, 0, 0, 0], &mut out);
        assert_eq!(n, 1);
        assert_eq!(out[0], usb_key(Key::CapsLock, true));
        assert!(kbd.leds().caps_lock());
        let _ = kbd.feed(&[0; 8], &mut out);
        assert!(kbd.leds().caps_lock());
    }

    #[test]
    fn boot_mouse_signed_deltas_and_noop() {
        let mut mouse = HidMouseDecoder::new();
        assert_eq!(
            mouse.feed(&[0x01, 0x05, 0xFB]),
            Some(MouseEvent {
                dx: 5,
                dy: -5,
                buttons: 0x1,
                source: Source::Usb,
            })
        );
        assert_eq!(mouse.feed(&[0x01, 0x00, 0x00]), None);
        assert_eq!(
            mouse.feed(&[0x00, 0x80, 0x7F]),
            Some(MouseEvent {
                dx: -128,
                dy: 127,
                buttons: 0x0,
                source: Source::Usb,
            })
        );
        assert_eq!(mouse.feed(&[0x00]), None);
    }

    #[test]
    fn absolute_pointer_decoder_clamps_and_dedups() {
        let abs_desc: [u8; 66] = [
            0x05, 0x01, 0x09, 0x02, 0xa1, 0x01, 0x09, 0x01, 0xa1, 0x00, 0x05, 0x09, 0x19, 0x01,
            0x29, 0x10, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x10, 0x81, 0x02, 0x05, 0x01,
            0x09, 0x30, 0x09, 0x31, 0x15, 0x00, 0x27, 0xff, 0x7f, 0x00, 0x00, 0x75, 0x10, 0x95,
            0x02, 0x81, 0x02, 0x09, 0x38, 0x15, 0x81, 0x25, 0x7f, 0x75, 0x08, 0x95, 0x01, 0x81,
            0x06, 0x05, 0x0c, 0x0a, 0x38, 0x02, 0x81, 0x06, 0xc0, 0xc0,
        ];
        let layout = HidPointerLayout::parse(&abs_desc).unwrap();
        assert_eq!(layout.report_len(), 8);
        let mut dec = HidPointerDecoder::new(layout);
        let report = [0x00, 0x00, 0xf1, 0x46, 0x2f, 0x3d, 0x00, 0x00];
        assert_eq!(
            dec.feed(&report),
            Some(InputEvent::PointerAbs(AbsPointerEvent {
                x: 0x46f1,
                y: 0x3d2f,
                x_max: 32767,
                y_max: 32767,
                buttons: 0,
                source: Source::Usb,
            }))
        );
        assert_eq!(dec.feed(&report), None);
        let mut btn = report;
        btn[0] = 0x01;
        assert_eq!(
            dec.feed(&btn),
            Some(InputEvent::PointerAbs(AbsPointerEvent {
                x: 0x46f1,
                y: 0x3d2f,
                x_max: 32767,
                y_max: 32767,
                buttons: 1,
                source: Source::Usb,
            }))
        );
    }

    #[test]
    fn composite_map_decoder_dispatches_by_report_id() {
        let combo_desc: [u8; 111] = [
            0x05, 0x01, 0x09, 0x06, 0xa1, 0x01, 0x85, 0x01, 0x05, 0x07, 0x19, 0xe0, 0x29, 0xe7,
            0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x08, 0x81, 0x02, 0x95, 0x01, 0x75, 0x08,
            0x81, 0x01, 0x95, 0x05, 0x75, 0x01, 0x91, 0x02, 0x95, 0x01, 0x75, 0x03, 0x91, 0x01,
            0x95, 0x06, 0x75, 0x08, 0x15, 0x00, 0x25, 0x65, 0x05, 0x07, 0x19, 0x00, 0x29, 0x65,
            0x81, 0x00, 0xc0, 0x05, 0x01, 0x09, 0x02, 0xa1, 0x01, 0x85, 0x02, 0x09, 0x01, 0xa1,
            0x00, 0x05, 0x09, 0x19, 0x01, 0x29, 0x03, 0x15, 0x00, 0x25, 0x01, 0x95, 0x03, 0x75,
            0x01, 0x81, 0x02, 0x95, 0x01, 0x75, 0x05, 0x81, 0x03, 0x05, 0x01, 0x09, 0x30, 0x09,
            0x31, 0x15, 0x81, 0x25, 0x7f, 0x75, 0x08, 0x95, 0x02, 0x81, 0x06, 0xc0, 0xc0,
        ];
        let map = HidReportMap::parse(&combo_desc).unwrap();
        assert_eq!(map.len(), 2);
        assert!(map.has_keyboard() && map.has_pointer() && map.uses_report_ids());
        let mut dec = HidMapDecoder::new(map);
        assert!(dec.is_pointer_report(&[0x02, 0x01, 0x05, 0xfb]));
        assert!(!dec.is_pointer_report(&[0x01, 0x00, 0x00, 0x1a, 0x04, 0, 0, 0, 0]));
        let mut out = [usb_key(Key::Up, false); HID_MAX_KEY_EVENTS];
        let (n, ptr) = dec.feed(&[0x01, 0x00, 0x00, 0x1a, 0x04, 0, 0, 0, 0], &mut out);
        assert_eq!(n, 2);
        assert_eq!(ptr, None);
        assert_eq!(out[0], usb_key(Key::W, true));
        assert_eq!(out[1], usb_key(Key::A, true));
        let (n, ptr) = dec.feed(&[0x02, 0x01, 0x05, 0xfb], &mut out);
        assert_eq!(n, 0);
        assert_eq!(
            ptr,
            Some(InputEvent::Mouse(MouseEvent {
                dx: 5,
                dy: -5,
                buttons: 1,
                source: Source::Usb,
            }))
        );
        // Unknown report ID is ignored.
        let (n, ptr) = dec.feed(&[0x03, 0, 0, 0, 0, 0, 0, 0, 0], &mut out);
        assert_eq!((n, ptr), (0, None));
    }
}
