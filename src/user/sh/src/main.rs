//! Small foreground shell. Commands use absolute paths or /BIN/<name>.ELF.
#![no_std]
#![no_main]

use snake_user_libc::{
    errno::{E2BIG, EINVAL, EIO},
    types::*,
    *,
};
mod files;
mod interactive;
mod messages;
use snake_user_liblocale::Locale;
mod utils;
use snake_sh::{Script, Token};
use snake_user_libline::History;
struct Shell {
    locale: Locale,
    resident: bool,
    cwd: Path,
    history: History,
    raw: i32,
}
use files::Path;
snake_user_libc::entry!(main);

fn send(fd: i32, mut bytes: &[u8]) -> Result<(), Errno> {
    while !bytes.is_empty() {
        let n = write(fd, bytes)?;
        if n == 0 {
            return Err(EIO);
        }
        bytes = &bytes[n..];
    }
    Ok(())
}

fn say(bytes: &[u8]) {
    let _ = send(2, bytes);
}

fn cat(fd: i32) -> Result<(), Errno> {
    let mut buf = [0; 512];
    loop {
        let n = read(fd, &mut buf)?;
        if n == 0 {
            return Ok(());
        }
        send(1, &buf[..n])?;
    }
}

fn args<'a>(
    s: &'a Script,
    part: &[Token],
    cwd: &Path,
    words: &mut [&'a [u8]],
    apply: bool,
) -> Result<usize, Errno> {
    use Token::*;
    let mut n = 0;
    let mut tokens = part.iter().copied();
    while let Some(t) = tokens.next() {
        let (dest, flags) = match t {
            Word(..) => {
                words[n] = s.word(t);
                n += 1;
                continue;
            }
            Write => (1, O_WRONLY | O_CREATE | O_TRUNC),
            Append => (1, O_WRONLY | O_CREATE | O_APPEND),
            Read => (0, O_RDONLY),
            _ => return Err(EINVAL),
        };
        let path = s.word(tokens.next().ok_or(EINVAL)?);
        let fd = open(cwd.resolve(path)?.bytes(), flags)?;
        if apply {
            dup2(fd, dest)?;
        }
        close(fd)?;
    }
    Ok(n)
}

fn report_error(locale: Locale, code: Errno) {
    say(errno::errno_name(code).as_bytes());
    say(messages::error_suffix(locale, code));
}

fn set_locale(sh: &mut Shell, args: &[&[u8]]) -> Result<(), Errno> {
    let [tag] = args else { return Err(EINVAL) };
    sh.locale = Locale::parse(tag).ok_or(EINVAL)?;
    Ok(())
}

fn command(s: &Script, part: &[Token], sh: &mut Shell) -> Result<(), Errno> {
    let cwd = &mut sh.cwd;
    let mut words = [&b""[..]; layout::MAX_ARGS - 1];
    let n = args(s, part, cwd, &mut words, true)?;
    let args = &words[..n];
    match args {
        [] => Err(EINVAL),
        [b"cd", rest @ ..] => cwd.cd(rest),
        [b"exit"] => Ok(()),
        [b"poweroff" | b"shutdown" | b"reboot", ..] => Err(EINVAL),
        [b"clear"] => send(1, b"\x1b[2J\x1b[H"),
        [b"help"] => {
            send(
                1,
                b"cd pwd ls [-l] mkdir [-p] touch rm cat echo sleep exit\n\
                     clear history which ln mv cp wc head stat uptime true false help locale\nps free mount lsblk lspci lscpu\npoweroff shutdown reboot\n",
            )?;
            send(1, sh.locale.get(messages::HELP))
        }
        [b"locale"] => {
            send(1, sh.locale.name().as_bytes())?;
            send(1, b"\n")
        }
        [b"locale", rest @ ..] => set_locale(sh, rest),
        [b"history"] => {
            for line in sh.history.entries() {
                send(1, line.bytes())?;
                send(1, b"\n")?;
            }
            Ok(())
        }
        [b"true"] => Ok(()),
        [b"false"] => exit(1),
        [cmd @ (b"which" | b"ln" | b"mv" | b"cp" | b"wc" | b"head" | b"stat" | b"uptime"), rest @ ..] => {
            utils::run(cwd, cmd, rest, sh.locale)
        }
        [b"echo", tail @ ..] => {
            for (i, arg) in tail.iter().enumerate() {
                if i > 0 {
                    send(1, b" ")?;
                }
                send(1, arg)?;
            }
            send(1, b"\n")
        }
        [cmd @ (b"ps" | b"free" | b"mount" | b"lsblk" | b"lspci" | b"lscpu")] => {
            let path: &[u8] = match *cmd {
                b"ps" => b"/proc/processes",
                b"free" => b"/proc/meminfo",
                b"mount" => b"/proc/mounts",
                b"lsblk" => b"/sys/block",
                b"lspci" => b"/sys/pci",
                _ => b"/sys/cpu",
            };
            cat(open(path, O_RDONLY)?)
        }
        [b"cat"] => cat(0),
        [b"cat", path] => cat(open(cwd.resolve(path)?.bytes(), O_RDONLY)?),
        [cmd @ (b"ls" | b"pwd" | b"mkdir" | b"rm" | b"touch"), rest @ ..] => cwd.files(cmd, rest),
        [b"sleep", ms] => {
            let ms = core::str::from_utf8(ms)
                .unwrap()
                .parse()
                .map_err(|_| EINVAL)?;
            say(sh.locale.get(messages::SLEEPING));
            sleep_ms(ms)
        }
        [name, ..] => exec(utils::program(cwd, name)?.bytes(), args),
    }
}

