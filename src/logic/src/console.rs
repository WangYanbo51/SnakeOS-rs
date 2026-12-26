//! US keyboard translation for the raw console byte stream.
pub mod csi;
use crate::input::{key_hid_usage, KeyEvent, Source};

#[derive(Default)]
pub struct Keyboard {
    modifiers: [u8; 2],
    caps: bool,
}

impl Keyboard {
    pub const fn new() -> Self {
        Self {
            modifiers: [0; 2],
            caps: false,
        }
    }

    /// Return the initialized prefix of out. Each source owns its modifiers.
    pub fn translate(&mut self, event: KeyEvent, out: &mut [u8; 4]) -> usize {
        let code = key_hid_usage(event.key);
        if code >= 0xe0 {
            let idx = usize::from(event.source == Source::Usb);
            let mask = 1 << (code - 0xe0);
            if event.pressed {
                self.modifiers[idx] |= mask;
            } else {
                self.modifiers[idx] &= !mask;
            }
            return 0;
        }
        if !event.pressed {
            return 0;
        }
        let mods = self.modifiers[0] | self.modifiers[1];
        let shift = mods & 0x22 != 0;
        let seq: &[u8] = match code {
            4..=29 => {
                out[0] = if mods & 0x11 != 0 {
                    code - 3
                } else {
                    (if shift ^ self.caps { b'A' } else { b'a' }) + code - 4
                };
                return 1;
            }
            30..=39 => {
                let row = if shift { b"!@#$%^&*()" } else { b"1234567890" };
                out[0] = row[(code - 30) as usize];
                return 1;
            }
            40 => b"\n",
            41 => b"\x1b",
            42 => b"\x7f",
            43 => b"\t",
            44 => b" ",
            45..=56 => {
                let row = if shift {
                    b"_+{}|~:\"~<>?"
                } else {
                    b"-=[]\\#;'\x60,./"
                };
                out[0] = row[(code - 45) as usize];
                return 1;
            }
            57 => {
                self.caps = !self.caps;
                return 0;
            }
            73 => b"\x1b[2~",
            74 => b"\x1b[H",
            75 => b"\x1b[5~",
            76 => b"\x1b[3~",
            77 => b"\x1b[F",
            78 => b"\x1b[6~",
            79 => b"\x1b[C",
            80 => b"\x1b[D",
            81 => b"\x1b[B",
            82 => b"\x1b[A",
            _ => return 0,
        };
        out[..seq.len()].copy_from_slice(seq);
        seq.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::Key;
    #[test]
    fn keyboard_stream() {
        let mut keyboard = Keyboard::new();
        let mut check = |key, pressed, expected: &[u8]| {
            let mut out = [0; 4];
            let n = keyboard.translate(
                KeyEvent {
                    key,
                    pressed,
                    source: Source::Usb,
                },
                &mut out,
            );
            assert_eq!(&out[..n], expected);
        };
        check(Key::A, true, b"a");
        check(Key::A, false, b"");
        check(Key::CapsLock, true, b"");
        check(Key::A, true, b"A");
        check(Key::LeftShift, true, b"");
        check(Key::A, true, b"a");
        check(Key::Digit1, true, b"!");
        check(Key::RightCtrl, true, b"");
        check(Key::C, true, b"\x03");
        check(Key::Left, true, b"\x1b[D");
        check(Key::Right, true, b"\x1b[C");
        check(Key::Backspace, true, b"\x7f");
    }
}
