import os
import sys
import tempfile
import time

from . import ROOT
from .keyboard import send_line
from .reports import parse_reports
import ppm2png


def screen_diff(a, b):
    """Count differing pixels between two PPMs of the same size."""
    wa, ha, ra = ppm2png.read_ppm(a)
    wb, hb, rb = ppm2png.read_ppm(b)
    assert (wa, ha) == (wb, hb)
    changed = 0
    for i in range(0, len(ra), 3):
        if ra[i:i + 3] != rb[i:i + 3]:
            changed += 1
    return wa, ha, changed


def check_tty_erase(mon, run_dir):
    """A serial echo alone cannot detect stale glyphs in the framebuffer."""
    with tempfile.TemporaryDirectory(dir=run_dir) as folder:
        def frame():
            path = os.path.join(folder, "tty.ppm")
            mon.cmd(f'screendump "{path.replace(os.sep, "/")}"')
            return ppm2png.read_ppm(path)

        empty = frame()
        for key, erase in (("a", "backspace"), ("b", "ctrl-h")):
            for action, expect_empty in ((key, False), (erase, True)):
                mon.cmd(f"sendkey {action}")
                deadline = time.monotonic() + 3
                while (frame() == empty) != expect_empty:
                    if time.monotonic() >= deadline:
                        sys.exit(f"[run] FAILED: unexpected TTY pixels after {action}")
    print("[run] TTY: Backspace and Ctrl+H restored the original pixels")


def check_resident_shell(mon, serial_log):
    """Exercise a production-default resident shell (non-verify PID 1)."""
    expect_user(serial_log, b"snakeos:", 1)
    send_line(mon, "cat /HELLO.TXT")
    expect_user(serial_log, b"Hello from initramfs root!")
    expect_user(serial_log, b"snakeos:", 2)
    send_line(mon, "myapp|cat")
    expect_user(serial_log, b"Hello, from my app!")
    expect_user(serial_log, b"snakeos:", 3)
    send_line(mon, "exit")
    # A persistent root may carry /etc/locale=zh_CN from earlier use.
    expect_user_any(serial_log, [b"shell exit", "退出 Shell".encode()])
    expect_user(serial_log, b"init: respawning shell")
    expect_user(serial_log, b"snakeos:", 4)
    print("[run] resident shell: cat, pipeline, exit and PID 1 respawn OK")


def check_virtual_terminals(mon, serial_log):
    """Check routing and actual pixels, including an unfinished command."""
    def frame(name):
        path = os.path.join(os.path.dirname(serial_log), name + ".ppm")
        mon.cmd(f'screendump "{path.replace(os.sep, "/")}"')
        ppm2png.convert(path, path[:-4] + ".png")
        return ppm2png.read_ppm(path)[2]

    def key(name):
        mon.cmd(f"sendkey {name}")

    expect_user(serial_log, b"snakeos:", tag=b"[tty2] ")
    for ch in ("e", "c", "h", "o", "spc", "a"):
        key(ch)
    live = frame("vt1")
    key("shift-pgup")
    if frame("older") == live:
        sys.exit("[run] FAILED: scrollback did not move")
    key("shift-pgdn")
    if frame("newer") != live:
        sys.exit("[run] FAILED: live view not restored")
    key("alt-f2")
    send_line(mon, "cd /tmp;locale zh;pwd")
    expect_user(serial_log, b"/tmp", tag=b"[tty2] ")
    expect_user(serial_log, b"snakeos:", 2, tag=b"[tty2] ")
    if frame("vt2") == live:
        sys.exit("[run] FAILED: tty2 not displayed")
    key("alt-f1")
    if frame("back") != live:
        sys.exit("[run] FAILED: tty1 draft changed in background")
    send_line(mon, "bc;locale")
    expect_user(serial_log, b"abc")
    expect_user(serial_log, b"en_US")
    key("alt-f2")
    send_line(mon, "locale")
    expect_user(serial_log, b"zh_CN", tag=b"[tty2] ")
    send_line(mon, "sleep 30000")
    expect_user(serial_log, "\u4f11\u7720\u4e2d".encode(), tag=b"[tty2] ")
    key("alt-f1")
    key("ctrl-c")
    send_line(mon, "echo routed")
    expect_user(serial_log, b"routed")
    interrupted = "\u5df2\u4e2d\u65ad".encode()
    with open(serial_log, "rb") as source:
        if b"[tty2] " + interrupted in source.read():
            sys.exit("[run] FAILED: Ctrl+C crossed terminals")
    key("alt-f2")
    key("ctrl-c")
    expect_user(serial_log, interrupted, tag=b"[tty2] ")
    send_line(mon, "exit")
    expect_user(serial_log, b"SnakeOS tty2", 2, tag=b"[tty2] ")
    key("alt-f1")
    send_line(mon, "gfxtest")
    expect_user(serial_log, b"gfx frame ready")
    graphic = frame("vt-graphics")
    key("alt-f2")
    if frame("vt-grab") != graphic:
        sys.exit("[run] FAILED: VT shortcut interrupted graphics")
    key("ret")
    expect_user(serial_log, b"gfx console restored")
    print("[run] VT switch, scrollback, draft, session isolation, respawn and graphics OK")


