//! A software-rendered dusk landscape. Run "gfxtest check" for ABI probes.
#![no_std]
#![no_main]

use snake_user_libc::{errno::*, types::*, *};
use snake_user_libgfx::{Canvas, Display, Input, Pointer, Rect, Surface};
snake_user_libc::entry!(main);

fn mix(a: u32, b: u32, t: u32, n: u32) -> u32 {
    let channel = |s: u32| ((((a >> s) & 255) * (n - t) + ((b >> s) & 255) * t) / n) << s;
    channel(16) | channel(8) | channel(0)
}

fn pine(c: &mut Canvas, x: i32, y: i32, h: i32, color: u32) {
    c.fill_rect(x - 1, y - h, 3, h as u32, color);
    for i in 0..h * 9 / 10 {
        let r = i / 6 + (i % (h / 6)) / 2;
        c.fill_rect(x - r, y - h + i, (2 * r + 1) as u32, 1, color);
    }
}

fn dusk(c: &mut Canvas) {
    let mut state = 112358u32;
    let mut rand = || {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        state >> 16
    };
    c.clear(0x101834);
    for y in 0..245 {
        let color = if y < 154 {
            mix(0x101834, 0x965890, y, 154)
        } else {
            mix(0x965890, 0xff9966, y - 154, 90)
        };
        c.fill_rect(0, y as i32, 640, 1, color)
    }
    for _ in 0..177 {
        let x = (rand() % 640) as i32;
        let y = (rand() % 140) as i32;
        c.pixel(x, y, 0xffe6cd);
        if rand() % 15 == 0 {
            c.line(x - 1, y, x + 1, y, 0xffddc2);
            c.line(x, y - 2, x, y + 2, 0xffddc2);
        }
    }
    // Setting sun, with widening gaps near the horizon.
    for dy in -66i32..=66 {
        let mut r = 0;
        while (r + 1) * (r + 1) + dy * dy <= 66 * 66 {
            r += 1
        }
        if dy > 8 && dy % 9 < dy / 14 {
            continue;
        }
        c.fill_rect(
            389 - r,
            151 + dy,
            (2 * r + 1) as u32,
            1,
            mix(0xfff1ae, 0xff7659, (dy + 66) as u32, 132),
        );
    }
    let ranges = [
        [
            135, 166, 128, 168, 193, 159, 196, 213, 191, 184, 125, 176, 134,
        ],
        [
            190, 154, 180, 211, 198, 221, 208, 228, 220, 196, 182, 157, 181,
        ],
        [
            159, 196, 205, 217, 231, 228, 236, 243, 232, 224, 212, 195, 162,
        ],
    ];
    for (layer, range) in ranges.iter().enumerate() {
        for x in 0..640 {
            let i = x / 55;
            let y = (range[i] * (55 - x % 55) + range[i + 1] * (x % 55)) / 55 + rand() as usize % 4;
            c.line(
                x as i32,
                y as i32,
                x as i32,
                244,
                [0x89507b, 0x503966, 0x24274a][layer],
            );
        }
    }
    for y in 245..400 {
        c.fill_rect(0, y, 640, 1, mix(0xe87683, 0x133558, (y - 245) as u32, 154));
        for _ in 0..10 {
            let x = (rand() % 645) as i32;
            let color = if (x - 389).abs() < 55 {
                0xffc37d
            } else {
                0x634679
            };
            c.fill_rect(x, y, rand() % 29 + 2, 1, color);
        }
        let x = 389 + (rand() % 37) as i32 - 18;
        if y % 4 != 0 {
            c.fill_rect(x - 17, y, rand() % 40 + 10, 1, 0xffca88);
        }
    }
    for side in [0, 1] {
        for i in 0..254 {
            let x = if side == 0 { i } else { 639 - i };
            let y = 268 - i / 9 + side * 12;
            c.line(x, y, x, 319 - i / 5 + side * 12, 0x17213f);
            if rand() % 6 == 0 {
                pine(
                    c,
                    x,
                    y + 4,
                    12 + (rand() as i32 % 30) * (255 - i) / 140,
                    0x17213f,
                )
            }
        }
    }
    for x in 0i32..640 {
        let y = 396 - ((x - 360).abs() * (x - 360).abs()) / 1200;
        c.line(x, y, x, 399, 0x0b132b);
    }
    for (x, y, h) in [
        (0, 363, 156),
        (47, 345, 233),
        (105, 368, 153),
        (151, 378, 107),
        (584, 374, 177),
        (630, 354, 223),
        (534, 390, 115),
    ] {
        pine(c, x, y, h, 0x0b132b);
    }
    // Tiny sailboat and its reflection.
    c.fill_rect(293, 255, 2, 48, 0x191d3a);
    for i in 0..38 {
        c.line(291, 258 + i, 291 - i * 2 / 3, 258 + i, 0xffebbe);
    }
    for i in 0..26 {
        c.line(297, 270 + i, 297 + i * 2 / 3, 270 + i, 0xe78779);
    }
    for i in 0..7 {
        c.fill_rect(263 + i, 300 + i, (59 - 2 * i) as u32, 1, 0x191d3a);
    }
    for i in 0..6 {
        c.fill_rect(271 + i * 3, 310 + i * 3, (41 - i * 5) as u32, 1, 0x494064);
    }
}

