//! Streaming Tab completion. Preserve directory spelling and UTF-8 boundaries.
use snake_user_libline::{Line, LIMIT};

pub struct Matches<'a> {
    prefix: &'a [u8],
    common: [u8; LIMIT],
    len: usize,
    exact_case: Option<bool>,
    unique_dir: Option<bool>,
}

impl<'a> Matches<'a> {
    pub fn new(prefix: &'a [u8]) -> Self {
        Self {
            prefix,
            common: [0; LIMIT],
            len: 0,
            exact_case: None,
            unique_dir: None,
        }
    }

    /// Return every folded candidate for double Tab, but prefer matching case
    /// when computing the insertion for single Tab.
    pub fn add(&mut self, name: &[u8], directory: bool) -> bool {
        let Some(head) = name.get(..self.prefix.len()) else {
            return false;
        };
        if name.is_empty()
            || name.len() > LIMIT
            || !head.eq_ignore_ascii_case(self.prefix)
            || !core::str::from_utf8(name).is_ok_and(|s| {
                s.chars()
                    .all(|c| !c.is_control() && !c.is_whitespace() && !"'\"\\|;&<>".contains(c))
            })
        {
            return false;
        }
        let exact = head == self.prefix;
        if self.exact_case == Some(true) && !exact {
            return true;
        }
        if self.exact_case != Some(exact) {
            self.common[..name.len()].copy_from_slice(name);
            self.len = name.len();
            self.unique_dir = Some(directory);
            self.exact_case = Some(exact);
        } else {
            self.len = self.common[..self.len]
                .iter()
                .zip(name)
                .take_while(|(a, b)| a == b)
                .count();
            self.unique_dir = None;
        }
        true
    }

    pub fn apply(self, line: &mut Line) {
        let len = core::str::from_utf8(&self.common[..self.len])
            .map_or_else(|e| e.valid_up_to(), |s| s.len());
        let n = self.prefix.len();
        if len < n || len - n > LIMIT - line.bytes().len() {
            return;
        }
        line.replace_before_cursor(n, &self.common[..len]);
        if let Some(dir) = self.unique_dir {
            if line.pos == line.bytes().len() {
                line.insert(if dir { b"/" } else { b" " });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn complete(prefix: &str, names: &[&str]) -> Line {
        let mut line = Line::EMPTY;
        line.insert(prefix.as_bytes());
        let mut matches = Matches::new(prefix.as_bytes());
        for name in names {
            assert!(matches.add(name.as_bytes(), false));
        }
        matches.apply(&mut line);
        line
    }

    #[test]
    fn prefer_matching_case_in_any_order() {
        assert_eq!(complete("utf8", &["UTF8.TXT"]).text(), "UTF8.TXT ");
        for names in [["Test", "test"], ["test", "Test"]] {
            assert_eq!(complete("Te", &names).text(), "Test ");
            assert_eq!(complete("tE", &names).text(), "tE");
        }
        assert_eq!(complete("fO", &["FOO", "Foo", "foo"]).text(), "fO");
    }

    #[test]
    fn shared_prefix_stops_at_scalar_boundary() {
        assert_eq!(complete("a", &["A\u{4e00}", "A\u{4e01}"]).text(), "A");
        assert_eq!(complete("a", &["AB1", "AB2"]).text(), "AB");
        assert_eq!(complete("\u{e9}", &["\u{e9}A"]).text(), "\u{e9}A ");
    }

    #[test]
    fn directory_and_mid_line() {
        for tail in ["", " && pwd"] {
            let mut line = Line::EMPTY;
            line.insert(b"cd /bi");
            line.insert(tail.as_bytes());
            line.pos = 6;
            let mut m = Matches::new(b"bi");
            assert!(!m.add(b"bi;exit", false));
            assert!(m.add(b"BIN", true));
            m.apply(&mut line);
            assert_eq!(
                line.text(),
                if tail.is_empty() {
                    "cd /BIN/"
                } else {
                    "cd /BIN && pwd"
                }
            );
        }
    }

    #[test]
    fn overflow_preserves_original_spelling() {
        let mut line = Line::EMPTY;
        line.insert(&[b'a'; LIMIT]);
        let mut m = Matches::new(b"a");
        m.add(b"AB", false);
        m.apply(&mut line);
        assert_eq!(line.bytes(), &[b'a'; LIMIT]);
    }
}