def expect_user(serial_log, message, count=1, tag=b"[user] "):
    deadline = time.monotonic() + 10
    needle = tag + message
    while time.monotonic() < deadline:
        with open(serial_log, "rb") as source:
            if source.read().count(needle) >= count:
                return
        time.sleep(0.05)
    sys.exit(f"[run] FAILED: user output did not contain {message!r} x{count}")


def expect_user_any(serial_log, messages, tag=b"[user] "):
    """Wait until the user output contains any one of MESSAGES."""
    deadline = time.monotonic() + 10
    needles = [tag + message for message in messages]
    while time.monotonic() < deadline:
        with open(serial_log, "rb") as source:
            data = source.read()
            if any(needle in data for needle in needles):
                return
        time.sleep(0.05)
    sys.exit(f"[run] FAILED: user output did not contain any of {messages!r}")


def check_shell(mon, serial_log):
    def expect(message, count=1):
        expect_user(serial_log, message, count)

    def enter(line):
        send_line(mon, line)

    enter("myapp|cat")
    expect(b"Hello, from my app!")
    expect(b"snakeos:", 2)
    enter("sleep 30000")
    expect(b"sleeping")
    mon.cmd("sendkey ctrl-c")
    expect(b"interrupted")
    expect(b"snakeos:", 3)
    enter("guest whoami;whoami")
    expect(b"guest\r\n")
    expect(b"root\r\n")
    expect(b"snakeos:", 4)
    enter("guest echo bad > /tmp/denied")
    expect(b"EACCES")
    expect(b"snakeos:", 5)
    enter("mkdir /tmp/g;chown guest /tmp/g;guest echo granted > /tmp/g/f")
    expect(b"snakeos:", 6)
    enter("guest chmod 600 /tmp/g/f;stat /tmp/g/f;cat /tmp/g/f")
    expect(b"granted")
    expect(b"snakeos:", 7)
    enter("exit")
    expect(b"shell exit")


def check_hanzi(frame, x, y, text, color):
    """Compare the rendered ink with the packed rows, including the right cell."""
    width, height, rgb = frame
    with open(os.path.join(ROOT, "tools", "fonts", "SnakeCJK.bin"), "rb") as font:
        for ch in text:
            assert 0x3000 <= ord(ch) < 0xa000
            font.seek((ord(ch) - 0x3000) * 32)
            for row in range(16):
                bits = int.from_bytes(font.read(2), "big")
                for col in range(16):
                    pos = ((y + row) * width + x + col) * 3
                    ink = int.from_bytes(rgb[pos:pos+3], "big") == color
                    if ink != bool(bits & (0x8000 >> col)):
                        sys.exit(f"[run] FAILED: U+{ord(ch):04X} at ({x+col},{y+row})")
            x += 16


