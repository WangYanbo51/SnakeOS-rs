//! PS/2 protocol decoders: set-1 scancode state machine (make/break,
//! 0xE0-prefixed extended keys, lock-key LED tracking) and the three-byte
//! mouse packet decoder. Pure byte-stream state machines, host-testable.

use crate::input::{Key, LedState, MouseEvent, Source};

/// PS/2 mouse three-byte packet decoder (8042 aux port, stream mode).
///
/// A packet is `[flags, dx, dy]`: flags bit 3 is always 1 (used to resync
/// after a lost byte), bits 0..2 are left/right/middle, bits 4/5 are the
/// sign bits of the 9-bit two's-complement dx/dy, bits 6/7 are overflow
/// flags. PS/2 Y grows upward while `MouseEvent` uses screen coordinates, so
/// dy is negated.
#[derive(Clone, Copy, Default)]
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
#[derive(Clone, Copy, Default)]
pub struct Ps2Decoder {
    extended: bool,
    leds: LedState,
}

impl Ps2Decoder {
    pub const fn new() -> Self {
        Self {
            extended: false,
            leds: LedState::new(),
        }
    }

    /// Lock LED state tracked from lock-key presses.
    pub fn leds(&self) -> LedState {
        self.leds
    }

    /// Feed one data byte from port 0x60. Returns the decoded key and whether
    /// it was a press (`true`) or release (`false`); `None` for the `0xE0`
    /// prefix itself or unmapped keys.
    pub fn feed(&mut self, byte: u8) -> Option<(Key, bool)> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_make_break_and_extended_keys() {
        let mut dec = Ps2Decoder::new();
        let cases: [(u8, Option<(Key, bool)>); 12] = [
            (0xE0, None),
            (0x4B, Some((Key::Left, true))),
            (0xE0, None),
            (0xCB, Some((Key::Left, false))),
            (0x1E, Some((Key::A, true))),
            (0x9E, Some((Key::A, false))),
            (0x2A, Some((Key::LeftShift, true))),
            (0xAA, Some((Key::LeftShift, false))),
            (0x1C, Some((Key::Enter, true))),
            (0x37, Some((Key::NumPadMultiply, true))),
            (0xE0, None),
            (0x5D, Some((Key::Menu, true))),
        ];
        for (byte, want) in cases {
            assert_eq!(dec.feed(byte), want, "byte {byte:#04x}");
        }
        assert_eq!(dec.feed(0x66), None);
    }

    #[test]
    fn tracks_lock_leds_on_press_only() {
        let mut dec = Ps2Decoder::new();
        assert_eq!(dec.leds(), LedState::new());
        assert_eq!(dec.feed(0x3A), Some((Key::CapsLock, true)));
        assert!(dec.leds().caps_lock());
        assert_eq!(dec.feed(0xBA), Some((Key::CapsLock, false)));
        assert!(dec.leds().caps_lock());
        assert_eq!(dec.feed(0x3A), Some((Key::CapsLock, true)));
        assert!(!dec.leds().caps_lock());
        assert_eq!(dec.feed(0x45), Some((Key::NumLock, true)));
        assert!(dec.leds().num_lock());
        assert_eq!(dec.feed(0x46), Some((Key::ScrollLock, true)));
        assert!(dec.leds().scroll_lock());
    }

    #[test]
    fn decodes_mouse_packets_with_sign_and_y_inversion() {
        let mut m = Ps2MouseDecoder::new();
        assert_eq!(m.feed(0x08), None);
        assert_eq!(m.feed(0x05), None);
        assert_eq!(
            m.feed(0x03),
            Some(MouseEvent {
                dx: 5,
                dy: -3,
                buttons: 0,
                source: Source::Ps2,
            })
        );
        // Left button + negative dx/dy: dx = -5, dy = +5.
        assert_eq!(m.feed(0x39), None);
        assert_eq!(m.feed(0xFB), None);
        assert_eq!(
            m.feed(0xFB),
            Some(MouseEvent {
                dx: -5,
                dy: 5,
                buttons: 0x1,
                source: Source::Ps2,
            })
        );
        // Same position and buttons -> no event.
        assert_eq!(m.feed(0x09), None);
        assert_eq!(m.feed(0x00), None);
        assert_eq!(m.feed(0x00), None);
    }

    #[test]
    fn mouse_resync_and_overflow() {
        let mut r = Ps2MouseDecoder::new();
        assert_eq!(r.feed(0x00), None);
        assert_eq!(r.feed(0x08), None);
        assert_eq!(r.feed(0x04), None);
        assert_eq!(
            r.feed(0x02),
            Some(MouseEvent {
                dx: 4,
                dy: -2,
                buttons: 0,
                source: Source::Ps2,
            })
        );
        let mut o = Ps2MouseDecoder::new();
        assert_eq!(o.feed(0x48), None);
        assert_eq!(o.feed(0x05), None);
        assert_eq!(o.feed(0x05), None);
    }
}
