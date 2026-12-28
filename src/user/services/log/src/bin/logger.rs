#![no_std]
#![no_main]
use snake_log::{APPEND, RESULT, SERVER};
use snake_user_libc::{errno::*, types::*, *};
use snake_user_libipc::{receive, send, LIMIT};

snake_coreutils::tool!(|_, args, _| run(args));

fn exchange(tx: i32, rx: i32, lines: &[&[u8]]) -> Result<(), Errno> {
    let mut buf = [0; LIMIT];
    for (i, line) in lines.iter().enumerate() {
        let id = i as u32 + 1;
        send(tx, APPEND, id, line)?;
        let reply = receive(rx, &mut buf)?.ok_or(EPIPE)?;
        if reply.id != id || reply.op != RESULT {
            return Err(EIO);
        }
        let status = i32::from_le_bytes(reply.data.try_into().map_err(|_| EIO)?);
        if status != 0 {
            return Err(status);
        }
    }
    Ok(())
}

fn run(lines: &[&[u8]]) -> Result<(), Errno> {
    if lines.is_empty() {
        return Err(EINVAL);
    }
    // The client is short lived. Early setup errors return directly to exit().
    let [requests, tx] = pipe(O_CLOEXEC)?;
    let [rx, replies] = pipe(O_CLOEXEC)?;
    if requests < 3 {
        return Err(EBADF);
    }
    let pid = fork()?;
    if pid == 0 {
        // Only the duplicated endpoints survive exec. In particular, no
        // writer for our own input may remain open in the server.
        dup2(requests, 0)?;
        dup2(replies, 1)?;
        exec(SERVER, &[SERVER])?;
        exit(127)
    }
    close(requests)?;
    close(replies)?;
    let result = exchange(tx, rx, lines);
    // Closing tx signals clean EOF. Closing rx unblocks a failed peer.
    let _ = close(tx);
    let _ = close(rx);
    let mut status = 0;
    wait(pid, Some(&mut status))?;
    result?;
    if status != 0 {
        return Err(EIO);
    }
    Ok(())
}
