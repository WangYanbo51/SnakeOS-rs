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
pub(super) fn read_line(sh: &Shell) -> Option<Line> {
    let mut e = Editor::new(&sh.history);
    let mut d = Display::start(sh);
    loop {
        let mut b = [0];
        if read(0, &mut b) != Ok(1) {
            return None;
        }
        let action = e.feed(b[0], &sh.history);
        match action {
            // Ctrl+C is mirrored through stdin after the foreground watcher
            // interrupts a program. Do not print a second empty prompt.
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
            Event::Edit => {
                if e.line.bytes().is_ascii()
                    && (b[0].is_ascii_graphic() || b[0] == b' ')
                    && d.cursor == d.len
                    && e.line.pos == d.len + 1
                    && !(d.prompt + e.line.pos).is_multiple_of(d.cols)
                {
                    say(&b);
                    d.cursor += 1;
                    d.len += 1;
                    continue;
                }
            }
        }
        d.paint(&e.line, e.line.pos);
    }
}

// Stream directory batches and retain only the longest common prefix.
fn complete(sh: &Shell, line: &mut Line, list: bool) -> bool {
    let before = &line.bytes()[..line.pos];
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
    let mut common = [0; LIMIT];
    let (mut len, mut count, mut directory) = (0, 0, false);
    let mut add = |name: &[u8], dir: bool| {
        if !name.starts_with(prefix)
            || name.len() > LIMIT
            || !core::str::from_utf8(name).is_ok_and(|s| {
                s.chars()
                    .all(|c| !c.is_control() && !c.is_whitespace() && !"'\"\\|;&<>".contains(c))
            })
        {
            return;
        }
        if list {
            if count == 0 {
                say(b"\n")
            }
            say(name);
            say(if dir { b"/  " } else { b"  " });
        }
        if count == 0 {
            len = name.len();
            common[..len].copy_from_slice(name);
            directory = dir;
        } else {
            len = common[..len]
                .iter()
                .zip(name)
                .take_while(|(a, b)| a == b)
                .count()
        }
        count += 1;
    };
    if cmd {
        for name in BUILTINS {
            add(name, false)
        }
    }
    if let Ok(base) = sh.cwd.resolve(if cmd { b"/BIN" } else { &token[..split] }) {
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
    if count > 0 && !list {
        // A shared byte prefix can end inside a multibyte scalar.
        if let Err(e) = core::str::from_utf8(&common[..len]) {
            len = e.valid_up_to()
        }
        if len < prefix.len() || len - prefix.len() > LIMIT - line.bytes().len() {
            return false;
        }
        line.insert(&common[prefix.len()..len]);
        if count == 1 && line.pos == line.bytes().len() {
            line.insert(if directory { b"/" } else { b" " })
        }
    }
    list && count != 0
}
