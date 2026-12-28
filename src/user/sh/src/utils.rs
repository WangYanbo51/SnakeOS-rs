//! Shell-only commands and executable lookup.
use super::{messages, send, Path};
use snake_user_libc::{
    errno::{E2BIG, EINVAL},
    types::*,
    *,
};
use snake_user_liblocale::Locale;
pub(super) const BUILTINS: &[&[u8]] = &[
    b"cd",
    b"pwd",
    b"sleep",
    b"exit",
    b"clear",
    b"history",
    b"which",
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
pub(super) fn which(cwd: &Path, name: &[u8], locale: Locale) -> Result<(), Errno> {
    if BUILTINS.contains(&name) {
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
