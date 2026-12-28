//! Interactive demo. Read translated stdin and consume the raw events separately.
#![no_std]
#![no_main]

use snake_user_libc::{errno, exit, open, read, read_event, types::*, write};

snake_user_libc::entry!(main);

fn print(bytes: &[u8]) {
    assert_eq!(write(1, bytes), Ok(bytes.len()));
}

extern "C" fn main(_: *const u8) -> ! {
    let raw = open(b"/dev/input", O_RDONLY | O_NONBLOCK).unwrap();
    snake_user_libc::set_tty_mode(0, TTY_ICANON | TTY_ECHO).unwrap();
    print(b"Type a line, then press Enter: ");
    let mut line = [0; 256];
    // Poll both streams so a long line cannot fill the raw queue before
    // the canonical read becomes ready.
    let mut events = [0, raw].map(|fd| PollFd {
        fd,
        events: POLLIN,
        revents: 0,
    });
    let mut enter = None;
    loop {
        snake_user_libc::poll(&mut events, -1).unwrap();
        loop {
            match read_event(raw) {
                Ok(event) => {
                    if event.kind == EV_KEY && event.code == KEY_ENTER && event.value == 1 {
                        enter = Some(event.source);
                    }
                }
                Err(errno::EAGAIN) => break,
                _ => exit(2),
            }
        }
        if events[0].revents & POLLIN != 0 {
            break;
        }
    }
    let n = read(0, &mut line).unwrap();
    snake_user_libc::set_tty_mode(0, 0).unwrap();
    if n == 0 {
        print(b"EOF\n");
        exit(0);
    }
    print(b"line: ");
    print(&line[..n]);
    if line[n - 1] != b'\n' {
        print(b"\n");
        exit(0);
    }
    match enter {
        Some(SRC_USB) => print(b"Enter from USB\n"),
        Some(SRC_PS2) => print(b"Enter from PS/2\n"),
        _ => exit(3),
    }
    print(b"console and raw input ok\n");
    exit(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    exit(101)
}
