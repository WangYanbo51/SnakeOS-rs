//! User-side snapshot of the process directory for display and path joining.
use super::{send, EINVAL};
use snake_user_libc::{
    close,
    errno::{EEXIST, ENAMETOOLONG, ENOENT, ENOTDIR},
    layout::{MAX_NAME, MAX_PATH},
    mkdir, open, readdir, stat,
    types::*,
    unlink, Errno,
};

pub struct Path {
    bytes: [u8; MAX_PATH],
    len: usize,
}

impl Path {
    pub fn root() -> Self {
        let mut bytes = [0; MAX_PATH];
        bytes[0] = b'/';
        Self { bytes, len: 1 }
    }

    pub fn current() -> Result<Self, Errno> {
        let mut path = Self::root();
        path.len = snake_user_libc::getcwd(&mut path.bytes)?;
        Ok(path)
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    pub fn resolve(&self, path: &[u8]) -> Result<Self, Errno> {
        let mut out = Self::root();
        if !path.starts_with(b"/") {
            out.bytes[..self.len].copy_from_slice(self.bytes());
            out.len = self.len;
        }
        for part in path.split(|&b| b == b'/') {
            match part {
                b"" | b"." => continue,
                b".." => {
                    out.len = out
                        .bytes()
                        .iter()
                        .rposition(|&b| b == b'/')
                        .unwrap_or(0)
                        .max(1);
                }
                _ => {
                    let start = out.len + usize::from(out.len > 1);
                    let end = start + part.len();
                    if part.len() > MAX_NAME || end > MAX_PATH {
                        return Err(ENAMETOOLONG);
                    }
                    out.bytes[start - 1] = b'/';
                    out.bytes[start..end].copy_from_slice(part);
                    out.len = end;
                }
            }
        }
        Ok(out)
    }

    pub fn cd(&mut self, args: &[&[u8]]) -> Result<(), Errno> {
        let next = self.resolve(match args {
            [] => b"/",
            [p] if !p.is_empty() => p,
            _ => return Err(EINVAL),
        })?;
        snake_user_libc::chdir(next.bytes())?;
        *self = next;
        Ok(())
    }

    pub(crate) fn files(&self, cmd: &[u8], args: &[&[u8]]) -> Result<(), Errno> {
        if cmd == b"ls" {
            let (long, args) = match args {
                [b"-l", rest @ ..] => (true, rest),
                _ => (false, args),
            };
            let path = match args {
                [] => self.resolve(b".")?,
                [p] => self.resolve(p)?,
                _ => return Err(EINVAL),
            };
            return list(path.bytes(), long);
        }
        let (parents, args) = match (cmd, args) {
            (b"mkdir", [b"-p", rest @ ..]) => (true, rest),
            _ => (false, args),
        };
        if args.is_empty() {
            return Err(EINVAL);
        }
        for arg in args {
            let path = self.resolve(arg)?;
            let p = path.bytes();
            match cmd {
                b"mkdir" if parents => mkdir_all(p)?,
                b"mkdir" => mkdir(p)?,
                b"touch" => close(open(p, O_WRONLY | O_CREATE)?)?,
                b"rm" => unlink(p)?,
                _ => return Err(EINVAL),
            }
        }
        Ok(())
    }
}

fn directory(path: &[u8]) -> Result<(), Errno> {
    if stat(path)?.kind != FT_DIR {
        return Err(ENOTDIR);
    }
    Ok(())
}

fn mkdir_all(path: &[u8]) -> Result<(), Errno> {
    for i in 1..=path.len() {
        if i == path.len() || path[i] == b'/' {
            let prefix = &path[..i];
            match directory(prefix) {
                Err(ENOENT) => match mkdir(prefix) {
                    Err(EEXIST) => directory(prefix)?,
                    result => result?,
                },
                result => result?,
            }
        }
    }
    Ok(())
}

fn list(path: &[u8], long: bool) -> Result<(), Errno> {
    let color = snake_user_libc::tty_size(1).is_ok();
    let st = stat(path)?;
    if st.kind != FT_DIR {
        return line(path, st.kind, st.size, long, color);
    }
    let mut batch = [Dirent::empty(); 16];
    let mut start = 0;
    loop {
        let count = readdir(path, start, &mut batch)?;
        if count == 0 {
            return Ok(());
        }
        for e in &batch[..count] {
            line(e.name(), e.kind, e.size, long, color)?;
        }
        start += count as u64;
    }
}

fn line(name: &[u8], kind: u32, mut size: u64, long: bool, color: bool) -> Result<(), Errno> {
    let mut buf = [b' '; MAX_PATH + 26];
    let mut n = 0;
    if long {
        buf[0] = match kind {
            FT_DIR => b'd',
            FT_CHARDEV => b'c',
            _ => b'-',
        };
        let mut pos = buf.len();
        loop {
            pos -= 1;
            buf[pos] = b'0' + (size % 10) as u8;
            size /= 10;
            if size == 0 {
                break;
            }
        }
        let digits = buf.len() - pos;
        let width = digits.max(8);
        buf.copy_within(pos.., 2 + width - digits);
        n = 3 + width;
    }
    for &b in name {
        buf[n] = if b.is_ascii_control() { b'?' } else { b };
        n += 1;
    }
    if kind == FT_DIR {
        buf[n] = b'/';
        n += 1;
    }
    buf[n] = b'\n';
    if color && (kind == FT_DIR || name.ends_with(b".ELF")) {
        send(
            1,
            if kind == FT_DIR {
                b"\x1b[94m"
            } else {
                b"\x1b[92m"
            },
        )?;
        let result = send(1, &buf[..=n]);
        send(1, b"\x1b[0m")?;
        result
    } else {
        send(1, &buf[..=n])
    }
}
