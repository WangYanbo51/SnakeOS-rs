//! Framed pipe streams and atomic channel packets. Use the matching API for each transport.
//! Wire order: "SI", version, opcode, id (u32 LE), length (u32 LE), payload.
#![no_std]
use snake_user_libc::{
    errno::{E2BIG, EINVAL, EIO, EPIPE},
    read, write, Errno,
};

pub const LIMIT: usize = snake_user_libc::layout::CHANNEL_MESSAGE_MAX;
pub const PACKET_LIMIT: usize = LIMIT - HEADER;
pub use snake_user_libc::{channel, recv_fd, send_fd, shm_create};
const HEADER: usize = 12;

fn header(op: u8, id: u32, n: usize) -> Result<[u8; HEADER], Errno> {
    if n > LIMIT {
        return Err(E2BIG);
    }
    let mut h = [0; HEADER];
    h[..3].copy_from_slice(b"SI\x01");
    h[3] = op;
    h[4..8].copy_from_slice(&id.to_le_bytes());
    h[8..].copy_from_slice(&(n as u32).to_le_bytes());
    Ok(h)
}

fn send_all(fd: i32, mut data: &[u8]) -> Result<(), Errno> {
    while !data.is_empty() {
        let n = write(fd, data)?;
        if n == 0 {
            return Err(EIO);
        }
        data = &data[n..];
    }
    Ok(())
}

pub fn send(fd: i32, op: u8, id: u32, data: &[u8]) -> Result<(), Errno> {
    send_all(fd, &header(op, id, data.len())?)?;
    send_all(fd, data)
}

pub struct Message<'a> {
    pub op: u8,
    pub id: u32,
    pub data: &'a [u8],
}

/// One logical packet per channel record. Never split the header and payload.
pub fn send_packet(fd: i32, op: u8, id: u32, data: &[u8]) -> Result<(), Errno> {
    if data.len() > PACKET_LIMIT {
        return Err(E2BIG);
    }
    let mut buf = [0; LIMIT];
    let n = HEADER + data.len();
    buf[..HEADER].copy_from_slice(&header(op, id, data.len())?);
    buf[HEADER..n].copy_from_slice(data);
    if write(fd, &buf[..n])? == n {
        Ok(())
    } else {
        Err(EIO)
    }
}

pub fn receive_packet(fd: i32, buf: &mut [u8; LIMIT]) -> Result<Option<Message<'_>>, Errno> {
    let n = read(fd, buf)?;
    if n == 0 {
        return Ok(None);
    }
    parse_packet(&buf[..n]).map(Some)
}

fn parse_packet(buf: &[u8]) -> Result<Message<'_>, Errno> {
    let h = buf.first_chunk::<HEADER>().ok_or(EINVAL)?;
    let (op, id, len) = fields(h)?;
    let data = &buf[HEADER..];
    if data.len() != len {
        return Err(EINVAL);
    }
    Ok(Message { op, id, data })
}

fn fields(h: &[u8; HEADER]) -> Result<(u8, u32, usize), Errno> {
    if &h[..3] != b"SI\x01" {
        return Err(EINVAL);
    }
    let id = u32::from_le_bytes(h[4..8].try_into().unwrap());
    let len = u32::from_le_bytes(h[8..].try_into().unwrap()) as usize;
    Ok((h[3], id, len))
}

/// Only EOF between messages is clean. Close the stream on any decoding error.
pub fn receive(fd: i32, buf: &mut [u8; LIMIT]) -> Result<Option<Message<'_>>, Errno> {
    decode(buf, |dst| read(fd, dst))
}

fn decode(
    buf: &mut [u8; LIMIT],
    mut input: impl FnMut(&mut [u8]) -> Result<usize, Errno>,
) -> Result<Option<Message<'_>>, Errno> {
    let mut h = [0; HEADER];
    let mut used = 0;
    while used < HEADER {
        let n = input(&mut h[used..])?;
        if n == 0 {
            return if used == 0 { Ok(None) } else { Err(EPIPE) };
        }
        used += n;
    }
    let (op, id, len) = fields(&h)?;
    let data = buf.get_mut(..len).ok_or(E2BIG)?;
    let mut used = 0;
    while used < len {
        let n = input(&mut data[used..])?;
        if n == 0 {
            return Err(EPIPE);
        }
        used += n;
    }
    Ok(Some(Message { op, id, data }))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(bytes: &[u8]) -> Result<bool, Errno> {
        let mut it = bytes.iter();
        let mut buf = [0; LIMIT];
        let msg = decode(&mut buf, |dst| match it.next() {
            Some(&b) => {
                dst[0] = b;
                Ok(1)
            }
            None => Ok(0),
        })?;
        Ok(msg.is_some_and(|m| m.id == 42 && m.op == 1 && m.data == b"ok"))
    }
    #[test]
    fn fragmented_and_truncated() {
        let mut bytes = [0; HEADER + 2];
        bytes[..HEADER].copy_from_slice(&header(1, 42, 2).unwrap());
        bytes[HEADER..].copy_from_slice(b"ok");
        assert_eq!(parse_packet(&bytes).unwrap().data, b"ok");
        assert!(parse_packet(&bytes[..HEADER + 1]).is_err());
        assert!(parse_packet(&bytes[..HEADER - 1]).is_err());
        assert_eq!(parse(&[]), Ok(false));
        assert_eq!(parse(&bytes), Ok(true));
        for i in 1..bytes.len() {
            assert_eq!(parse(&bytes[..i]), Err(EPIPE))
        }
        bytes[10] = 1;
        assert_eq!(parse(&bytes), Err(E2BIG));
        bytes[2] = 2;
        assert_eq!(parse(&bytes), Err(EINVAL));
    }
}
