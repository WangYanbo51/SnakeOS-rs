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
    print(b"Type a line, then press Enter: ");
    let mut byte = [0];
    let mut enter = None;
    loop {
        assert_eq!(read(0, &mut byte), Ok(1));
        print(&byte);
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
        if byte[0] == b'\n' {
            break;
        }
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