fn probes() {
    let path = b"/dev/fb0";
    let ro = open(path, O_RDONLY).unwrap();
    assert_eq!(fb_acquire(ro), Err(EBADF));
    let info = fb_info(ro).unwrap();
    assert_eq!(info.format, FB_XRGB8888);
    assert_eq!(fb_info(1), Err(ENOTTY));
    assert_eq!(fb_info(-1), Err(EBADF));
    close(ro).unwrap();
    let fd = open(path, O_RDWR).unwrap();
    let other = open(path, O_WRONLY).unwrap();
    assert_eq!(fb_present(fd, 0, 0, 1, 1, 1, &[0]), Err(EPERM));
    assert_eq!(read(fd, &mut [0]), Err(EBADF));
    assert_eq!(write(fd, b"x"), Err(EBADF));
    fb_acquire(fd).unwrap();
    assert_eq!(fb_acquire(other), Err(EBUSY));
    assert_eq!(fb_present(fd, info.width, 0, 1, 1, 1, &[0]), Err(EINVAL));
    let raw_fd = open(b"/dev/input", O_RDONLY | O_NONBLOCK).unwrap();
    assert_eq!(input_grab(1), Err(ENOTTY));
    input_grab(raw_fd).unwrap();
    dup2(raw_fd, 18).unwrap();
    input_grab(18).unwrap();
    let pid = fork().unwrap();
    if pid == 0 {
        assert_eq!(input_grab(raw_fd), Err(EBUSY));
        assert_eq!(read_event(18), Err(EAGAIN));
        let mut fds = [PollFd {
            fd: 18,
            events: POLLIN,
            revents: 0,
        }];
        assert_eq!(poll(&mut fds, 0), Ok(0));
        assert_eq!(fb_acquire(fd), Err(EBUSY));
        assert_eq!(fb_present(fd, 0, 0, 1, 1, 1, &[0]), Err(EPERM));
        exit(0)
    }
    let mut raw = 0;
    wait(pid, Some(&mut raw)).unwrap();
    assert_eq!(raw, status::exited(0));
    close(raw_fd).unwrap();
    assert!(matches!(Input::open(), Err(EBUSY)));
    dup2(1, 18).unwrap();
    close(18).unwrap();
    drop(Input::open().unwrap());
    dup2(fd, 19).unwrap();
    close(fd).unwrap();
    fb_present(19, 0, 0, 1, 1, 1, &[0]).unwrap();
    dup2(1, 19).unwrap();
    close(19).unwrap();
    fb_acquire(other).unwrap();
    close(other).unwrap();

    // Synchronize on acquisition before killing. Both abnormal paths
    // must release the lease without running userspace destructors.
    for fault in [true, false] {
        let [r, w] = pipe(0).unwrap();
        let pid = fork().unwrap();
        if pid == 0 {
            close(r).unwrap();
            let _screen = Display::open().unwrap();
            let _input = Input::open().unwrap();
            write(w, b"x").unwrap();
            if fault {
                // SAFETY: intentional invalid instruction in the fixture child.
                unsafe { core::arch::asm!("ud2", options(noreturn, nostack)) }
            }
            sleep_ms(30000).unwrap();
            exit(101)
        }
        close(w).unwrap();
        assert_eq!(read(r, &mut [0]), Ok(1));
        close(r).unwrap();
        if !fault {
            kill(pid).unwrap();
        }
        wait(pid, Some(&mut raw)).unwrap();
        assert_eq!(
            raw,
            if fault {
                status::faulted(6)
            } else {
                status::killed()
            }
        );
        drop(Display::open().unwrap());
        drop(Input::open().unwrap());
    }
    write(1, b"gfx ownership ok\n").unwrap();
}

