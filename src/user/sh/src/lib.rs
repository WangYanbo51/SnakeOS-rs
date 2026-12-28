//! Validate the complete command list before starting any process.
#![no_std]
pub mod completion;
use snake_user_libc::{
    errno::{E2BIG, EINVAL},
    layout::MAX_ARGS,
    Errno,
};
use snake_user_libline::LIMIT;
#[derive(Clone, Copy, PartialEq, Debug, Eq)]
pub enum Token {
    Word(usize, usize),
    Read,
    Write,
    Append,
    Pipe,
    Background,
    And,
    Or,
    End,
}
use Token::*;
pub struct Script {
    bytes: [u8; LIMIT],
    expanded: [u8; LIMIT],
    vars: [u8; LIMIT],
    ready: bool,
    tokens: [Token; LIMIT + 1],
    len: usize,
}
impl Script {
    pub fn tokens(&self) -> &[Token] {
        &self.tokens[..self.len]
    }
    pub fn word(&self, t: Token) -> &[u8] {
        let Word(a, b) = t else { unreachable!() };
        if self.ready {
            &self.expanded[a..b]
        } else {
            &self.bytes[a..b]
        }
    }
    /// Expand just before each pipeline. Expanded bytes never become operators.
    pub fn expand(
        &mut self,
        start: usize,
        end: usize,
        env: &snake_user_libc::Environment,
    ) -> Result<(), Errno> {
        let mut used = 0;
        for t in &mut self.tokens[start..end] {
            let Word(mut i, last) = *t else { continue };
            let first = used;
            while i < last {
                let n = self.vars[i] as usize;
                let value = if n == 0 {
                    &self.bytes[i..i + 1]
                } else {
                    env.get(&self.bytes[i + 1..i + 1 + n]).unwrap_or_default()
                };
                self.expanded
                    .get_mut(used..used + value.len())
                    .ok_or(E2BIG)?
                    .copy_from_slice(value);
                i += n + 1;
                used += value.len();
            }
            *t = Word(first, used);
        }
        self.ready = true;
        Ok(())
    }
    pub fn parse(line: &[u8]) -> Result<Self, Errno> {
        if line.len() > LIMIT {
            return Err(E2BIG);
        }
        let mut s = Self {
            bytes: [0; LIMIT],
            expanded: [0; LIMIT],
            vars: [0; LIMIT],
            ready: false,
            tokens: [End; LIMIT + 1],
            len: 0,
        };
        let mut used = 0;
        let mut i = 0;
        while i < line.len() {
            let b = line[i];
            i += 1;
            let next = line.get(i).copied();
            let token = match b {
                b' ' | b'\t' => continue,
                b';' => End,
                b'|' if next == Some(b'|') => {
                    i += 1;
                    Or
                }
                b'|' => Pipe,
                b'&' if next == Some(b'&') => {
                    i += 1;
                    And
                }
                b'&' => Background,
                b'<' => Read,
                b'>' if next == Some(b'>') => {
                    i += 1;
                    Append
                }
                b'>' => Write,
                _ => {
                    i -= 1;
                    let start = used;
                    let mut quote = 0;
                    while i < line.len() {
                        let mut ch = line[i];
                        if quote == 0 && b" \t;|&<>".contains(&ch) {
                            break;
                        }
                        i += 1;
                        if quote == 0 && matches!(ch, b'\'' | b'"') {
                            quote = ch;
                            continue;
                        }
                        if quote != 0 && ch == quote {
                            quote = 0;
                            continue;
                        }
                        if ch == b'$' && quote != b'\'' {
                            let name = &line[i..];
                            if name
                                .first()
                                .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
                            {
                                s.vars[used] = name
                                    .iter()
                                    .take_while(|&&b| b.is_ascii_alphanumeric() || b == b'_')
                                    .count() as u8;
                            }
                        }
                        if ch == b'\\' && quote != b'\'' {
                            let escaped = *line.get(i).ok_or(EINVAL)?;
                            if quote == 0 || b"\\\"$\x60".contains(&escaped) {
                                ch = escaped;
                                i += 1;
                            }
                        }
                        s.bytes[used] = ch;
                        used += 1;
                    }
                    if quote != 0 {
                        return Err(EINVAL);
                    }
                    Word(start, used)
                }
            };
            s.tokens[s.len] = token;
            s.len += 1;
        }
        if s.len > 0 && !matches!(s.tokens[s.len - 1], End | Background) {
            s.len += 1
        }
        let (mut argc, mut stages, mut target) = (0, 1, false);
        for &t in s.tokens() {
            if target {
                if !matches!(t,Word(a,b) if a!=b) {
                    return Err(EINVAL);
                }
                target = false;
                continue;
            }
            match t {
                Read | Write | Append => target = true,
                Word(..) => {
                    argc += 1;
                    if argc >= MAX_ARGS {
                        return Err(E2BIG);
                    }
                }
                _ => {
                    if argc == 0 {
                        return Err(EINVAL);
                    }
                    argc = 0;
                    stages = if t == Pipe { stages + 1 } else { 1 };
                    if stages > 8 {
                        return Err(E2BIG);
                    }
                }
            }
        }
        Ok(s)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn background_separator() {
        let s = Script::parse(b"echo '&' | cat & sleep 100 &").unwrap();
        assert_eq!(
            s.tokens()
                .iter()
                .filter(|t| **t == Token::Background)
                .count(),
            2
        );
        assert_eq!(s.tokens().last(), Some(&Token::Background));
    }
    #[test]
    fn variables_are_data() {
        let mut e = snake_user_libc::Environment::EMPTY;
        e.set(b"A", b"x | y").unwrap();
        let mut s = Script::parse(br#"echo '$A' "$A" \$A $A/$A"#).unwrap();
        s.expand(0, 5, &e).unwrap();
        for (i, v) in [b"echo".as_slice(), b"$A", b"x | y", b"$A", b"x | y/x | y"]
            .iter()
            .enumerate()
        {
            assert_eq!(s.word(s.tokens()[i]), *v);
        }
        assert_eq!(e.set(b"A", &[0x41; 4096]), Err(E2BIG));
        assert_eq!(e.get(b"A"), Some(b"x | y".as_slice()));
        e.unset(b"A").unwrap();
        assert_eq!(e.get(b"A"), None);
    }
    #[test]
    fn quoted() {
        let s = Script::parse(br#"echo 'a|b' "c d"e '' x\ y>>log&&cat<log||pwd;"#).unwrap();
        let t = s.tokens();
        for (i, arg) in [b"echo".as_slice(), b"a|b", b"c de", b"", b"x y"]
            .iter()
            .enumerate()
        {
            assert_eq!(s.word(t[i]), *arg)
        }
        assert_eq!(t[5], Append);
        assert_eq!(t[7], And);
        assert_eq!(t[11], Or);
    }
    #[test]
    fn bounded_lists() {
        assert!(Script::parse(&[b'a'; LIMIT]).is_ok());
        assert!(Script::parse(&[b'a'; LIMIT + 1]).is_err());
        assert!(Script::parse(b"a b c d e f g h i j k l m n o p").is_err());
        assert!(Script::parse(b"echo ok;").is_ok());
        assert!(Script::parse(b"echo a\\;b|cat>one>two").is_ok());
    }
    #[test]
    fn malformed() {
        for l in [
            "echo ok; |",
            "cat >",
            "echo a &&",
            "echo x || | a",
            "&",
            "x & &",
            "a;;b",
            "'a",
            "a\\",
            "a|a|a|a|a|a|a|a|a",
        ] {
            assert!(Script::parse(l.as_bytes()).is_err(), "{l}")
        }
    }
}
