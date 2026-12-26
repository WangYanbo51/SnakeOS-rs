//! Exclusive raw input and canvas-relative pointer coordinates.
use snake_user_libc::{
    self as sys,
    errno::{EAGAIN, EINVAL},
    types::*,
    Errno,
};

/// The owning process receives raw events instead of TTY bytes.
pub struct Input(i32);

impl Input {
    pub fn open() -> Result<Self, Errno> {
        let fd = sys::open(b"/dev/input", O_RDONLY | O_NONBLOCK | O_CLOEXEC)?;
        if let Err(err) = sys::input_grab(fd) {
            let _ = sys::close(fd);
            return Err(err);
        }
        Ok(Self(fd))
    }

    /// Wait up to timeout_ms for one event. Zero polls, -1 waits indefinitely.
    pub fn wait(&self, timeout_ms: i64) -> Result<Option<InputEvent>, Errno> {
        if timeout_ms != 0 {
            let mut fds = [PollFd {
                fd: self.0,
                events: POLLIN,
                revents: 0,
            }];
            if sys::poll(&mut fds, timeout_ms)? == 0 {
                return Ok(None);
            }
        }
        match sys::read_event(self.0) {
            Ok(event) => Ok(Some(event)),
            Err(EAGAIN) => Ok(None),
            Err(err) => Err(err),
        }
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        let _ = sys::close(self.0);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pointer {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    buttons: u8,
}

impl Pointer {
    pub fn new(width: u32, height: u32) -> Result<Self, Errno> {
        if width == 0 || height == 0 {
            return Err(EINVAL);
        }
        Ok(Self {
            x: width / 2,
            y: height / 2,
            width,
            height,
            buttons: 0,
        })
    }

    pub fn position(&self) -> (u32, u32) {
        (self.x, self.y)
    }

    pub fn pressed(&self, button: u32) -> bool {
        (BTN_LEFT..=BTN_MIDDLE).contains(&button) && self.buttons & (1 << (button - 1)) != 0
    }

    pub fn move_by(&mut self, dx: i32, dy: i32) {
        self.x = self.x.saturating_add_signed(dx).min(self.width - 1);
        self.y = self.y.saturating_add_signed(dy).min(self.height - 1);
    }

    /// Map the device's entire absolute range to the canvas, inclusive.
    /// Return true only when the position or button state changed.
    pub fn update(&mut self, event: InputEvent) -> bool {
        let old = *self;
        let absolute = |extent: u32| {
            let offset = event.value.clamp(event.min, event.max).abs_diff(event.min);
            (u64::from(offset) * u64::from(extent - 1) / u64::from(event.max.abs_diff(event.min)))
                as u32
        };
        match (event.kind, event.code) {
            (EV_REL, REL_X) => self.move_by(event.value, 0),
            (EV_REL, REL_Y) => self.move_by(0, event.value),
            (EV_ABS, ABS_X) if event.max > event.min => self.x = absolute(self.width),
            (EV_ABS, ABS_Y) if event.max > event.min => self.y = absolute(self.height),
            (EV_BUTTON, BTN_LEFT..=BTN_MIDDLE) => {
                let mask = 1 << (event.code - 1);
                if event.value == 0 {
                    self.buttons &= !mask
                } else {
                    self.buttons |= mask
                }
            }
            _ => {}
        }
        *self != old
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn event(kind: u32, code: u32, value: i32) -> InputEvent {
        InputEvent {
            kind,
            code,
            value,
            min: 0,
            max: 0,
            source: SRC_PS2,
        }
    }

    #[test]
    fn relative_and_buttons() {
        assert_eq!(Pointer::new(0, 1), Err(EINVAL));
        let mut p = Pointer::new(640, 400).unwrap();
        assert_eq!(p.position(), (320, 200));
        p.update(event(EV_REL, REL_X, i32::MIN));
        p.update(event(EV_REL, REL_Y, i32::MAX));
        assert_eq!(p.position(), (0, 399));
        assert!(!p.update(event(EV_KEY, KEY_RIGHT, 1)));
        for b in [BTN_LEFT, BTN_MIDDLE, BTN_RIGHT] {
            assert!(p.update(event(EV_BUTTON, b, 1)));
            assert!(!p.update(event(EV_BUTTON, b, 1)));
        }
        p.update(event(EV_BUTTON, BTN_RIGHT, 0));
        assert!(p.pressed(BTN_LEFT) && p.pressed(BTN_MIDDLE));
        assert!(!p.pressed(BTN_RIGHT) && !p.pressed(0));
    }

    #[test]
    fn absolute_ranges() {
        let mut p = Pointer::new(101, 1).unwrap();
        let mut e = event(EV_ABS, ABS_X, 0);
        assert!(!p.update(e));
        e.min = -20;
        e.max = 60;
        for (v, x) in [(-21, 0), (0, 25), (60, 100), (61, 100)] {
            e.value = v;
            p.update(e);
            assert_eq!(p.position(), (x, 0));
        }
        e.min = i32::MIN;
        e.max = i32::MAX;
        e.value = 0;
        p.update(e);
        assert_eq!(p.position(), (50, 0));
    }
}