// Overlay a clipped crosshair without modifying the landscape underneath.
fn cursor(screen: &Display, scene: &Canvas<'_>, area: Rect, p: Pointer) -> Rect {
    let (x, y) = p.position();
    let left = x.saturating_sub(6);
    let top = y.saturating_sub(6);
    let w = (x + 7).min(area.width) - left;
    let h = (y + 7).min(area.height) - top;
    let mut buf = [0; 13 * 13];
    for row in 0..h {
        let i = ((top + row) * scene.width() + left) as usize;
        buf[(row * w) as usize..((row + 1) * w) as usize]
            .copy_from_slice(&scene.pixels()[i..i + w as usize]);
    }
    let mut tile = Canvas::new(w, h, &mut buf).unwrap();
    let cx = (x - left) as i32;
    let cy = (y - top) as i32;
    let color = if p.pressed(BTN_LEFT) {
        0xff4060
    } else {
        0x40ffe0
    };
    tile.fill_rect(cx - 6, cy - 1, 13, 3, 0x101834);
    tile.fill_rect(cx - 1, cy - 6, 3, 13, 0x101834);
    tile.fill_rect(cx - 5, cy, 11, 1, color);
    tile.fill_rect(cx, cy - 5, 1, 11, color);
    tile.fill_rect(cx - 1, cy - 1, 3, 3, color);
    screen.present(&tile, area.x + left, area.y + top).unwrap();
    Rect {
        x: left,
        y: top,
        width: w,
        height: h,
    }
}

fn interact(screen: &Display, scene: &Canvas<'_>, area: Rect, check: bool) {
    let input = Input::open().unwrap();
    let mut pointer = Pointer::new(area.width, area.height).unwrap();
    let mut old = cursor(screen, scene, area, pointer);
    write(1, b"gfx frame ready\n").unwrap();
    let mut ctrl = 0;
    loop {
        let Some(ev) = input.wait(-1).unwrap() else {
            continue;
        };
        let before = pointer;
        if ev.kind == EV_KEY {
            let mask = match ev.code {
                KEY_LEFT_CTRL => 1,
                KEY_RIGHT_CTRL => 2,
                _ => 0,
            };
            if ev.value == 0 {
                ctrl &= !mask;
                continue;
            }
            ctrl |= mask;
            match ev.code {
                KEY_ESC | KEY_ENTER => break,
                KEY_C if ctrl != 0 => break,
                KEY_LEFT => pointer.move_by(-12, 0),
                KEY_RIGHT => pointer.move_by(12, 0),
                KEY_UP => pointer.move_by(0, -12),
                KEY_DOWN => pointer.move_by(0, 12),
                _ => continue,
            }
        } else {
            pointer.update(ev);
        }
        if pointer == before {
            continue;
        }
        screen
            .present_region(scene, old, area.x + old.x, area.y + old.y)
            .unwrap();
        old = cursor(screen, scene, area, pointer);
        if check {
            let message: &[u8] = match ev.kind {
                EV_KEY if ev.source == SRC_USB => b"gfx key usb\n",
                EV_KEY => b"gfx key ps2\n",
                EV_BUTTON if ev.value == 0 => b"gfx button up\n",
                EV_BUTTON => b"gfx button down\n",
                _ if ev.source == SRC_USB => b"gfx move usb\n",
                _ => b"gfx move ps2\n",
            };
            write(1, message).unwrap();
        }
    }
}

