//! Small foreground shell. Commands use absolute paths or /BIN/<name>.ELF.
#![no_std]
#![no_main]

use snake_user_libc::{
    errno::{E2BIG, EINVAL, EIO},
    types::*,
    *,
};
mod files;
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

fn command(line: &str, cwd: &Path) -> Result<(), Errno> {
    let mut words = [&b""[..]; layout::MAX_ARGS - 1];
    let mut n = 0;
    for word in line.split_ascii_whitespace() {
        *words.get_mut(n).ok_or(E2BIG)? = word.as_bytes();
        n += 1;
    }
    let mut args = &words[..n];
    while let [rest @ .., op, path] = args {
        let (dest, flags) = match *op {
            b">" => (1, O_WRONLY | O_CREATE | O_TRUNC),
            b">>" => (1, O_WRONLY | O_CREATE | O_APPEND),
            b"<" => (0, O_RDONLY),
            _ => break,
        };
        let fd = open(cwd.resolve(path)?.bytes(), flags)?;
        dup2(fd, dest)?;
        close(fd)?;
        args = rest;
    }
    match args {
        [] => Err(EINVAL),
        [b"echo", tail @ ..] => {
            for (i, arg) in tail.iter().enumerate() {
                if i > 0 {
                    send(1, b" ")?;
                }
                send(1, arg)?;
            }
            send(1, b"\n")
        }
        [b"cat"] => cat(0),
        [b"cat", path] => cat(open(cwd.resolve(path)?.bytes(), O_RDONLY)?),
        [cmd @ (b"ls" | b"pwd" | b"mkdir" | b"rm" | b"touch"), rest @ ..] => cwd.files(cmd, rest),
        [b"sleep", ms] => {
            let ms = core::str::from_utf8(ms)
                .unwrap()
                .parse()
                .map_err(|_| EINVAL)?;
            say(b"sleeping\n");
            sleep_ms(ms)
        }
        [name, ..] if name.contains(&b'/') => exec(cwd.resolve(name)?.bytes(), args),
        [name, ..] => {
            let mut path = [0; 21];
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
            exec(&path[..end + suffix.len()], args)
        }
    }
}

fn child(line: &str, cwd: &Path, input: Option<i32>, next: Option<PipeFds>) -> Result<(), Errno> {
    if let Some(r) = input {
        dup2(r, 0)?;
        close(r)?;
    }
    if let Some([r, w]) = next {
        close(r)?;
        dup2(w, 1)?;
        close(w)?;
    }
    command(line, cwd)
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

fn pipeline(line: &str, raw: i32, cwd: &Path) -> Result<(), Errno> {
    let mut children = [0; 8];
    if line.split('|').count() > children.len() || line.split('|').any(|s| s.trim().is_empty()) {
        return Err(EINVAL);
    }
    while read_event(raw).is_ok() {}
    let mut used = 0;
    let mut input = None;
    let mut parts = line.split('|').peekable();
    let result: Result<i64, Errno> = (|| {
        while let Some(part) = parts.next() {
            let next = if parts.peek().is_some() {
                Some(pipe(O_CLOEXEC)?)
            } else {
                None
            };
            let spawned = fork();
            if spawned == Ok(0) {
                match child(part, cwd, input, next) {
                    Ok(()) => exit(0),
                    Err(e) => {
                        say(errno::errno_name(e).as_bytes());
                        say(b"\n");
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
    for &pid in &children[..used] {
        let mut code = 0;
        wait(pid, Some(&mut code))?;
        if status::is_faulted(code) {
            say(b"program fault\n");
        }
        interrupted |= status::is_killed(code);
    }
    let watcher = result?;
    let _ = kill(watcher);
    wait(watcher, None)?;
    if interrupted {
        say(b"interrupted\n");
    }
    Ok(())
}

extern "C" fn main(_: *const u8) -> ! {
    let raw = open(b"/dev/input", O_RDONLY | O_NONBLOCK | O_CLOEXEC).unwrap();
    say(b"SnakeOS sh - type help\n");
    let mut cwd = Path::root();
    let mut line = [0; 256];
    loop {
        say(b"sh> ");
        let mut n = 0;
        let mut escape = 0;
        loop {
            let mut byte = [0];
            if read(0, &mut byte) != Ok(1) {
                exit(0)
            }
            let c = byte[0];
            if escape == 1 && c == b'[' {
                escape = 2;
                continue;
            }
            if escape == 2 {
                if c >= 0x40 {
                    escape = 0;
                }
                continue;
            }
            escape = 0;
            match c {
                27 => escape = 1,
                4 if n == 0 => exit(0),
                3 if n == 0 => continue,
                3 => {
                    say(b"^C\n");
                    n = 0;
                    break;
                }
                8 | 127 if n > 0 => {
                    n -= 1;
                    say(b"\x08");
                }
                b'\n' | b'\r' => {
                    say(b"\n");
                    break;
                }
                32..=126 if n < line.len() => {
                    line[n] = c;
                    n += 1;
                    say(&byte);
                }
                _ => {}
            }
        }
        let text = core::str::from_utf8(&line[..n]).unwrap().trim();
        match text {
            "" => {}
            "exit" => {
                say(b"shell exit\n");
                exit(0)
            }
            "help" => {
                say(b"ls [-l] [path]  cd [path]  pwd  mkdir [-p]  touch  rm\n");
                say(b"echo cat sleep exit | < > >>\n");
                say(b"Try ls /BIN, mkdir /tmp/test, snake, gfxtest or myapp | cat\n")
            }
            _ => {
                let result = if text.split_ascii_whitespace().next() == Some("cd") {
                    cwd.cd(&text[2..])
                } else {
                    pipeline(text, raw, &cwd)
                };
                if let Err(e) = result {
                    say(errno::errno_name(e).as_bytes());
                    say(b"\n");
                }
            }
        }
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    exit(101)
}
