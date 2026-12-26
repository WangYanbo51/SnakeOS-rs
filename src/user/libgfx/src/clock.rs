//! Software pacing on the monotonic clock. No hardware VSync is implied.
use snake_user_libc::{errno::EINVAL, time_ms, types::CLOCK_MONOTONIC, Errno};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame {
    pub elapsed_ms: u64,
    pub skipped: u64,
    /// Completed frames per second in the last measurement window.
    pub fps: u32,
}

pub struct FrameClock {
    hz: u64,
    epoch: u64,
    last: u64,
    index: u64,
    window: u64,
    frames: u32,
    fps: u32,
}

impl FrameClock {
    pub fn new(hz: u32) -> Result<Self, Errno> {
        Self::at(hz, time_ms(CLOCK_MONOTONIC)?)
    }

    fn at(hz: u32, now: u64) -> Result<Self, Errno> {
        if !(1..=1000).contains(&hz) {
            return Err(EINVAL);
        }
        Ok(Self {
            hz: hz.into(),
            epoch: now,
            last: now,
            index: 0,
            window: now,
            frames: 0,
            fps: 0,
        })
    }

    fn remaining(&self, now: u64) -> u64 {
        let offset = self
            .index
            .saturating_add(1)
            .saturating_mul(1000)
            .div_ceil(self.hz);
        self.epoch.saturating_add(offset).saturating_sub(now)
    }

    /// Pass to Input::wait. An early input wakeup does not advance the frame.
    pub fn timeout_ms(&self) -> Result<i64, Errno> {
        Ok(self.remaining(time_ms(CLOCK_MONOTONIC)?) as i64)
    }

    pub fn tick(&mut self) -> Result<Option<Frame>, Errno> {
        Ok(self.advance(time_ms(CLOCK_MONOTONIC)?))
    }

    fn advance(&mut self, now: u64) -> Option<Frame> {
        if self.remaining(now) != 0 {
            return None;
        }
        let index = now.saturating_sub(self.epoch).saturating_mul(self.hz) / 1000;
        let skipped = index.saturating_sub(self.index + 1);
        self.index = index;
        let elapsed_ms = now.saturating_sub(self.last);
        self.last = now;
        self.frames += 1;
        let span = now.saturating_sub(self.window);
        if span >= 1000 {
            self.fps = (u64::from(self.frames) * 1000 / span) as u32;
            self.frames = 0;
            self.window = now;
        }
        Some(Frame {
            elapsed_ms,
            skipped,
            fps: self.fps,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cadence_has_no_accumulated_rounding_error() {
        for hz in [30, 60, 120, 1000] {
            let mut c = FrameClock::at(hz, 23).unwrap();
            let frames = (24..=1023).filter_map(|t| c.advance(t)).count();
            assert_eq!(frames, hz as usize);
            assert_eq!(c.fps, hz);
            assert_eq!(c.last, 1023);
        }
        assert!(FrameClock::at(0, 0).is_err());
        assert!(FrameClock::at(1001, 0).is_err());
    }
    #[test]
    fn stalls_skip_expired_deadlines() {
        let mut c = FrameClock::at(60, 100).unwrap();
        assert_eq!(c.advance(116), None);
        assert_eq!(c.remaining(116), 1);
        let f = c.advance(200).unwrap();
        assert_eq!((f.elapsed_ms, f.skipped), (100, 5));
        assert_eq!(c.advance(200), None);
        assert_eq!(c.remaining(200), 17);
    }
}
