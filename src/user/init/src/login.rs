//! Authenticated Live init. The image selects this entry point, never argv.
#![no_std]
#![no_main]

mod supervisor;
use snake_user_libc::{
    close, fstat, open, read, set_tty_mode, sleep_ms, tty_flush_input, types::*, write,
};
use subtle::ConstantTimeEq;

snake_user_libc::entry!(main);

extern "C" fn main(_: *const u8) -> ! {
    supervisor::run(false, Some(authenticate))
}

// SNAKEAC1: two fixed salt/verifier pairs, root followed by guest.
fn accounts() -> Option<[u8; 104]> {
    let fd = open(b"/.accounts", O_RDONLY | O_CLOEXEC).ok()?;
    let mut data = [0; 104];
    let result = (|| {
        if fstat(fd).ok()?.size != data.len() as u64 {
            return None;
        }
        let mut rest = &mut data[..];
        while !rest.is_empty() {
            let n = read(fd, rest).ok()?;
            if n == 0 {
                return None;
            }
            rest = &mut rest[n..];
        }
        Some(())
    })();
    close(fd).ok()?;
    result?;
    if &data[..8] != b"SNAKEAC1"
        || data[8..24] == data[56..72]
        || data[8..]
            .as_chunks::<48>()
            .0
            .iter()
            .any(|r| r[..16] == [0; 16] || r[16..] == [0; 32])
    {
        return None;
    }
    Some(data)
}

// Invalid input poisons the entire line, including an overlong valid prefix.
fn line(buf: &mut [u8], echo: bool) -> Option<usize> {
    let mut len: usize = 0;
    let mut valid = true;
    loop {
        let mut byte = [0];
        if read(0, &mut byte).ok()? != 1 {
            return None;
        }
        match byte[0] {
            b'\r' | b'\n' => {
                write(1, b"\n").ok()?;
                return Some(if valid { len } else { 0 });
            }
            8 | 127 | 21 => {
                let target = if byte[0] == 21 {
                    0
                } else {
                    len.saturating_sub(1)
                };
                while len > target {
                    len -= 1;
                    if echo {
                        write(1, b"\x08 \x08").ok()?;
                    }
                }
            }
            32..=126 if len < buf.len() => {
                buf[len] = byte[0];
                len += 1;
                if echo {
                    write(1, &byte).ok()?;
                }
            }
            _ => valid = false,
        }
    }
}

fn authenticate() -> Option<u32> {
    let data = accounts()?;
    set_tty_mode(0, 0).ok()?;
    let mut delay = 1000;
    loop {
        tty_flush_input(0).ok()?;
        write(1, b"login: ").ok()?;
        let mut name = [0; 16];
        let n = line(&mut name, true)?;
        let (uid, record) = match &name[..n] {
            b"root" => (Some(UID_ROOT), &data[8..56]),
            b"guest" => (Some(UID_GUEST), &data[56..]),
            _ => (None, &data[56..]),
        };
        write(1, b"Password: ").ok()?;
        let mut password = [0; 64];
        let length = line(&mut password, false);
        let mut hash = [0; 32];
        if let Some(n) = length {
            pbkdf2::pbkdf2_hmac::<sha2::Sha256>(&password[..n], &record[..16], 600_000, &mut hash);
        }
        for byte in &mut password {
            // SAFETY: each byte is exclusively borrowed and valid for writing.
            unsafe { core::ptr::write_volatile(byte, 0) };
        }
        let n = length?;
        if bool::from(hash[..].ct_eq(&record[16..])) && n >= 15 && uid.is_some() {
            tty_flush_input(0).ok()?;
            return uid;
        }
        write(1, b"Login incorrect\n").ok()?;
        sleep_ms(delay).ok()?;
        delay = (delay * 2).min(8000);
    }
}