def check_utf8(mon, serial_log):
    with open(serial_log, "rb") as f:
        prompts = f.read().count(b"[user] snakeos:")
    send_line(mon, "cat /doc\tread\t")
    expect_user(serial_log, b"UTF-8 path OK")
    expect_user(serial_log, b"snakeos:", prompts + 1)
    prompts += 1
    send_line(mon, "clear;cat /utf8\t;locale zh;stat /;locale en")
    expect_user(serial_log, "\u4f60\u597d\uff0cSnakeOS\uff01".encode())
    expect_user(serial_log, b"snakeos:", prompts + 1)
    path = os.path.join(os.path.dirname(serial_log), "utf8.ppm")
    mon.cmd(f'screendump "{path.replace(os.sep, "/")}"')
    ppm2png.convert(path, os.path.join(os.path.dirname(serial_log), "utf8.png"))
    frame = ppm2png.read_ppm(path)
    check_hanzi(frame, 0, 0, "\u4f60\u597d", 0xd8dee9)
    check_hanzi(frame, 0, 16, "\u4e2d\u6587\u663e\u793a\u6d4b\u8bd5", 0xd8dee9)
    check_hanzi(frame, 0, 32, "\u76ee\u5f55", 0xd8dee9)


def check_graphics(mon, serial_log, args):
    """Check hardware pixels independently of the guest's success messages."""
    def snapshot(name):
        path = os.path.join(os.path.dirname(serial_log), name + ".ppm")
        mon.cmd(f'screendump "{path.replace(os.sep, "/")}"')
        ppm2png.convert(path, os.path.join(os.path.dirname(serial_log), name + ".png"))
        return ppm2png.read_ppm(path)

    with open(serial_log, "rb") as source:
        prompts = source.read().count(b"[user] snakeos:")
    send_line(mon, "gfxtest check")
    expect_user(serial_log, b"gfx ownership ok")
    expect_user(serial_log, b"gfx frame ready")
    w, h, rgb = snapshot("gfxtest")
    if w < 640 or h < 400:
        sys.exit("[run] FAILED: expected a 640x400 or larger framebuffer")
    check_hanzi((w, h, rgb), (w - 640) // 2 + 280, (h - 400) // 2 + 76, "\u4f60\u597d", 0xffedce)
    # Sun, partial update, scaled S, then foreground and background of E.
    for x, y, color in [
        (389, 151, 0xffb383), (92, 59, 0xffffff), (88, 55, 0xffcb7d),
        (239, 26, 0xffedce), (227, 370, 0x101834), (226, 370, 0xffcb7d),
    ]:
        pos = ((y + (h - 400) // 2) * w + x + (w - 640) // 2) * 3
        actual = int.from_bytes(rgb[pos:pos + 3], "big")
        if actual != color:
            sys.exit(f"[run] FAILED: pixel ({x},{y}) {actual:06x} != {color:06x}")
    def cursor(frame, color):
        # The middle row contains 11 contiguous pixels of the crosshair.
        pos = frame.find(color.to_bytes(3, "big") * 11)
        if pos < 0 or pos % 3:
            sys.exit(f"[run] FAILED: missing cursor {color:06x}")
        return pos // 3 + 5

    initial = cursor(rgb, 0x40ffe0)
    mon.cmd("sendkey right")
    expect_user(serial_log, b"gfx key usb" if args.usb_kbd else b"gfx key ps2")
    _, _, moved = snapshot("gfx-key")
    if cursor(moved, 0x40ffe0) != initial + 12:
        sys.exit("[run] FAILED: right arrow did not move the cursor")
    mon.cmd("mouse_move 36 0")
    expect_user(serial_log, b"gfx move usb" if args.usb_mouse else b"gfx move ps2")
    mon.cmd("mouse_button 1")
    expect_user(serial_log, b"gfx button down")
    _, _, clicked = snapshot("gfx-click")
    at = cursor(clicked, 0xff4060)
    if at <= initial + 12 or 0x40ffe0.to_bytes(3, "big") * 11 in clicked:
        sys.exit("[run] FAILED: mouse did not move or left a stale cursor")
    mon.cmd("mouse_button 0")
    expect_user(serial_log, b"gfx button up")
    _, _, released = snapshot("gfx-release")
    if cursor(released, 0x40ffe0) != at:
        sys.exit("[run] FAILED: mouse release did not restore cursor color")
    mon.cmd("sendkey x")
    time.sleep(0.25)
    mon.cmd("sendkey ret")
    expect_user(serial_log, b"gfx console restored")
    expect_user(serial_log, b"snakeos:", prompts + 1)
    _, _, tty = snapshot("gfx-restored")
    if tty == rgb or max(tty) < 128:
        sys.exit("[run] FAILED: console not restored")


def check_snake(mon, serial_log, disk):
    """Play a round, verify the idle screen, then load the saved best."""
    def capture(name):
        path = os.path.join(os.path.dirname(serial_log), name + ".ppm")
        mon.cmd(f'screendump "{path.replace(os.sep, "/")}"')
        ppm2png.convert(path, os.path.join(os.path.dirname(serial_log), name + ".png"))
        return ppm2png.read_ppm(path)

    with open(serial_log, "rb") as source:
        prompts = source.read().count(b"[user] snakeos:")
    ready = b"snake: ready disk" if disk else b"snake: ready ram"
    send_line(mon, "snake")
    expect_user(serial_log, ready)
    with open(serial_log, "rb") as source:
        restored = source.read().count(b"[user] snake: best restored")
    w, h, pixels = capture("snake")
    x, y = (w - 640) // 2 + 290, (h - 448) // 2 + 250
    pos = (y * w + x) * 3
    if pixels[pos:pos+3] != bytes.fromhex("d8fc72"):
        sys.exit("[run] FAILED: missing Snake head")
    mon.cmd("sendkey spc")
    expect_user(serial_log, b"snake: fruit")
    mon.cmd("mouse_button 1")
    expect_user(serial_log, b"snake: paused")
    mon.cmd("mouse_button 0")
    _, _, paused = capture("snake-paused")
    time.sleep(0.25)
    if paused == pixels or paused[pos:pos+3] == pixels[pos:pos+3] or capture("snake-idle")[2] != paused:
        sys.exit("[run] FAILED: Snake movement or pause")
    mon.cmd("sendkey spc")
    expect_user(serial_log, b"snake: playing", 2)
    mon.cmd("sendkey up")
    expect_user(serial_log, b"snake: round over")
    mon.cmd("sendkey ret")
    expect_user(serial_log, b"snake: playing", 3)
    mon.cmd("sendkey esc")
    expect_user(serial_log, b"snake: bye")
    expect_user(serial_log, b"snakeos:", prompts + 1)
    send_line(mon, "snake")
    expect_user(serial_log, ready, 2)
    expect_user(serial_log, b"snake: best restored", restored + 1)
    mon.cmd("sendkey q")
    expect_user(serial_log, b"snake: bye", 2)
    expect_user(serial_log, b"snakeos:", prompts + 2)


def check_initrd_shell(mon, serial_log, args):
    """Drive the initramfs shell spawned by resident PID 1 in verify mode."""
    def enter(line):
        send_line(mon, line)

    def expect(msg, count=1):
        expect_user(serial_log, msg, count)

    expect(b"snakeos:", 1)
    enter("cat /HELLO.TXT")
    expect(b"Hello from initramfs root!")
    expect(b"snakeos:", 2)
    enter("myapp|cat")
    expect(b"Hello, from my app!")
    expect(b"snakeos:", 3)
    enter("sleep 30000")
    expect(b"sleeping")
    mon.cmd("sendkey ctrl-c")
    expect(b"interrupted")
    expect(b"snakeos:", 4)
    enter("exit")
    expect(b"shell exit", 1)
    expect(b"init: respawning shell", 1)
    expect(b"snakeos:", 5)
    check_graphics(mon, serial_log, args)
    enter("echo clean")
    expect(b"clean")
    expect(b"snakeos:", 7)
    for prompt, (command, output) in enumerate([
        ("ls", b"tmp/"),
        ("mkdir -p /tmp/a/b", None),
        ("cd /tmp/a", None),
        ("pwd", b"/tmp/a"),
        ("touch msg", None),
        ("echo test > msg", None),
        ("ls -l", b"-        5 msg"),
        ("ls | cat", b"b/"),
        ("cat msg", b"test"),
        ("rm msg", None),
        ("cat msg", b"ENOENT"),
    ], start=8):
        enter(command)
        if output:
            expect(output)
        expect(b"snakeos:", prompt)
    # Tab-complete echo from /BIN and insert a missing letter in the middle.
    for key in ("e", "c", "tab", "e", "d", "t", "left", "i", "ret"):
        mon.cmd(f"sendkey {key}")
    expect(b"edit")
    expect(b"snakeos:", 19)
    mon.cmd("sendkey up")
    mon.cmd("sendkey ret")
    expect(b"edit", 2)
    expect(b"snakeos:", 20)
    enter("false&&echo bad||echo 'a|b'>z;cat z")
    expect(b"a|b")
    expect(b"snakeos:", 21)
    enter("echo syntaxguard;cat >")
    expect(b"syntax error")
    expect(b"snakeos:", 22)
    with open(serial_log, "rb") as source:
        log = source.read().splitlines()
    if b"[user] bad" in log or b"[user] syntaxguard" in log:
        sys.exit("[run] FAILED: unexpected shell side effects")
    check_utf8(mon, serial_log)
    check_snake(mon, serial_log, bool(args.sata_disk or args.nvme))
    try:
        enter("exit")
    except (ConnectionError, OSError):
        # ACPI poweroff right after the final newline closes the monitor socket.
        pass
    expect(b"shell exit", 2)
    expect(b"init: resident verify ok", 1)
    print("[run] initrd shell: cat, pipeline, Ctrl+C, respawn and verify exit OK")



def capture(args, mon, serial_log, result):
    keys_ok = mouse_ok = True
    run_dir = os.path.dirname(serial_log)
    time.sleep(0.9)
    ppm1 = os.path.join(run_dir, "screen-1.ppm")
    mon.cmd(f'screendump "{ppm1.replace(os.sep, "/")}"')
    for _ in range(40):
        if os.path.exists(ppm1) and os.path.getsize(ppm1) > 1024:
            break
        time.sleep(0.05)
    if os.path.exists(ppm1):
        w, h = ppm2png.convert(ppm1, os.path.join(run_dir, "screen-1.png"))
        print(f"[run] screen-1.png {w}x{h}")
    if args.keys and not args.resident_shell:
        # Drive the keyboard through the QEMU monitor (HMP sendkey is
        # routed to every keyboard, PS/2 and/or USB HID), then check
        # the kernel's serial log for the decoded key events.
        # HMP schedules releases on the guest clock. A fixed host
        # delay can overlap keys while a busy guest is writing scores.
        wanted = ("Left", "Up", "Down", "Right")
        for key in wanted:
            mon.cmd(f"sendkey {key.lower()}")
            deadline = time.monotonic() + 3.0
            while time.monotonic() < deadline:
                with open(serial_log, "rb") as source:
                    _, events, _ = parse_reports(source.read().decode("utf-8", "replace"))
                states = {e["state"] for e in events if e["key"] == key}
                if {"down", "up"} <= states:
                    break
                time.sleep(0.05)
            else:
                keys_ok = False
                print(f"[run] incomplete key events for {key}: {sorted(states)}")
        time.sleep(0.2)
        log_now = open(serial_log, "rb").read().decode("utf-8", "replace")
        _, key_events, _ = parse_reports(log_now)
        presses = [e for e in key_events if e["state"] == "down"]
        releases = [e for e in key_events if e["state"] == "up"]
        other = len(key_events) - len(presses) - len(releases)
        print(
            f"[run] kernel decoded {len(presses)} key event(s) "
            f"({len(releases)} release(s), {other} other):"
        )
        for e in key_events:
            print(f"    {e['key']} {e['state']} ({e['source']})")
        result["key_events"] = key_events
        missing = [k for k in wanted if not any(e["key"] == k for e in presses)]
        if missing:
            keys_ok = False
            print(f"[run] keys NOT decoded: {missing}")
        ppm2 = os.path.join(run_dir, "screen-2.ppm")
        mon.cmd(f'screendump "{ppm2.replace(os.sep, "/")}"')
        for _ in range(40):
            if os.path.exists(ppm2) and os.path.getsize(ppm2) > 1024:
                break
            time.sleep(0.05)
        if os.path.exists(ppm2):
            ppm2png.convert(ppm2, os.path.join(run_dir, "screen-2.png"))
            w2, h2, changed = screen_diff(ppm1, ppm2)
            result["screen_diff"] = changed
            print(f"[run] screen-2.png {w2}x{h2}, pixels changed between shots: {changed}")
    if args.mouse:
        # Relative mouse moves + a left click through the monitor; HMP
        # routes them to every mouse (PS/2 and/or USB HID). Check the
        # decoded input.mouse reports and that the cursor pixels moved.
        for dx, dy in ((40, 25), (35, 30), (-15, 20), (25, 20)):
            mon.cmd(f"mouse_move {dx} {dy}")
            time.sleep(0.05)
        mon.cmd("mouse_button 1")
        time.sleep(0.15)
        mon.cmd("mouse_button 0")
        mouse_events = []
        mouse_deadline = time.time() + 3.0
        while time.time() < mouse_deadline:
            log_now = open(serial_log, "rb").read().decode("utf-8", "replace")
            _, _, mouse_events = parse_reports(log_now)
            moved = any(e["dx"] != 0 or e["dy"] != 0 for e in mouse_events)
            clicked = any(e["buttons"] != "0x0" for e in mouse_events)
            if moved and clicked:
                break
            time.sleep(0.05)
        time.sleep(0.2)
        log_now = open(serial_log, "rb").read().decode("utf-8", "replace")
        _, _, mouse_events = parse_reports(log_now)
        print(f"[run] kernel decoded {len(mouse_events)} mouse event(s):")
        for e in mouse_events[:12]:
            print(
                f"    dx={e['dx']} dy={e['dy']} buttons={e['buttons']} ({e['source']})"
            )
        result["mouse_events"] = mouse_events
        moved = any(e["dx"] != 0 or e["dy"] != 0 for e in mouse_events)
        clicked = any(e["buttons"] != "0x0" for e in mouse_events)
        if not (moved and clicked):
            mouse_ok = False
            print(f"[run] mouse NOT decoded: moved={moved} clicked={clicked}")
        ppm3 = os.path.join(run_dir, "screen-3.ppm")
        mon.cmd(f'screendump "{ppm3.replace(os.sep, "/")}"')
        for _ in range(40):
            if os.path.exists(ppm3) and os.path.getsize(ppm3) > 1024:
                break
            time.sleep(0.05)
        base_ppm = os.path.join(run_dir, "screen-2.ppm") if args.keys and not args.resident_shell else ppm1
        if os.path.exists(ppm3) and os.path.exists(base_ppm):
            ppm2png.convert(ppm3, os.path.join(run_dir, "screen-3.png"))
            w3, h3, mchanged = screen_diff(base_ppm, ppm3)
            result["mouse_diff"] = mchanged
            print(f"[run] screen-3.png {w3}x{h3}, mouse pixels changed: {mchanged}")

    return keys_ok, mouse_ok
