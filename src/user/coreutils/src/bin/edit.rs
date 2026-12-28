#![no_std]
#![no_main]

use core::fmt::{self, Write};
use snake_coreutils::{editor::*, send, Path};
use snake_user_libc::{errno::*, types::*, *};
use snake_user_liblocale::Locale;
snake_coreutils::tool!(edit);

const CAP: usize = 512 * 1024;

fn load(path: &[u8], buf: &mut [u8]) -> Result<usize, Errno> {
    let fd = match open(path, O_RDONLY) {
        Err(ENOENT) => return Ok(0),
        r => r?,
    };
    let result = (|| {
        let info = fstat(fd)?;
        if info.kind != FT_FILE {
            return Err(EINVAL);
        }
        if info.size > CAP as u64 {
            return Err(EFBIG);
        }
        let mut len = 0;
        while len < buf.len() {
            let n = read(fd, &mut buf[len..(len + 4096).min(CAP)])?;
            if n == 0 {
                break;
            }
            len += n;
        }
        if len as u64 != info.size || read(fd, &mut [0])? != 0 {
            return Err(EIO);
        }
        Ok(len)
    })();
    close(fd)?;
    result
}

fn save(path: &[u8], data: &[u8]) -> Result<(), Errno> {
    let mut tmp = [0; layout::MAX_PATH];
    let dir = path.iter().rposition(|&b| b == b'/').ok_or(EINVAL)? + 1;
    let name = b".edit-0000000000000000";
    let tmp = tmp.get_mut(..dir + name.len()).ok_or(ENAMETOOLONG)?;
    tmp[..dir].copy_from_slice(&path[..dir]);
    tmp[dir..].copy_from_slice(name);
    let pid = getpid()?;
    for (i, c) in tmp.iter_mut().rev().take(16).enumerate() {
        *c = b"0123456789abcdef"[((pid >> (4 * i)) & 15) as usize];
    }
    if path.eq_ignore_ascii_case(tmp) {
        return Err(EINVAL);
    }
    let fd = open(tmp, O_CREATE | O_EXCL | O_WRONLY)?;
    let result = data
        .chunks(4096)
        .try_for_each(|chunk| send(fd, chunk))
        .and_then(|_| fsync(fd))
        .and(close(fd))
        .and_then(|_| rename(tmp, path));
    if result.is_err() {
        let _ = unlink(tmp);
    }
    result
}

struct Screen {
    buf: [u8; 2048],
    n: usize,
    painted: usize,
    top: usize,
    left: usize,
    rows: usize,
    cols: usize,
}
impl Write for Screen {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if self.n + s.len() > self.buf.len() {
            self.flush()?
        }
        if s.len() > self.buf.len() {
            return send(1, s.as_bytes()).map_err(|_| fmt::Error);
        }
        self.buf[self.n..self.n + s.len()].copy_from_slice(s.as_bytes());
        self.n += s.len();
        Ok(())
    }
}
impl Screen {
    fn flush(&mut self) -> fmt::Result {
        send(1, &self.buf[..self.n]).map_err(|_| fmt::Error)?;
        self.n = 0;
        Ok(())
    }
    fn line(&mut self, s: &str, left: usize, len: usize) -> fmt::Result {
        let mut x = 0;
        for c in s.chars() {
            let w = width(c);
            if x >= left + len {
                break;
            }
            if x >= left && x + w <= left + len && c != '\t' {
                self.write_char(display(c))?
            } else {
                for _ in x.max(left)..(x + w).min(left + len) {
                    self.write_char(' ')?
                }
            }
            x += w;
        }
        Ok(())
    }
    fn draw(&mut self, d: &Document, path: &str, status: &str) -> fmt::Result {
        let (row, col) = d.cursor();
        self.top = self.top.min(row).max((row + 1).saturating_sub(self.rows));
        self.left = self.left.min(col).max((col + 1).saturating_sub(self.cols));
        write!(
            self,
            "\x1b[1;1H\x1b[Kedit {} ",
            if d.dirty { "*" } else { "-" }
        )?;
        self.line(path, 0, self.cols - 7)?;
        let mut painted = 0;
        for s in d.text().lines().skip(self.top).take(self.rows) {
            write!(self, "\x1b[{};1H\x1b[K", painted + 2)?;
            self.line(s, self.left, self.cols)?;
            painted += 1;
        }
        for i in painted..self.painted {
            write!(self, "\x1b[{};1H\x1b[K", i + 2)?;
        }
        self.painted = painted;
        let bottom = self.rows + 2;
        write!(self, "\x1b[{bottom};1H\x1b[K")?;
        self.line(status, 0, self.cols)?;
        if self.cols >= status.len() + 18 {
            write!(self, "  {}:{}", row + 1, col + 1)?
        }
        let (y, x) = (row - self.top + 2, col - self.left + 1);
        write!(self, "\x1b[{y};{x}H")?;
        self.flush()
    }
}

fn edit(cwd: &Path, args: &[&[u8]], _: Locale) -> Result<(), Errno> {
    let [name] = args else { return Err(EINVAL) };
    if name.is_empty() || name.ends_with(b"/") {
        return Err(EINVAL);
    }
    let path = cwd.resolve(name)?;
    let title = core::str::from_utf8(path.bytes()).map_err(|_| EINVAL)?;
    tty_size(0)?;
    let size = tty_size(1)?;
    if size.rows < 4 || size.cols < 16 {
        return Err(ENOTTY);
    }
    let mut screen = Screen {
        buf: [0; 2048],
        n: 0,
        painted: 0,
        top: 0,
        left: 0,
        rows: size.rows as usize - 2,
        cols: size.cols as usize - 1,
    };
    // SAFETY: fresh private writable mapping, exclusively owned until exit.
    let buf = unsafe {
        let addr = mmap(
            0,
            CAP as u64,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE | MAP_ANONYMOUS,
        )?;
        core::slice::from_raw_parts_mut(addr as *mut u8, CAP)
    };
    let len = load(path.bytes(), buf)?;
    let mut d = Document::new(buf, len)?;
    let mut keys = Keys::default();
    let mut confirm = false;
    let help = "Ctrl+S save  Ctrl+Q quit";
    let mut status = help;
    send(1, b"\x1b[2J\x1b[?25h")?;
    loop {
        screen.draw(&d, title, status).map_err(|_| EIO)?;
        let mut input = [0; 128];
        let n = read(0, &mut input)?;
        if n == 0 {
            return Err(EIO);
        }
        for &b in &input[..n] {
            let Some(k) = keys.feed(b) else { continue };
            if k == Key::Quit {
                if !d.dirty || confirm {
                    return send(1, b"\x1b[2J\x1b[1;1H");
                }
                confirm = true;
                status = "Ctrl+Q again to discard";
                continue;
            }
            confirm = false;
            status = if k == Key::Save {
                match save(path.bytes(), d.text().as_bytes()) {
                    Ok(()) => {
                        d.dirty = false;
                        "Saved  Ctrl+Q quit"
                    }
                    Err(e) => errno_name(e),
                }
            } else {
                match d.key(k) {
                    Ok(()) => help,
                    Err(e) => errno_name(e),
                }
            };
        }
    }
}
