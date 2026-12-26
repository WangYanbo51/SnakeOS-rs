//! A stream can end a write in the middle of a scalar. Retain only its prefix.
#[derive(Default)]
pub struct Utf8 {
    buf: [u8; 4],
    len: usize,
}
impl Utf8 {
    pub const fn new() -> Self {
        Self {
            buf: [0; 4],
            len: 0,
        }
    }
    pub fn feed(&mut self, b: u8, mut emit: impl FnMut(char)) {
        if self.len == 0 && b.is_ascii() {
            emit(char::from(b));
            return;
        }
        self.buf[self.len] = b;
        self.len += 1;
        loop {
            match core::str::from_utf8(&self.buf[..self.len]) {
                Ok(s) => {
                    for c in s.chars() {
                        emit(c)
                    }
                    self.len = 0;
                    return;
                }
                Err(e) => {
                    let Some(skip) = e.error_len() else { return };
                    emit(char::REPLACEMENT_CHARACTER);
                    self.buf.copy_within(skip..self.len, 0);
                    self.len -= skip;
                }
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn split_and_recover() {
        let mut d = Utf8::new();
        let mut out = [' '; 10];
        let mut n = 0;
        for &b in b"A\xe4\xb8\xad\xf0\x9f\x90\x8d\xe4\xb8B\xff\xc0\x80\n" {
            d.feed(b, |c| {
                out[n] = c;
                n += 1
            });
        }
        assert_eq!(&out[..n], &['A', '中', '🐍', '�', 'B', '�', '�', '�', '\n']);
    }
}