fn child(
    s: &Script,
    part: &[Token],
    sh: &mut Shell,
    input: Option<i32>,
    next: Option<PipeFds>,
) -> Result<(), Errno> {
    if let Some(r) = input {
        dup2(r, 0)?;
        close(r)?;
    }
    if let Some([r, w]) = next {
        close(r)?;
        dup2(w, 1)?;
        close(w)?;
    }
    command(s, part, sh)
}

// wait() is blocking in ABI v1. Watch the independent key stream so a
// foreground program still owns stdin, even while the shell waits.
fn watch(raw: i32, children: &[i64]) -> ! {
    let mut ctrl = 0;
    let mut events = [PollFd {
        fd: raw,
        events: POLLIN,
        revents: 0,
    }];
    while poll(&mut events, -1).is_ok() {
        while let Ok(ev) = read_event(raw) {
            if ev.kind != EV_KEY {
                continue;
            }
            let mask = match ev.code {
                KEY_LEFT_CTRL => 1,
                KEY_RIGHT_CTRL => 2,
                KEY_C if ctrl != 0 && ev.value != 0 => {
                    for &pid in children {
                        let _ = kill(pid);
                    }
                    exit(0)
                }
                _ => continue,
            };
            if ev.value != 0 {
                ctrl |= mask
            } else {
                ctrl &= !mask
            }
        }
    }
    exit(1)
}

