use snake_game::{decode, encode};
use snake_user_libc::{close, errno::EEXIST, fsync, mkdir, open, read, types::*, write};

type Slots = [&'static [u8]; 2];
const DISK: Slots = [b"/mnt/SAVES/SNAKE.A", b"/mnt/SAVES/SNAKE.B"];
const RAM: Slots = [b"/tmp/SNAKE.A", b"/tmp/SNAKE.B"];

fn load(path: &[u8]) -> Option<u32> {
    let fd = open(path, O_RDONLY).ok()?;
    let mut bytes = [0; 13];
    let n = read(fd, &mut bytes);
    let _ = close(fd);
    decode(&bytes[..n.ok()?])
}

pub struct Score {
    paths: Slots,
    next: usize,
    pub best: u32,
    pub failed: bool,
}

impl Score {
    pub fn open() -> Self {
        let paths = match mkdir(b"/mnt/SAVES") {
            Ok(()) | Err(EEXIST) => DISK,
            _ => RAM,
        };
        let a = load(paths[0]).unwrap_or(0);
        let b = load(paths[1]).unwrap_or(0);
        Self {
            paths,
            next: usize::from(a > b),
            best: a.max(b),
            failed: false,
        }
    }

    pub fn label(&self) -> &'static str {
        if self.failed {
            "SAVE ERROR"
        } else if self.paths == DISK {
            "DISK"
        } else {
            "RAM"
        }
    }

    pub fn update(&mut self, value: u32) {
        if value <= self.best && !self.failed {
            return;
        }
        self.best = self.best.max(value);
        let path = self.paths[self.next];
        self.failed = true;
        let Ok(fd) = open(path, O_WRONLY | O_CREATE | O_TRUNC) else {
            return;
        };
        let data = encode(self.best);
        let saved = write(fd, &data) == Ok(data.len()) && fsync(fd).is_ok();
        if close(fd).is_ok() && saved && load(path) == Some(self.best) {
            self.failed = false;
            self.next ^= 1;
        }
    }
}
