//! The framebuffer wraps only when the next printable byte arrives.
use super::{say, utils::BUILTINS, Shell};
use snake_user_libc::{read, readdir, tty_size, types::*};
use snake_user_libline::{Editor, Event, Line, LIMIT};

fn motion(mut n: usize, dir: u8) {
    if n == 0 {
        return;
    }
    let mut seq = [0; 12];
    let mut p = seq.len() - 1;
    seq[p] = dir;
    while n != 0 {
        p -= 1;
        seq[p] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    seq[p - 2..p].copy_from_slice(b"\x1b[");
    say(&seq[p - 2..]);
}
struct Display {
    cols: usize,
    prompt: usize,
    cursor: usize,
    len: usize,
}
impl Display {
    fn start(sh: &Shell) -> Self {
        let cols = tty_size(2).map_or(80, |t| usize::from(t.cols).max(1));
        let path = sh.cwd.bytes();
        let path = core::str::from_utf8(path).unwrap_or("?");
        let mut width = 0;
        let mut start = path.len();
        for (i, ch) in path.char_indices().rev() {
            let w = snake_user_libline::columns(ch);
            if width + w > cols.saturating_sub(14) {
                break;
            }
            start = i;
            width += w;
        }
        let path = &path.as_bytes()[start..];
        say(b"\x1b[0m\x1b[?25h\x1b[96m");
        say(b"snakeos:");
        say(b"\x1b[94m");
        say(path);
        say(b"\x1b[0m$ ");
        Self {
            cols,
            prompt: 10 + width,
            cursor: 0,
            len: 0,
        }
    }
    fn paint(&mut self, line: &Line, pos: usize) {
        let n = line.visual(self.prompt, self.cols, line.bytes().len());
        let pos = line.visual(self.prompt, self.cols, pos);
        let row = |p| (self.prompt + p) / self.cols;
        say(b"\r");
        motion(row(self.cursor), b'A');
        motion(self.prompt, b'C');
        say(line.bytes());
        let end = n.max(self.len);
        if n < end {
            say(&[b' '; LIMIT][..end - n])
        }
        // Materialize a pending wrap even when the cursor is exactly at EOL.
        if (self.prompt + end).is_multiple_of(self.cols) {
            say(b" ")
        }
        say(b"\r");
        motion(row(end) - row(pos), b'A');
        motion((self.prompt + pos) % self.cols, b'C');
        self.cursor = pos;
        self.len = n;
    }
}
pub(super) fn read_line(sh: &mut Shell) -> Option<Line> {
    let mut e = Editor::new(&sh.history);
    let mut d = Display::start(sh);
    loop {
        if sh.jobs.iter().any(Option::is_some) {
            super::jobs::refresh(sh).ok()?;
            let mut input = [PollFd {
                fd: 0,
                events: POLLIN | POLLCHILD,
                revents: 0,
            }];
            snake_user_libc::poll(&mut input, -1).ok()?;
            if input[0].revents & POLLIN == 0 {
                continue;
            }
        }
        let mut b = [0];
        if read(0, &mut b) != Ok(1) {
            return None;
        }
        let action = e.feed(b[0], &sh.history);
        match action {
            Event::Cancel if e.line.bytes().is_empty() => continue,
            Event::Ignore => continue,
            Event::Accept | Event::Cancel | Event::Eof => {
                d.paint(&e.line, e.line.bytes().len());
                say(b"\x1b[?25l");
                if action == Event::Cancel {
                    say(b"^C");
                    e.line = Line::EMPTY
                }
                say(b"\n");
                return (action != Event::Eof).then_some(e.line);
            }
            Event::Clear => {
                say(b"\x1b[2J\x1b[H");
                d = Display::start(sh)
            }
            Event::Complete(list) => {
                if complete(sh, &mut e.line, list) {
                    say(b"\n");
                    d = Display::start(sh)
                }
            }
            Event::Append(byte)
                if e.line.bytes().is_ascii() && !(d.prompt + e.line.pos).is_multiple_of(d.cols) =>
            {
                say(&[byte]);
                d.cursor += 1;
                d.len += 1;
                continue;
            }
            Event::Append(_) | Event::Edit => {}
        }
        d.paint(&e.line, e.line.pos);
    }
}

// Stream directory batches and retain only the longest common prefix.
fn complete(sh: &Shell, line: &mut Line, list: bool) -> bool {
    let original = *line;
    let before = &original.bytes()[..line.pos];
    let start = before
        .iter()
        .rposition(|b| b" \t|&;<>".contains(b))
        .map_or(0, |i| i + 1);
    let token = &before[start..];
    let split = token.iter().rposition(|&b| b == b'/').map_or(0, |i| i + 1);
    let prefix = &token[split..];
    let cmd = split == 0
        && before[..start]
            .iter()
            .rev()
            .find(|&&b| b != b' ')
            .is_none_or(|b| b"|&;".contains(b));
    let mut matches = snake_sh::completion::Matches::new(prefix);
    let mut listed = false;
    let mut add = |name: &[u8], dir: bool| {
        if matches.add(name, dir) && list {
            if !listed {
                say(b"\n");
                listed = true;
            }
            say(name);
            say(if dir { b"/  " } else { b"  " });
        }
    };
    if cmd {
        for name in BUILTINS {
            add(name, false)
        }
    }
    let dirs = super::utils::search_dirs(&sh.env)
        .filter(|_| cmd)
        .chain((!cmd).then_some(&token[..split]));
    for dir in dirs {
        let Ok(base) = sh.cwd.resolve(dir) else {
            continue;
        };
        let mut entries = [Dirent::empty(); 4];
        let mut index = 0;
        while let Ok(n) = readdir(base.bytes(), index, &mut entries) {
            if n == 0 {
                break;
            }
            for item in &entries[..n] {
                let name = item.name();
                if cmd {
                    if let Some(stem) = name.strip_suffix(b".ELF") {
                        let mut lower = [0; LIMIT];
                        lower[..stem.len()].copy_from_slice(stem);
                        lower[..stem.len()].make_ascii_lowercase();
                        add(&lower[..stem.len()], false)
                    }
                } else {
                    add(name, item.kind == FT_DIR)
                }
            }
            index += n as u64;
        }
    }
    if !list {
        matches.apply(line);
    }
    listed
}