fn pipeline(s: &Script, part: &[Token], sh: &mut Shell) -> Result<bool, Errno> {
    let raw = sh.raw;
    let mut children = [0; 8];
    // Parent builtins affect the current shell only outside pipelines.
    if !part.contains(&Token::Pipe) {
        // Skip redirect targets when deciding whether locale is a query.
        // Queries use the usual child path so stdout can be redirected.
        let mut it = part.iter().copied();
        let mut next_word = || {
            while let Some(t) = it.next() {
                if matches!(t, Token::Word(..)) {
                    return Some(s.word(t));
                }
                it.next();
            }
            None
        };
        let cmd = next_word().ok_or(EINVAL)?;
        if matches!(cmd, b"poweroff" | b"shutdown" | b"reboot") {
            if part.len() != 1 {
                return Err(EINVAL);
            }
            if !sh.resident {
                return Err(errno::ENOTSUP);
            }
            let (request, message) = if cmd == b"reboot" {
                (status::PowerRequest::Reboot, messages::REBOOT)
            } else {
                (status::PowerRequest::PowerOff, messages::POWER_OFF)
            };
            say(sh.locale.get(message));
            exit(request as u8)
        }
        if matches!(cmd, b"cd" | b"exit") || (cmd == b"locale" && next_word().is_some()) {
            let mut words = [&b""[..]; layout::MAX_ARGS - 1];
            let n = args(s, part, &sh.cwd, &mut words, false)?;
            match cmd {
                b"cd" => sh.cwd.cd(&words[1..n])?,
                b"locale" => set_locale(sh, &words[1..n])?,
                _ if n != 1 => return Err(EINVAL),
                _ => {
                    say(sh.locale.get(messages::EXIT));
                    exit(0)
                }
            }
            return Ok(true);
        }
    }
    while read_event(raw).is_ok() {}
    let mut used = 0;
    let mut input = None;
    let mut parts = part.split(|t| *t == Token::Pipe).peekable();
    let result: Result<i64, Errno> = (|| {
        while let Some(part) = parts.next() {
            let next = if parts.peek().is_some() {
                Some(pipe(O_CLOEXEC)?)
            } else {
                None
            };
            let spawned = fork();
            if spawned == Ok(0) {
                match child(s, part, sh, input, next) {
                    Ok(()) => exit(0),
                    Err(e) => {
                        report_error(sh.locale, e);
                        exit(1)
                    }
                }
            }
            if let Some(r) = input.take() {
                close(r)?;
            }
            if let Some([r, w]) = next {
                close(w)?;
                input = Some(r);
            }
            children[used] = spawned?;
            used += 1;
        }
        match fork()? {
            0 => watch(raw, &children[..used]),
            pid => Ok(pid),
        }
    })();
    if let Some(r) = input {
        let _ = close(r);
    }
    if result.is_err() {
        for &pid in &children[..used] {
            let _ = kill(pid);
        }
    }
    let mut interrupted = false;
    let mut success = false;
    for &pid in &children[..used] {
        let mut code = 0;
        wait(pid, Some(&mut code))?;
        if status::is_faulted(code) {
            say(sh.locale.get(messages::FAULT));
        }
        success = status::exit_code(code) == Some(0);
        interrupted |= status::is_killed(code);
    }
    let watcher = result?;
    let _ = kill(watcher);
    wait(watcher, None)?;
    if interrupted {
        say(sh.locale.get(messages::INTERRUPTED));
    }
    Ok(success && !interrupted)
}

fn execute(s: &Script, sh: &mut Shell) {
    let mut start = 0;
    let mut run = true;
    let mut success = true;
    for (i, t) in s.tokens().iter().enumerate() {
        if !matches!(t, Token::And | Token::Or | Token::End) {
            continue;
        }
        if run {
            success = match pipeline(s, &s.tokens()[start..i], sh) {
                Ok(ok) => ok,
                Err(e) => {
                    report_error(sh.locale, e);
                    false
                }
            }
        }
        run = match t {
            Token::And => success,
            Token::Or => !success,
            _ => true,
        };
        start = i + 1;
    }
}

fn configured_locale() -> Option<Locale> {
    let fd = open(b"/etc/locale", O_RDONLY | O_CLOEXEC).ok()?;
    let mut buf = [0; 32];
    let result = read(fd, &mut buf);
    let _ = close(fd);
    let n = result.ok()?;
    if n == buf.len() {
        return None;
    }
    Locale::parse(buf[..n].trim_ascii())
}

extern "C" fn main(stack: *const u8) -> ! {
    let raw = open(b"/dev/input", O_RDONLY | O_NONBLOCK | O_CLOEXEC).unwrap();
    let mut sh = Shell {
        locale: configured_locale().unwrap_or_default(),
        // SAFETY: stack comes directly from the ELF entry point.
        resident: unsafe { first_arg_is(stack, b"--resident") },
        raw,
        cwd: Path::root(),
        history: History::EMPTY,
    };
    say(sh.locale.get(messages::WELCOME));
    loop {
        let Some(line) = interactive::read_line(&sh) else {
            exit(0)
        };
        sh.history.push(line);
        match Script::parse(line.bytes()) {
            Ok(s) => execute(&s, &mut sh),
            Err(E2BIG) => report_error(sh.locale, E2BIG),
            Err(_) => say(sh.locale.get(messages::SYNTAX)),
        }
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    exit(101)
}
