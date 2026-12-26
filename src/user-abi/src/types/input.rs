use core::mem::{align_of, size_of};

// ---------------------------------------------------------------------------
// /dev/input events (SYS_READ returns whole InputEvent records)
// ---------------------------------------------------------------------------

/// Acquire exclusive raw input on this open description in the calling process.
pub const IOCTL_INPUT_GRAB: u32 = 0x4900;

/// Keyboard key event: `code` is a USB HID keyboard/keypad usage from page
/// 0x07 (`KEY_*` constants below), `value` is 1 for press and 0 for release,
/// `min`/`max` are 0.
pub const EV_KEY: u32 = 1;
/// Pointer button event: `code` is `BTN_LEFT`/`BTN_RIGHT`/`BTN_MIDDLE`,
/// `value` is 1 for press and 0 for release.
pub const EV_BUTTON: u32 = 2;
/// Relative pointer motion: `code` is `REL_X`/`REL_Y`, `value` is the signed
/// delta.
pub const EV_REL: u32 = 3;
/// Absolute pointer axis: `code` is `ABS_X`/`ABS_Y`, `value` is the position
/// in the device's logical range `min..=max` (0..=x_max / 0..=y_max).
pub const EV_ABS: u32 = 4;

/// Left mouse button.
pub const BTN_LEFT: u32 = 1;
/// Right mouse button.
pub const BTN_RIGHT: u32 = 2;
/// Middle mouse button.
pub const BTN_MIDDLE: u32 = 3;

/// Relative X axis.
pub const REL_X: u32 = 1;
/// Relative Y axis.
pub const REL_Y: u32 = 2;

/// Absolute X axis.
pub const ABS_X: u32 = 1;
/// Absolute Y axis.
pub const ABS_Y: u32 = 2;

/// Event came from the PS/2 controller.
pub const SRC_PS2: u32 = 1;
/// Event came from a USB HID device.
pub const SRC_USB: u32 = 2;