extern "C" fn main(stack: *const u8) -> ! {
    // SAFETY: the kernel supplies argc followed by pointers to NUL-terminated arguments.
    let check = unsafe {
        let words = stack.cast::<u64>();
        words.read() == 2
            && core::ffi::CStr::from_ptr(words.add(2).read() as *const i8).to_bytes() == b"check"
    };
    if check {
        probes();
    }
    write(1, b"Graphics demo - press Enter to return\n").unwrap();
    let mut surface = Surface::new(640, 400).unwrap();
    let mut canvas = surface.canvas();
    dusk(&mut canvas);
    canvas.draw_text(238, 22, "SnakeOS", 3, 0x15132d);
    canvas.draw_text(236, 20, "SnakeOS", 3, 0xffedce);
    canvas.draw_text(
        280,
        76,
        "\u{4f60}\u{597d}\u{ff0c}\u{4e16}\u{754c}",
        1,
        0xffedce,
    );
    canvas.fill_rect(216, 362, 208, 28, 0x101834);
    canvas.fill_rect(221, 367, 50, 18, 0xffcb7d);
    canvas.draw_text(226, 368, "ENTER", 1, 0x101834);
    canvas.draw_text(282, 368, "Return to shell", 1, 0xffedce);
    let screen = Display::open().unwrap();
    let info = screen.info();
    let (x, y) = (
        info.width.saturating_sub(640) / 2,
        info.height.saturating_sub(400) / 2,
    );
    let visible = Rect {
        x: 0,
        y: 0,
        width: 640.min(info.width),
        height: 400.min(info.height),
    };
    screen.present_region(&canvas, visible, x, y).unwrap();
    if check && visible.width > 389 && visible.height > 152 {
        // SAFETY: the valid first row belongs to our private mapping. The
        // missing second row is accessed only through checked kernel copies.
        unsafe {
            let p = mmap(0, 8192, PROT_WRITE, MAP_ANONYMOUS | MAP_PRIVATE).unwrap();
            munmap(p + 4096, 4096).unwrap();
            let edge = p + 4092;
            (edge as *mut u32).write(0xff00ff);
            let rect = FbPresent {
                pixels: edge,
                x: x + 389,
                y: y + 151,
                width: 1,
                height: 2,
                stride: 1,
                reserved: 0,
            };
            let fd = screen.as_raw_fd();
            assert_eq!(ioctl_raw(fd, IOCTL_FB_GETINFO, 0), Err(EFAULT));
            assert_eq!(ioctl_raw(fd, IOCTL_FB_PRESENT, edge), Err(EFAULT));
            assert_eq!(
                ioctl_raw(fd, IOCTL_FB_PRESENT, core::ptr::from_ref(&rect) as u64),
                Err(EFAULT)
            );
            munmap(p, 4096).unwrap();
        }
    }
    // A small, strided update after the main frame.
    if visible.width >= 100 && visible.height >= 66 {
        canvas.fill_rect(88, 55, 9, 9, 0xffcb7d);
        canvas.line(92, 53, 92, 65, 0xffffff);
        canvas.line(86, 59, 98, 59, 0xffffff);
        screen
            .present_region(
                &canvas,
                Rect {
                    x: 86,
                    y: 53,
                    width: 13,
                    height: 13,
                },
                x + 86,
                y + 53,
            )
            .unwrap();
    }
    interact(&screen, &canvas, Rect { x, y, ..visible }, check);
    drop(screen);
    drop(surface);
    write(1, b"gfx console restored\n").unwrap();
    exit(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    let _ = write(2, b"gfxtest failed\n");
    exit(101)
}
