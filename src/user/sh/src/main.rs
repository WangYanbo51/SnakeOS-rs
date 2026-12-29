//! Interactive shell. Explicit paths bypass PATH search.
#![no_std]
#![no_main]

use snake_user_libc::{
    errno::{E2BIG, EINVAL},
    types::*,
    *,
};

mod interactive;
mod jobs;
mod messages;
use snake_user_liblocale::Locale;
mod utils;
use snake_sh::{Script, Token};
use snake_user_libline::History;
struct Shell {
    locale: Locale,
    env: Environment,
    resident: bool,
    cwd: Path,
    history: History,
    jobs: [Option<jobs::Job>; 8],
}
use snake_coreutils::{send, Path};
snake_user_libc::entry!(main);

fn say(bytes: &[u8]) {
    let _ = send(2, bytes);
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
    let locale = Locale::parse(tag).ok_or(EINVAL)?;
    sh.env.set(b"LANG", locale.name().as_bytes())?;
    sh.locale = snake_coreutils::message_locale(&sh.env);
    Ok(())
}

fn update_env(sh: &mut Shell, args: &[&[u8]]) -> Result<(), Errno> {
    match args {
        [b"export", pair] => sh.env.assign(pair)?,
        [b"unset", key] => sh.env.unset(key)?,
        _ => return Err(EINVAL),
    }
    sh.locale = snake_coreutils::message_locale(&sh.env);
    Ok(())
}

// Skip redirection targets without opening them. A guest command must
// drop credentials before even its first redirect is applied.
fn command_words<'a>(s: &'a Script, part: &'a [Token]) -> impl Iterator<Item = &'a [u8]> {
    let mut it = part.iter().copied();
    core::iter::from_fn(move || {
        while let Some(t) = it.next() {
            if matches!(t, Token::Word(..)) {
                return Some(s.word(t));
            }
            it.next();
        }
        None
    })
}

fn account_id(name: &[u8]) -> Result<u32, Errno> {
    match name {
        b"root" | b"0" => Ok(UID_ROOT),
        b"guest" | b"1000" => Ok(UID_GUEST),
        _ => Err(EINVAL),
    }
}

