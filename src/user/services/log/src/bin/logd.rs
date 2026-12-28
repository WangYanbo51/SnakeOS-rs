#![no_std]
#![no_main]
use snake_log::{APPEND, LOG, RESULT};
use snake_user_libc::{errno::*, types::*, *};
use snake_user_libipc::{receive, send, LIMIT};

snake_coreutils::tool!(|_, _, _| serve());

fn append(data: &[u8]) -> Result<(), Errno> {
    let line = core::str::from_utf8(data).map_err(|_| EINVAL)?;
    if line.is_empty() || line.chars().any(char::is_control) {
        return Err(EINVAL);
    }
    let mut bytes = [0; LIMIT + 1];
    bytes[..data.len()].copy_from_slice(data);
    bytes[data.len()] = b'\n';
    let fd = open(LOG, O_WRONLY | O_CREATE | O_APPEND)?;
    let result = flock(fd, LOCK_EX)
        .and_then(|_| snake_coreutils::send(fd, &bytes[..=data.len()]))
        .and_then(|_| fsync(fd));
    result.and(close(fd))
}

fn serve() -> Result<(), Errno> {
    if fstat(0)?.kind != FT_PIPE || fstat(1)?.kind != FT_PIPE {
        return Err(EINVAL);
    }
    let mut buf = [0; LIMIT];
    while let Some(msg) = receive(0, &mut buf)? {
        let result = if msg.op == APPEND {
            append(msg.data)
        } else {
            Err(EINVAL)
        };
        send(1, RESULT, msg.id, &result.err().unwrap_or(0).to_le_bytes())?;
    }
    Ok(())
}