// Keyboard key codes for `InputEvent.code` (`EV_KEY`): USB HID usage page 0x07.
pub const KEY_A: u32 = 0x04;
pub const KEY_B: u32 = 0x05;
pub const KEY_C: u32 = 0x06;
pub const KEY_D: u32 = 0x07;
pub const KEY_E: u32 = 0x08;
pub const KEY_F: u32 = 0x09;
pub const KEY_G: u32 = 0x0A;
pub const KEY_H: u32 = 0x0B;
pub const KEY_I: u32 = 0x0C;
pub const KEY_J: u32 = 0x0D;
pub const KEY_K: u32 = 0x0E;
pub const KEY_L: u32 = 0x0F;
pub const KEY_M: u32 = 0x10;
pub const KEY_N: u32 = 0x11;
pub const KEY_O: u32 = 0x12;
pub const KEY_P: u32 = 0x13;
pub const KEY_Q: u32 = 0x14;
pub const KEY_R: u32 = 0x15;
pub const KEY_S: u32 = 0x16;
pub const KEY_T: u32 = 0x17;
pub const KEY_U: u32 = 0x18;
pub const KEY_V: u32 = 0x19;
pub const KEY_W: u32 = 0x1A;
pub const KEY_X: u32 = 0x1B;
pub const KEY_Y: u32 = 0x1C;
pub const KEY_Z: u32 = 0x1D;
pub const KEY_DIGIT1: u32 = 0x1E;
pub const KEY_DIGIT2: u32 = 0x1F;
pub const KEY_DIGIT3: u32 = 0x20;
pub const KEY_DIGIT4: u32 = 0x21;
pub const KEY_DIGIT5: u32 = 0x22;
pub const KEY_DIGIT6: u32 = 0x23;
pub const KEY_DIGIT7: u32 = 0x24;
pub const KEY_DIGIT8: u32 = 0x25;
pub const KEY_DIGIT9: u32 = 0x26;
pub const KEY_DIGIT0: u32 = 0x27;
pub const KEY_ENTER: u32 = 0x28;
pub const KEY_ESC: u32 = 0x29;
pub const KEY_BACKSPACE: u32 = 0x2A;
pub const KEY_TAB: u32 = 0x2B;
pub const KEY_SPACE: u32 = 0x2C;
pub const KEY_MINUS: u32 = 0x2D;
pub const KEY_EQUAL: u32 = 0x2E;
pub const KEY_LEFT_BRACKET: u32 = 0x2F;
pub const KEY_RIGHT_BRACKET: u32 = 0x30;
pub const KEY_BACKSLASH: u32 = 0x31;
pub const KEY_NON_US_HASH: u32 = 0x32;
pub const KEY_SEMICOLON: u32 = 0x33;
pub const KEY_APOSTROPHE: u32 = 0x34;
pub const KEY_GRAVE: u32 = 0x35;
pub const KEY_COMMA: u32 = 0x36;
pub const KEY_PERIOD: u32 = 0x37;
pub const KEY_SLASH: u32 = 0x38;
pub const KEY_CAPS_LOCK: u32 = 0x39;
pub const KEY_F1: u32 = 0x3A;
pub const KEY_F2: u32 = 0x3B;
pub const KEY_F3: u32 = 0x3C;
pub const KEY_F4: u32 = 0x3D;
pub const KEY_F5: u32 = 0x3E;
pub const KEY_F6: u32 = 0x3F;
pub const KEY_F7: u32 = 0x40;
pub const KEY_F8: u32 = 0x41;
pub const KEY_F9: u32 = 0x42;
pub const KEY_F10: u32 = 0x43;
pub const KEY_F11: u32 = 0x44;
pub const KEY_F12: u32 = 0x45;
pub const KEY_PRINT_SCREEN: u32 = 0x46;
pub const KEY_SCROLL_LOCK: u32 = 0x47;
pub const KEY_PAUSE: u32 = 0x48;
pub const KEY_INSERT: u32 = 0x49;
pub const KEY_HOME: u32 = 0x4A;
pub const KEY_PAGE_UP: u32 = 0x4B;
pub const KEY_DELETE: u32 = 0x4C;
pub const KEY_END: u32 = 0x4D;
pub const KEY_PAGE_DOWN: u32 = 0x4E;
pub const KEY_RIGHT: u32 = 0x4F;
pub const KEY_LEFT: u32 = 0x50;
pub const KEY_DOWN: u32 = 0x51;
pub const KEY_UP: u32 = 0x52;
pub const KEY_NUM_LOCK: u32 = 0x53;
pub const KEY_NUM_PAD_DIVIDE: u32 = 0x54;
pub const KEY_NUM_PAD_MULTIPLY: u32 = 0x55;
pub const KEY_NUM_PAD_MINUS: u32 = 0x56;
pub const KEY_NUM_PAD_PLUS: u32 = 0x57;
pub const KEY_NUM_PAD_ENTER: u32 = 0x58;
pub const KEY_NUM_PAD1: u32 = 0x59;
pub const KEY_NUM_PAD2: u32 = 0x5A;
pub const KEY_NUM_PAD3: u32 = 0x5B;
pub const KEY_NUM_PAD4: u32 = 0x5C;
pub const KEY_NUM_PAD5: u32 = 0x5D;
pub const KEY_NUM_PAD6: u32 = 0x5E;
pub const KEY_NUM_PAD7: u32 = 0x5F;
pub const KEY_NUM_PAD8: u32 = 0x60;
pub const KEY_NUM_PAD9: u32 = 0x61;
pub const KEY_NUM_PAD0: u32 = 0x62;
pub const KEY_NUM_PAD_DECIMAL: u32 = 0x63;
pub const KEY_INTL_BACKSLASH: u32 = 0x64;
pub const KEY_MENU: u32 = 0x65;
pub const KEY_POWER: u32 = 0x66;
pub const KEY_NUM_PAD_EQUAL: u32 = 0x67;
pub const KEY_F13: u32 = 0x68;
pub const KEY_F14: u32 = 0x69;
pub const KEY_F15: u32 = 0x6A;
pub const KEY_F16: u32 = 0x6B;
pub const KEY_F17: u32 = 0x6C;
pub const KEY_F18: u32 = 0x6D;
pub const KEY_F19: u32 = 0x6E;
pub const KEY_F20: u32 = 0x6F;
pub const KEY_F21: u32 = 0x70;
pub const KEY_F22: u32 = 0x71;
pub const KEY_F23: u32 = 0x72;
pub const KEY_F24: u32 = 0x73;
pub const KEY_LEFT_CTRL: u32 = 0xE0;
pub const KEY_LEFT_SHIFT: u32 = 0xE1;
pub const KEY_LEFT_ALT: u32 = 0xE2;
pub const KEY_LEFT_META: u32 = 0xE3;
pub const KEY_RIGHT_CTRL: u32 = 0xE4;
pub const KEY_RIGHT_SHIFT: u32 = 0xE5;
pub const KEY_RIGHT_ALT: u32 = 0xE6;
pub const KEY_RIGHT_META: u32 = 0xE7;

/// One `/dev/input` record (24 bytes). `SYS_READ` on `/dev/input` blocks until
/// at least one record is available and returns whole records only (nonzero `len`
/// must be at least 24, otherwise `-EINVAL`; `len` is rounded down to a
/// multiple of the record size); `min`/`max` are zero for kinds that do not
/// use them.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputEvent {
    pub kind: u32,
    pub code: u32,
    pub value: i32,
    pub min: i32,
    pub max: i32,
    pub source: u32,
}

const _: () = {
    assert!(size_of::<InputEvent>() == 24);
    assert!(align_of::<InputEvent>() == 4);
};

/// Maximum deliverable byte count for a valid readable /dev/input fd.
/// Only whole records may be consumed, even on a page boundary.
pub const fn input_read_capacity(len: u64) -> Result<u64, crate::Errno> {
    let size = size_of::<InputEvent>() as u64;
    if len != 0 && len < size {
        return Err(crate::errno::EINVAL);
    }
    Ok(len - len % size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_capacity_is_whole_records() {
        assert_eq!(input_read_capacity(0), Ok(0));
        assert_eq!(input_read_capacity(23), Err(crate::errno::EINVAL));
        assert_eq!(input_read_capacity(24), Ok(24));
        assert_eq!(input_read_capacity(47), Ok(24));
        assert_eq!(input_read_capacity(48), Ok(48));
        assert_eq!(input_read_capacity(u64::MAX), Ok(u64::MAX - 15));
    }
}