fn command(s: &Script, part: &[Token], sh: &mut Shell) -> Result<(), Errno> {
    let guest = command_words(s, part).next() == Some(b"guest".as_slice());
    if guest {
        setuid(UID_GUEST)?;
        sh.env.set(b"USER", b"guest")?;
    }
    let cwd = &mut sh.cwd;
    let mut words = [&b""[..]; layout::MAX_ARGS - 1];
    let n = args(s, part, cwd, &mut words, true)?;
    let args = &words[usize::from(guest)..n];
    match args {
        [] => Err(EINVAL),
        [b"chmod", mode, path] => {
            let bits = u32::from_str_radix(core::str::from_utf8(mode).map_err(|_| EINVAL)?, 8)
                .map_err(|_| EINVAL)?;
            chmod(cwd.resolve(path)?.bytes(), bits)
        }
        [b"chown", owner, path] => {
            let mut pair = owner.splitn(2, |b| *b == b':');
            let user = pair.next().ok_or(EINVAL)?;
            chown(
                cwd.resolve(path)?.bytes(),
                account_id(user)?,
                account_id(pair.next().unwrap_or(user))?,
            )
        }
        [b"chmod" | b"chown", ..] => Err(EINVAL),
        [b"cd", rest @ ..] => cwd.cd(rest),
        [b"exit" | b"logout"] => Ok(()),
        [b"export" | b"unset", ..] => update_env(sh, args),
        [b"env"] => {
            for entry in sh.env.iter() {
                send(1, entry)?;
                send(1, b"\n")?
            }
            Ok(())
        }
        [b"poweroff" | b"shutdown" | b"reboot", ..] => Err(EINVAL),
        [b"clear"] => send(1, b"\x1b[2J\x1b[H"),
        [b"help"] => {
            send(
                1,
                b"cd pwd ls [-l] mkdir [-p] touch rm cat echo edit sleep exit logout\n\
                     clear history which ln mv cp wc head stat uptime true false help locale env export unset logger\nps free mount lsblk lspci lscpu dmesg\nwhoami guest COMMAND chmod MODE PATH chown USER[:GROUP] PATH\njobs fg bg kill  (& background, Ctrl+Z stop, Ctrl+C interrupt)\npoweroff shutdown reboot\n",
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
        [b"whoami"] => send(
            1,
            if getuid()? == UID_ROOT {
                b"root\n"
            } else {
                b"guest\n"
            },
        ),
        [b"whoami" | b"guest", ..] => Err(EINVAL),
        [b"true"] => Ok(()),
        [b"false"] => exit(1),
        [b"which", name] => utils::which(cwd, name, sh.locale, &sh.env),
        [b"pwd"] => {
            send(1, cwd.bytes())?;
            send(1, b"\n")
        }
        [b"which" | b"pwd", ..] => Err(EINVAL),
        [b"sleep", ms] => {
            let ms = core::str::from_utf8(ms)
                .unwrap()
                .parse()
                .map_err(|_| EINVAL)?;
            say(sh.locale.get(messages::SLEEPING));
            sleep_ms(ms)
        }
        [name, ..] => execve(utils::program(cwd, name, &sh.env)?.bytes(), args, &sh.env),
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

fn pipeline(s: &Script, part: &[Token], sh: &mut Shell, background: bool) -> Result<bool, Errno> {
    jobs::refresh(sh)?;
    // Parent builtins affect the current shell only outside pipelines.
    if !background && !part.contains(&Token::Pipe) {
        // Skip redirect targets when deciding whether locale is a query.
        // Queries use the usual child path so stdout can be redirected.
        let mut words = command_words(s, part);
        let mut next_word = || words.next();
        let cmd = next_word().ok_or(EINVAL)?;
        if matches!(cmd, b"jobs" | b"fg" | b"bg" | b"kill") {
            if part.len() > 2 || part.iter().any(|t| !matches!(t, Token::Word(..))) {
                return Err(EINVAL);
            }
            return jobs::builtin(sh, cmd, next_word());
        }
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
        if matches!(cmd, b"cd" | b"exit" | b"logout" | b"export" | b"unset")
            || (cmd == b"locale" && next_word().is_some())
        {
            let mut words = [&b""[..]; layout::MAX_ARGS - 1];
            let n = args(s, part, &sh.cwd, &mut words, false)?;
            match cmd {
                b"export" | b"unset" => update_env(sh, &words[..n])?,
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
    let index = sh.jobs.iter().position(Option::is_none).ok_or(E2BIG)?;
    let mut job = jobs::Job::new(
        s.word(
            *part
                .iter()
                .find(|t| matches!(t, Token::Word(..)))
                .ok_or(EINVAL)?,
        ),
    );
    let mut input = None;
    let mut parts = part.split(|t| *t == Token::Pipe).peekable();
    let result: Result<(), Errno> = (|| {
        while let Some(part) = parts.next() {
            let next = if parts.peek().is_some() {
                Some(pipe(O_CLOEXEC)?)
            } else {
                None
            };
            let spawned = forkpg(job.group());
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
            job.add(spawned?);
        }
        Ok(())
    })();
    if let Some(r) = input {
        let _ = close(r);
    }
    if let Err(e) = result {
        job.abort();
        return Err(e);
    }
    jobs::start(sh, index, job, background)
}

fn execute(s: &mut Script, sh: &mut Shell) {
    let mut start = 0;
    let mut run = true;
    let mut success = true;
    for i in 0..s.tokens().len() {
        let t = s.tokens()[i];
        if !matches!(t, Token::And | Token::Or | Token::End | Token::Background) {
            continue;
        }
        if run {
            success = match s
                .expand(start, i, &sh.env)
                .and_then(|_| pipeline(s, &s.tokens()[start..i], sh, t == Token::Background))
            {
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
    setsid().unwrap_or_else(|_| exit(2));
    // SAFETY: stack comes directly from the ELF entry point.
    let mut env = unsafe { Environment::from_stack(stack) }.unwrap_or_else(|_| exit(2));
    if env.get(b"PATH").is_none() {
        env.set(b"PATH", b"/BIN").unwrap_or_else(|_| exit(2))
    }
    if env.get(b"LANG").is_none() {
        let tag = configured_locale().unwrap_or_default();
        env.set(b"LANG", tag.name().as_bytes())
            .unwrap_or_else(|_| exit(2))
    }
    let mut sh = Shell {
        locale: snake_coreutils::message_locale(&env),
        env,
        // SAFETY: stack comes directly from the ELF entry point.
        resident: unsafe { first_arg_is(stack, b"--resident") },
        jobs: core::array::from_fn(|_| None),
        cwd: Path::current().unwrap(),
        history: History::EMPTY,
    };
    say(sh.locale.get(messages::WELCOME));
    loop {
        let Some(line) = interactive::read_line(&mut sh) else {
            exit(0)
        };
        sh.history.push(line);
        match Script::parse(line.bytes()) {
            Ok(mut s) => execute(&mut s, &mut sh),
            Err(E2BIG) => report_error(sh.locale, E2BIG),
            Err(_) => say(sh.locale.get(messages::SYNTAX)),
        }
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    exit(101)
}
