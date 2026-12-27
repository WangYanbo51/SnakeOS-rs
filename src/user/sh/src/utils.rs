//! Small utilities executed in pipeline children. Exit closes their private FDs.
use super::{messages, send, Path};
use snake_user_libc::{
    errno::{E2BIG, EINVAL, ENOENT},
    types::*,
    *,
};
use snake_user_liblocale::Locale;
pub(super) const BUILTINS: &[&[u8]] = &[
    b"cd",
    b"pwd",
    b"ls",
    b"mkdir",
    b"touch",
    b"rm",
    b"cat",
    b"echo",
    b"sleep",
    b"exit",
    b"clear",
    b"history",
    b"which",
    b"cp",
    b"wc",
    b"head",
    b"stat",
    b"uptime",
    b"true",
    b"false",
    b"help",
    b"locale",
    b"poweroff",
    b"shutdown",
    b"reboot",
];

pub(super) fn program(cwd: &Path, name: &[u8]) -> Result<Path, Errno> {
    if name.is_empty() {
        return Err(EINVAL);
    }
    if name.contains(&b'/') {
        return cwd.resolve(name);
    }
    let mut path = [0; 256];
    let suffix = if name.contains(&b'.') {
        &b""[..]
    } else {
        b".ELF"
    };
    let end = 5 + name.len();
    if end + suffix.len() > path.len() {
        return Err(E2BIG);
    }
    path[..5].copy_from_slice(b"/BIN/");
    path[5..end].copy_from_slice(name);
    path[end..end + suffix.len()].copy_from_slice(suffix);
    path.make_ascii_uppercase();
    cwd.resolve(&path[..end + suffix.len()])
}
fn number(mut n: u64) -> Result<(), Errno> {
    let mut bytes = [0; 20];
    let mut i = bytes.len();
    loop {
        i -= 1;
        bytes[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            return send(1, &bytes[i..]);
        }
    }
}
pub(super) fn run(cwd: &Path, cmd: &[u8], args: &[&[u8]], locale: Locale) -> Result<(), Errno> {
    match (cmd, args) {
        (b"which", [name]) => {
            if BUILTINS.contains(name) {
                send(1, name)?;
                return send(1, locale.get(messages::BUILTIN));
            }
            let path = program(cwd, name)?;
            if stat(path.bytes())?.kind != FT_FILE {
                return Err(EINVAL);
            }
            send(1, path.bytes())?;
            send(1, b"\n")
        }
        (b"uptime", []) => {
            number(time_ms(CLOCK_MONOTONIC)? / 1000)?;
            send(1, locale.get(messages::SECONDS))
        }
        (b"stat", [name]) => {
            let info = stat(cwd.resolve(name)?.bytes())?;
            send(
                1,
                match info.kind {
                    FT_DIR => locale.get(messages::DIRECTORY),
                    FT_FILE => locale.get(messages::FILE),
                    _ => locale.get(messages::DEVICE),
                },
            )?;
            number(info.size)?;
            send(1, locale.get(messages::BYTES))
        }
        (b"cp", [from, to]) => {
            let src = cwd.resolve(from)?;
            let dst = cwd.resolve(to)?;
            if stat(src.bytes())?.kind != FT_FILE || same_file(src.bytes(), dst.bytes())? {
                return Err(EINVAL);
            }
            let input = open(src.bytes(), O_RDONLY)?;
            let output = open(dst.bytes(), O_WRONLY | O_CREATE | O_TRUNC)?;
            let mut buf = [0; 512];
            loop {
                let n = read(input, &mut buf)?;
                if n == 0 {
                    break;
                }
                send(output, &buf[..n])?
            }
            fsync(output)
        }
        (b"wc" | b"head", [] | [_]) => {
            let fd = match args {
                [name] => open(cwd.resolve(name)?.bytes(), O_RDONLY)?,
                _ => 0,
            };
            let (mut lines, mut words, mut bytes, mut inside) = (0, 0, 0, false);
            let mut buf = [0; 512];
            loop {
                let n = read(fd, &mut buf)?;
                if n == 0 {
                    break;
                }
                for (i, c) in buf[..n].iter().enumerate() {
                    if *c == b'\n' {
                        lines += 1;
                        if cmd == b"head" && lines == 10 {
                            return send(1, &buf[..=i]);
                        }
                    }
                    if !inside && !c.is_ascii_whitespace() {
                        words += 1
                    }
                    inside = !c.is_ascii_whitespace();
                }
                bytes += n as u64;
                if cmd == b"head" {
                    send(1, &buf[..n])?
                }
            }
            if cmd == b"wc" {
                number(lines)?;
                send(1, b" ")?;
                number(words)?;
                send(1, b" ")?;
                number(bytes)?;
                send(1, b"\n")?
            }
            Ok(())
        }
        _ => Err(EINVAL),
    }
}

// Paths are normalized by Path::resolve. Current filesystems have no links.
// On FAT two spellings can select one short name. Require distinct directory
// entries before truncating an existing case-only destination.
fn same_file(src: &[u8], dst: &[u8]) -> Result<bool, Errno> {
    if src == dst {
        return Ok(true);
    }
    if !src.eq_ignore_ascii_case(dst) {
        return Ok(false);
    }
    match stat(dst) {
        Err(ENOENT) => return Ok(false),
        Err(e) => return Err(e),
        Ok(_) => {}
    }
    let mut start = 1;
    for (a, b) in src[1..]
        .split(|&c| c == b'/')
        .zip(dst[1..].split(|&c| c == b'/'))
    {
        if a == b {
            start += a.len() + 1;
            continue;
        }
        let parent = &src[..(start - 1).max(1)];
        let mut entries = [Dirent::empty(); 4];
        let (mut index, mut left, mut right) = (0, false, false);
        loop {
            let n = readdir(parent, index, &mut entries)?;
            if n == 0 {
                return Ok(true);
            }
            for item in &entries[..n] {
                left |= item.name() == a;
                right |= item.name() == b;
            }
            if left && right {
                return Ok(false);
            }
            index += n as u64;
        }
    }
    Ok(true)
}
