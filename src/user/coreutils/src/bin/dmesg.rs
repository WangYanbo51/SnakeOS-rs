//! Read the kernel log without draining other readers.
#![no_std]
#![no_main]

use snake_coreutils::send;
use snake_user_libc::{errno::*, types::*, *};

snake_coreutils::tool!(|_, args, _| run(args));

fn run(mut args: &[&[u8]]) -> Result<(), Errno> {
    let mut follow = false;
    let mut level = None;
    while !args.is_empty() {
        match args {
            [b"-w", rest @ ..] if !follow => {
                follow = true;
                args = rest
            }
            [b"-l", tag, rest @ ..]
                if level.is_none() && matches!(*tag, b"info" | b"warn" | b"error") =>
            {
                level = Some(tag[0]);
                args = rest;
            }
            _ => {
                send(2, b"usage: dmesg [-w] [-l info|warn|error]\n")?;
                return Err(EINVAL);
            }
        }
    }
    let fd = open(b"/dev/kmsg", if follow { O_NONBLOCK } else { O_RDONLY })?;
    let mut events = [PollFd {
        fd,
        events: POLLIN,
        revents: 0,
    }];
    let mut buf = [0; 512];
    let mut start = true;
    let mut show = level.is_none();
    loop {
        let n = match read(fd, &mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(EAGAIN) if follow => {
                poll(&mut events, -1)?;
                continue;
            }
            Err(EIO) => {
                send(2, b"dmesg: records overwritten, resuming\n")?;
                if !start && show {
                    send(1, b"\n")?
                }
                start = true;
                continue;
            }
            Err(e) => return Err(e),
        };
        // Each of the three wire tags has a unique initial. Preserve the
        // decision across short reads without buffering arbitrarily long lines.
        if level.is_none() {
            send(1, &buf[..n])?;
            start = buf[n - 1] == b'\n';
            continue;
        }
        for part in buf[..n].split_inclusive(|&b| b == b'\n') {
            if start {
                show = Some(part[0]) == level;
            }
            if show {
                send(1, part)?
            }
            start = part.ends_with(b"\n");
        }
    }
}
