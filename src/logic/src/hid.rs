//! HID report descriptor parser (HID 1.11 section 6.2.2) and the report
//! layouts it produces. Pure byte-slice logic: the kernel's `input::hid`
//! decoders use these layouts to split input reports into key/mouse events.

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
