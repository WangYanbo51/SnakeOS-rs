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
    b"export",
    b"unset",
    b"env",
    b"pwd",
    b"jobs",
    b"fg",
    b"bg",
    b"kill",
    b"sleep",
    b"exit",
    b"logout",
    b"clear",
    b"history",
    b"which",
    b"true",
    b"false",
    b"help",
    b"guest",
    b"whoami",
    b"chmod",
    b"chown",
    b"locale",
    b"poweroff",
    b"shutdown",
    b"reboot",
];

pub(super) fn program(cwd: &Path, name: &[u8], env: &Environment) -> Result<Path, Errno> {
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
    let end = name.len() + suffix.len();
    if end > path.len() {
        return Err(E2BIG);
    }
    path[..name.len()].copy_from_slice(name);
    path[name.len()..end].copy_from_slice(suffix);
    for dir in search_dirs(env) {
        let base = cwd.resolve(dir)?;
        let mut upper = path;
        upper[..end].make_ascii_uppercase();
        for file in [name, &upper[..end], &path[..end]] {
            let candidate = base.resolve(file)?;
            match stat(candidate.bytes()) {
                Ok(info) if info.kind == FT_FILE => return Ok(candidate),
                Ok(_) | Err(errno::ENOENT | errno::ENOTDIR) => (),
                Err(e) => return Err(e),
            }
        }
    }
    Err(errno::ENOENT)
}
pub(super) fn search_dirs(env: &Environment) -> impl Iterator<Item = &[u8]> {
    env.get(b"PATH")
        .unwrap_or_default()
        .split(|&c| c == b':')
        .filter(|s| !s.is_empty())
}
pub(super) fn which(
    cwd: &Path,
    name: &[u8],
    locale: Locale,
    env: &Environment,
) -> Result<(), Errno> {
    if BUILTINS.contains(&name) {
        send(1, name)?;
        return send(1, locale.get(messages::BUILTIN));
    }
    let path = program(cwd, name, env)?;
    if stat(path.bytes())?.kind != FT_FILE {
        return Err(EINVAL);
    }
    send(1, path.bytes())?;
    send(1, b"\n")
}
