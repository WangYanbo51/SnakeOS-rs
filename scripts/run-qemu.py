#!/usr/bin/env python3
"""Run SnakeOS-rs under QEMU: build the disk/ISO image, boot, probe, capture.

Usage: run-qemu.py [--gui] [--timeout SEC] [--stall-timeout SEC] [--no-capture] [--qemu PATH]
                   [--iso] [--usb-iso] [--hdd-iso] [--bios] [--keys] [--mouse]
                   [--interactive] [--irq auto|legacy|apic] [--action poweroff|reboot]
                   [--usb-kbd] [--usb-mouse] [--no-ps2] [--no-xhci]
                   [--nvme] [--nvme-disk PATH] [--sata-disk [PATH]] [--user-elf PATH [--as-init]]
                   [--extra-device SPEC] [--mem SIZE] [--x2apic] [--serial-stdio]

Storage disks (default images are 16 MiB; see tools/mkdisk.py):
  --user-elf PATH     trusted SnakeOS ELF on a disposable NVMe or SATA disk
  --nvme              build/nvme.img, created as a GPT disk (one basic-data
                      partition named SNAKEOS) when missing/unformatted
  --nvme-disk PATH    custom raw image, created zero-filled only (never formatted)
  --sata-disk [PATH]  default build/sata.img is created as an MBR disk (one
                      0x0C FAT32-LBA partition); a custom PATH stays raw/zero-filled

Firmware:
  default   OVMF (UEFI): pflash code + writable vars copy
  --bios    SeaBIOS (legacy BIOS): boots the ISO's El Torito no-emulation
            entry (BIOSBOOT.IMG = stage 2), which reads /KERNEL.ELF from the
            ISO-9660 volume; implies --iso unless --usb-iso/--hdd-iso is used

Boot media (mutually exclusive; all use the same hybrid SnakeOS.iso):
  (default)  ESP disk image (build/esp.img) on virtio-blk
  --iso      CD-ROM on the AHCI controller (El Torito; 2048-byte sectors)
  --usb-iso  USB mass storage on xhci.0 (hybrid MBR/GPT; 512-byte sectors)
  --hdd-iso  SATA disk on AHCI ide.0 (hybrid MBR/GPT; 512-byte sectors)

What it does
  1. stages build/target/.../snake-loader.efi as /EFI/BOOT/BOOTX64.EFI and
     build/target/.../snake-kernel as /kernel.elf,
  2. packs build/esp.img (FAT16, see tools/mkfat.py) or build/SnakeOS.iso
     (dual-boot hybrid ISO-9660, see tools/mkiso.py + tools/mkbios.py); on
     the ISO the kernel lives once in the ISO-9660 tree and the FAT ESP image
     carries only the UEFI loader, so BIOS stage 2 and the UEFI loader read
     the same file; the same ISO also carries an MBR boot sector and a GPT
     ESP entry so it can be attached as a USB stick or hard disk,
  3. launches QEMU with COM1 logged to build/serial.log and a monitor on TCP
     for screendump/sendkey; with --serial-stdio the log is also streamed to
     this terminal and typed keys are forwarded to the guest keyboard (the
     kernel's COM1 is output-only) and Ctrl-] quits,
  4. waits until the kernel reports kernel.ready=1 (or fails early on a
     panic/FATAL, QEMU exit, or when the serial log stops making progress;
     --timeout 0, the default, means a generous auto ceiling rather than a
     tight fixed deadline),
  5. takes two screenshots (before/after simulated arrow keys), converts them
     to PNG and checks that the play-field pixels actually changed.

Exit code 0 only if the kernel reached the diagnostic console.
"""
import argparse
import os
import shutil
import socket
import struct
import subprocess
import sys
import threading
import time
import tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "tools"))

import mkdisk  # noqa: E402
import mkuser  # noqa: E402
import mkfat  # noqa: E402
import mkiso  # noqa: E402
import mkinitramfs  # noqa: E402
import ppm2png  # noqa: E402

LOADER_EFI = os.path.join(ROOT, "build", "target", "x86_64-unknown-uefi", "release", "snake-loader.efi")
KERNEL_ELF = os.path.join(ROOT, "build", "target", "x86_64-unknown-none", "release", "snake-kernel")
OVMF_DIR = os.path.join(ROOT, ".tools", "ovmf", "edk2-stable202611-r1-bin", "x64")
DEFAULT_QEMU = os.path.join(ROOT, ".tools", "qemu", "mingw64", "bin", "qemu-system-x86_64.exe")
BUILD = os.path.join(ROOT, "build")
# Per-run artifacts (serial.log, report.json, screenshots, OVMF vars). The
# default keeps the historical layout directly under build/; `--run-dir`
# isolates concurrent runs (see check.ps1 -Parallel).
RUN_DIR = BUILD
MON_PORT = 45555


class Monitor:
    def __init__(self, port):
        self.lock = threading.Lock()
        self.sock = socket.create_connection(("127.0.0.1", port), timeout=5)
        self.sock.settimeout(2)
        time.sleep(0.2)
        self._drain()

    def _drain(self):
        out = b""
        try:
            while True:
                chunk = self.sock.recv(65536)
                if not chunk:
                    break
                out += chunk
                self.sock.settimeout(0.15)
        except socket.timeout:
            pass
        self.sock.settimeout(2)
        return out

    def cmd(self, line):
        with self.lock:
            self.sock.sendall(line.encode() + b"\n")
            time.sleep(0.15)
            return self._drain().decode("utf-8", "replace")

    def send_key(self, key):
        """Queue one HMP sendkey without waiting for the monitor reply
        (interactive typing must keep pace with the host keyboard)."""
        with self.lock:
            self.sock.sendall(f"sendkey {key} 25\n".encode())

    def quit(self):
        with self.lock:
            try:
                self.sock.sendall(b"quit\n")
            except OSError:
                pass

    def close(self):
        with self.lock:
            try:
                self.sock.close()
            except OSError:
                pass


class SerialRelay:
    """Mirror new bytes from the QEMU serial log to the terminal as they land."""

    POLL_INTERVAL = 0.002

    def __init__(self, path, out):
        self.path = path
        self.out = out
        self.offset = 0
        self.lock = threading.Lock()
        self.stop = threading.Event()
        self.thread = threading.Thread(target=self._run, daemon=True)

    def start(self):
        self.thread.start()

    def _drain(self, source):
        """Read bytes appended since the last drain; False = reopen handle."""
        try:
            size = os.fstat(source.fileno()).st_size
        except OSError:
            return False
        if size < self.offset:
            self.offset = 0
        if size > self.offset:
            try:
                source.seek(self.offset)
                chunk = source.read(size - self.offset)
            except OSError:
                return False
            if chunk:
                self.offset += len(chunk)
                try:
                    with self.lock:
                        self.out.write(chunk)
                        self.out.flush()
                except (OSError, ValueError):
                    self.stop.set()
        return True

    def _run(self):
        # Keep one unbuffered handle open across polls (no per-poll open/close
        # on Windows) and poll every 2ms instead of 20ms so bursts appear at
        # once. Event.wait wakes immediately on close().
        source = None
        try:
            while not self.stop.is_set():
                if source is None:
                    try:
                        source = open(self.path, "rb", buffering=0)
                    except OSError:
                        self.stop.wait(0.02)
                        continue
                    self.offset = 0
                if not self._drain(source):
                    source.close()
                    source = None
                    continue
                self.stop.wait(self.POLL_INTERVAL)
            if source is None:
                try:
                    source = open(self.path, "rb", buffering=0)
                except OSError:
                    source = None
            if source is not None:
                self._drain(source)
        finally:
            if source is not None:
                source.close()

    def close(self):
        self.stop.set()
        self.thread.join(timeout=2)


def stage_initrd(stage):
    """Write `initrd.img` into the staging root (only when bytes change, so
    image freshness mtimes stay stable across parallel QEMU runs)."""
    user_dir = os.path.join(BUILD, "user")
    needed = [
        os.path.join(user_dir, name)
        for name in ("INITD.ELF", "SH.ELF", "MYAPP.ELF", "GFXTEST.ELF", "SNAKE.ELF")
    ]
    if any(not os.path.isfile(p) for p in needed):
        mkuser.build_user_workspace()
    data = mkinitramfs.build(mkinitramfs.default_entries(user_dir))
    path = os.path.join(stage, "initrd.img")
    old = None
    if os.path.isfile(path):
        with open(path, "rb") as f:
            old = f.read()
    if old != data:
        with open(path, "wb") as f:
            f.write(data)
    return path


def sync_file(src, dst):
    """Copy only when bytes differ so staged mtimes track content changes."""
    try:
        with open(src, "rb") as left, open(dst, "rb") as right:
            if left.read() == right.read():
                return
    except OSError:
        pass
    shutil.copyfile(src, dst)


def image_digest(stage, iso):
    """Content hash of everything that determines a packed boot image.
    Cargo can restore cached artifacts with old mtimes, and `make-iso.ps1`
    shares `build/esp` with production kernels, so mtime- or staging-dir
    checks alone can mistake a stale selftest/production image for fresh.
    """
    import hashlib

    digest = hashlib.sha256()
    digest.update(b"iso-v1\0" if iso else b"fat-v1\0")
    inputs = [
        LOADER_EFI,
        KERNEL_ELF,
        os.path.join(stage, "initrd.img"),
        os.path.join(ROOT, "tools", "mkinitramfs.py"),
        os.path.join(ROOT, "tools", "mkfat.py"),
    ]
    if iso:
        inputs += [
            os.path.join(ROOT, "tools", "mkiso.py"),
            os.path.join(ROOT, "tools", "mkbios.py"),
            os.path.join(ROOT, "src", "bios", "src", "lib.rs"),
            os.path.join(ROOT, "src", "bios", "mbr", "src", "lib.rs"),
        ]
    for path in inputs:
        try:
            with open(path, "rb") as f:
                data = f.read()
        except OSError:
            data = b"<missing>"
        digest.update(os.path.basename(path).encode() + b"\0")
        digest.update(str(len(data)).encode() + b"\0")
        digest.update(data)
    return digest.hexdigest()


def image_file_hash(img):
    import hashlib

    digest = hashlib.sha256()
    with open(img, "rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def cached_image_valid(img, digest):
    """Valid only if both the build-input digest and the packed image itself
    match the stamp written after `pack_image` built it. `make-iso.ps1` writes
    build/SnakeOS.iso directly via mkiso.py and leaves any old sidecar behind,
    so checking the inputs alone would mistake a production ISO for a selftest
    ISO (or vice versa)."""
    try:
        with open(img + ".sha256", "r", encoding="ascii") as f:
            parts = f.read().split()
        if len(parts) != 3 or parts[0] != digest:
            return False
        if int(parts[1]) != os.path.getsize(img):
            return False
        return parts[2] == image_file_hash(img)
    except (OSError, ValueError):
        return False


def write_image_digest(img, digest):
    stamp = f"{digest} {os.path.getsize(img)} {image_file_hash(img)}\n"
    tmp = img + ".sha256.tmp"
    with open(tmp, "w", encoding="ascii") as f:
        f.write(stamp)
    os.replace(tmp, img + ".sha256")


def pack_custom_iso(stage_dir):
    """Pack an ISO from an already-populated private staging dir into RUN_DIR.

    Used by recovery scenarios that need a missing/corrupted/alternate
    initrd without touching shared `build/` boot images.
    """
    iso_out = os.path.join(RUN_DIR, "case.iso")
    mkiso.build_iso(stage_dir, iso_out)
    return iso_out


def build_initrd_case_iso(case, stage_dir):
    """Fault-injection images stay in the per-run directory."""
    os.makedirs(os.path.join(stage_dir, "EFI", "BOOT"), exist_ok=True)
    shutil.copyfile(LOADER_EFI, os.path.join(stage_dir, "EFI", "BOOT", "BOOTX64.EFI"))
    shutil.copyfile(KERNEL_ELF, os.path.join(stage_dir, "kernel.elf"))
    if case == "corrupt":
        with open(os.path.join(stage_dir, "initrd.img"), "wb") as f:
            f.write(b"not a newc initramfs archive\n" * 128)
    elif case == "no-init":
        archive = mkinitramfs.build({"HELLO.TXT": mkinitramfs.INITRAMFS_HELLO})
        with open(os.path.join(stage_dir, "initrd.img"), "wb") as f:
            f.write(archive)
    elif case in ("no-shell", "shell-fault", "read-error", "two-media"):
        user = os.path.join(BUILD, "user")
        entries = mkinitramfs.default_entries(user)
        if case == "no-shell":
            del entries["BIN/SH.ELF"]
        elif case == "shell-fault":
            with open(os.path.join(user, "RUSTBAD.ELF"), "rb") as f:
                entries["BIN/SH.ELF"] = f.read()
        if case == "two-media":
            # A second, non-bootable ISO must not supply the missing initrd.
            with tempfile.TemporaryDirectory(dir=RUN_DIR) as other:
                with open(os.path.join(other, "initrd.img"), "wb") as f:
                    f.write(mkinitramfs.build(entries))
                mkiso.build_iso(other, os.path.join(RUN_DIR, "second.iso"))
        else:
            with open(os.path.join(stage_dir, "initrd.img"), "wb") as f:
                f.write(mkinitramfs.build(entries))
    image = pack_custom_iso(stage_dir)
    if case == "read-error":
        # Point only the initrd directory entry past the medium's last sector.
        with open(image, "r+b") as f:
            f.seek(16 * 2048 + 158)
            root = int.from_bytes(f.read(4), "little") * 2048
            f.seek(root)
            record = f.read(2048).index(b"INITRD.IMG;1") - 33
            f.seek(root + record + 2)
            lba = os.path.getsize(image) // 2048 + 64
            f.write(struct.pack("<I", lba) + struct.pack(">I", lba))
    return image


def pack_image(iso=False):
    """Stage and pack the boot image, reusing a fresh build when the loader
    and kernel have not changed since it was produced."""
    stage = os.path.join(BUILD, "esp")
    os.makedirs(os.path.join(stage, "EFI", "BOOT"), exist_ok=True)
    stage_initrd(stage)
    digest = image_digest(stage, iso)
    img = os.path.join(BUILD, "SnakeOS.iso" if iso else "esp.img")
    if cached_image_valid(img, digest):
        print(f"[run] {'iso' if iso else 'image'}: {img} ({os.path.getsize(img) // 1024} KiB, cached)")
        return img
    # Invalidate the old stamp first so an interrupted pack never looks fresh.
    try:
        os.remove(img + ".sha256")
    except OSError:
        pass
    # Stage the two boot artifacts in place (only when bytes differ).
    sync_file(LOADER_EFI, os.path.join(stage, "EFI", "BOOT", "BOOTX64.EFI"))
    sync_file(KERNEL_ELF, os.path.join(stage, "kernel.elf"))
    if iso:
        info = mkiso.build_iso(stage, img)
        print(
            f"[run] iso: {img} ({os.path.getsize(img) // 1024} KiB, "
            f"EFI image lba {info['esp_lba']}, BIOS image lba {info['bios_lba']}, "
            f"boot catalog lba {info['catalog_lba']}, hybrid GPT ESP lba "
            f"{info['esp_lba_512']} x 512 B)"
        )
    else:
        mkfat.build(stage, img)
        print(f"[run] image: {img} ({os.path.getsize(img) // 1024} KiB)")
    write_image_digest(img, digest)
    return img


def prepare_images():
    """Build both boot image variants once (called by check.ps1 before the
    parallel chains so they never race on the same output files)."""
    for path in (LOADER_EFI, KERNEL_ELF):
        if not os.path.isfile(path):
            sys.exit(f"missing build artifact: {path}\n(run `cargo build --release` first)")
    os.makedirs(BUILD, exist_ok=True)
    pack_image(iso=False)
    pack_image(iso=True)


def parse_reports(text):
    """Parse `[report] key=value` lines into (last-wins map, key events, mouse events)."""
    rep = {}
    key_events = []
    mouse_events = []
    for line in text.splitlines():
        if not line.startswith("[report] "):
            continue
        body = line[len("[report] "):]
        if "=" not in body:
            continue
        key, value = body.split("=", 1)
        rep[key] = value
        if key == "input.key":
            parts = value.split(",")
            if len(parts) == 3:
                key_events.append({"key": parts[0], "state": parts[1], "source": parts[2]})
        elif key == "input.mouse":
            parts = value.split(",")
            if len(parts) == 4:
                try:
                    mouse_events.append(
                        {
                            "dx": int(parts[0]),
                            "dy": int(parts[1]),
                            "buttons": parts[2],
                            "source": parts[3],
                        }
                    )
                except ValueError:
                    pass
    return rep, key_events, mouse_events


def write_summary(result):
    path = os.path.join(RUN_DIR, "report.json")
    with open(path, "w", encoding="utf-8") as f:
        import json
        json.dump(result, f, indent=2, sort_keys=True)
    print(f"[run] report: {path}")
    return path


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


def check_tty_erase(mon):
    """A serial echo alone cannot detect stale glyphs in the framebuffer."""
    with tempfile.TemporaryDirectory(dir=RUN_DIR) as folder:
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
    expect_user(serial_log, b"shell exit")
    expect_user(serial_log, b"init: respawning shell")
    expect_user(serial_log, b"snakeos:", 4)
    print("[run] resident shell: cat, pipeline, exit and PID 1 respawn OK")


HMP_KEYS = {
    "\n": "ret",
    "\r": "ret",
    " ": "spc",
    "\t": "tab",
    "|": "shift-backslash",
    "/": "slash",
    ".": "dot",
    "-": "minus",
    "=": "equal",
    "_": "shift-minus",
    "+": "shift-equal",
    ">": "shift-dot",
    "<": "shift-comma",
    "&": "shift-7",
    "*": "shift-8",
    "(": "shift-9",
    ")": "shift-0",
    "!": "shift-1",
    "@": "shift-2",
    "#": "shift-3",
    "$": "shift-4",
    "%": "shift-5",
    "^": "shift-6",
    ";": "semicolon",
    ":": "shift-semicolon",
    "'": "apostrophe",
    '"': "shift-apostrophe",
    "[": "bracket_left",
    "]": "bracket_right",
    "{": "shift-bracket_left",
    "}": "shift-bracket_right",
    "\\": "backslash",
    "`": "grave_accent",
    "~": "shift-grave_accent",
    ",": "comma",
    "?": "shift-slash",
}


def send_line(mon, line):
    for char in line + "\n":
        if char in HMP_KEYS:
            key = HMP_KEYS[char]
        elif "A" <= char <= "Z":
            key = "shift-" + char.lower()
        else:
            key = char
        mon.cmd(f"sendkey {key}")


CSI_KEYS = {
    b"A": "up", b"B": "down", b"C": "right", b"D": "left",
    b"H": "home", b"F": "end",
    b"1~": "home", b"2~": "insert", b"3~": "delete",
    b"4~": "end", b"5~": "pgup", b"6~": "pgdn",
    b"7~": "home", b"8~": "end",
}


class KeyDecoder:
    """Translate terminal bytes into HMP `sendkey` key names (US layout)."""

    def __init__(self):
        self.state = 0  # 0 normal, 1 after ESC, 2 inside CSI/SS3
        self.buf = bytearray()
        self.since = 0.0

    def tick(self, now):
        if self.state == 1 and now - self.since > 0.05:
            self.state = 0
            return ["esc"]
        if self.state == 2 and now - self.since > 0.05:
            self.state = 0
        return []

    def feed(self, b, now):
        if self.state == 1:
            if b in (0x5B, 0x4F):
                self.state = 2
                self.buf.clear()
                self.since = now
                return []
            self.state = 0
            return ["esc"] + self.feed(b, now)
        if self.state == 2:
            self.since = now
            if 0x40 <= b <= 0x7E:
                self.state = 0
                key = CSI_KEYS.get(bytes(self.buf) + bytes([b]))
                return [key] if key else []
            if len(self.buf) < 8 and 0x20 <= b <= 0x3F:
                self.buf.append(b)
            else:
                self.state = 0
            return []
        if b == 0x1B:
            self.state = 1
            self.since = now
            return []
        return self.plain(b)

    @staticmethod
    def plain(b):
        if b in (0x08, 0x7F):
            return ["backspace"]
        if b in (0x0A, 0x0D):
            return ["ret"]
        if b == 0x09:
            return ["tab"]
        if 0x01 <= b <= 0x1A:
            return ["ctrl-" + chr(0x60 + b)]
        ch = chr(b)
        if ch in HMP_KEYS:
            return [HMP_KEYS[ch]]
        if "a" <= ch <= "z" or "0" <= ch <= "9":
            return [ch]
        if "A" <= ch <= "Z":
            return ["shift-" + ch.lower()]
        return []


class SerialInput:
    """Forward terminal keys to the guest keyboard via the QEMU monitor.

    The kernel's COM1 is output-only today, so typed keys cannot travel over
    the UART; HMP sendkey injects the same PS/2 key events as the SDL window
    and the automated tests. ASCII only, US layout (matches the kernel map).
    Ctrl-] closes QEMU.
    """

    def __init__(self, mon):
        self.mon = mon
        self.stop = threading.Event()
        self.decoder = KeyDecoder()
        self.thread = threading.Thread(target=self._run, daemon=True)

    def start(self):
        self.thread.start()

    def close(self):
        self.stop.set()
        if self.thread.is_alive():
            self.thread.join(timeout=0.5)

    def _key(self, keys):
        for key in keys:
            if self.stop.is_set():
                return
            try:
                self.mon.send_key(key)
            except OSError:
                self.stop.set()
                return
            time.sleep(0.045)

    def _feed(self, b):
        for key in self.decoder.feed(b, time.monotonic()):
            self._key([key])

    def _quit(self):
        print("\n[run] serial-stdio: closing QEMU", flush=True)
        self.mon.quit()
        self.stop.set()

    def _run(self):
        if os.name == "nt":
            try:
                import msvcrt
            except ImportError:
                msvcrt = None
            if msvcrt is not None and sys.stdin.isatty():
                self._windows_console(msvcrt)
                return
        elif sys.stdin.isatty():
            if self._posix_terminal():
                return
        self._pipe_bytes()

    def _windows_console(self, msvcrt):
        scan = {
            "H": "up", "P": "down", "K": "left", "M": "right",
            "G": "home", "O": "end", "R": "insert", "S": "delete",
            "I": "pgup", "Q": "pgdn",
        }
        while not self.stop.is_set():
            for key in self.decoder.tick(time.monotonic()):
                self._key([key])
            try:
                if not msvcrt.kbhit():
                    time.sleep(0.01)
                    continue
                ch = msvcrt.getwch()
                if ch in ("\x00", "\xe0"):
                    key = scan.get(msvcrt.getwch())
                    if key:
                        self._key([key])
                    continue
            except (OSError, EOFError):
                return
            if ch == "\x1d":
                self._quit()
                return
            for b in ch.encode("utf-8", "ignore"):
                if b < 0x80:
                    self._feed(b)

    def _posix_terminal(self):
        import select
        import termios
        fd = sys.stdin.fileno()
        saved = termios.tcgetattr(fd)
        try:
            raw = termios.tcgetattr(fd)
            raw[0] &= ~(termios.IXON | termios.ICRNL | termios.INLCR | termios.IGNCR)
            raw[3] &= ~(termios.ICANON | termios.ECHO | termios.ISIG | termios.IEXTEN)
            raw[6][termios.VMIN] = 1
            raw[6][termios.VTIME] = 0
            termios.tcsetattr(fd, termios.TCSADRAIN, raw)
            while not self.stop.is_set():
                for key in self.decoder.tick(time.monotonic()):
                    self._key([key])
                ready, _, _ = select.select([fd], [], [], 0.02)
                if not ready:
                    continue
                data = os.read(fd, 8)
                if not data:
                    return True
                for b in data:
                    if b == 0x1D:
                        self._quit()
                        return True
                    if b < 0x80:
                        self._feed(b)
            return True
        finally:
            termios.tcsetattr(fd, termios.TCSADRAIN, saved)

    def _pipe_bytes(self):
        stream = sys.stdin.buffer
        while not self.stop.is_set():
            try:
                byte = stream.read(1)
            except (OSError, ValueError):
                return
            if not byte:
                return
            b = byte[0]
            if b == 0x1D:
                self._quit()
                return
            for key in self.decoder.tick(time.monotonic()):
                self._key([key])
            if b < 0x80:
                self._feed(b)


def expect_user(serial_log, message, count=1):
    deadline = time.monotonic() + 10
    needle = b"[user] " + message
    while time.monotonic() < deadline:
        with open(serial_log, "rb") as source:
            if source.read().count(needle) >= count:
                return
        time.sleep(0.05)
    sys.exit(f"[run] FAILED: user output did not contain {message!r} x{count}")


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
    send_line(mon, "clear;cat /UTF8.TXT")
    expect_user(serial_log, "\u4f60\u597d\uff0cSnakeOS\uff01".encode())
    expect_user(serial_log, b"snakeos:", prompts + 1)
    path = os.path.join(RUN_DIR, "utf8.ppm")
    mon.cmd(f'screendump "{path.replace(os.sep, "/")}"')
    ppm2png.convert(path, os.path.join(RUN_DIR, "utf8.png"))
    frame = ppm2png.read_ppm(path)
    check_hanzi(frame, 0, 0, "\u4f60\u597d", 0xd8dee9)
    check_hanzi(frame, 0, 16, "\u4e2d\u6587\u663e\u793a\u6d4b\u8bd5", 0xd8dee9)


def check_graphics(mon, serial_log, args):
    """Check hardware pixels independently of the guest's success messages."""
    def snapshot(name):
        path = os.path.join(RUN_DIR, name + ".ppm")
        mon.cmd(f'screendump "{path.replace(os.sep, "/")}"')
        ppm2png.convert(path, os.path.join(RUN_DIR, name + ".png"))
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
        path = os.path.join(RUN_DIR, name + ".ppm")
        mon.cmd(f'screendump "{path.replace(os.sep, "/")}"')
        ppm2png.convert(path, os.path.join(RUN_DIR, name + ".png"))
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
    # Tab-complete a builtin and insert a missing letter in the middle.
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


def main():
    global RUN_DIR
    ap = argparse.ArgumentParser(
        description=(
            "Boot SnakeOS-rs under QEMU from staged build artifacts. Without "
            "special flags it expects a selftest+disk-write kernel, checks the "
            "kernel report assertions and exits once ready."
        ),
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=(
            "Examples:\n"
            "  py -3.15 scripts/run-qemu.py --resident-shell\n"
            "      Production kernel: verify it mounts initramfs and reaches sh>.\n"
            "  py -3.15 scripts/run-qemu.py --resident-shell --serial-stdio\n"
            "      Stream COM1 live to this terminal, type into the guest shell, Ctrl-] quits.\n"
            "  py -3.15 scripts/run-qemu.py --resident-shell --gui --interactive\n"
            "      Open a QEMU window and stay until it is closed (or Ctrl+C).\n"
            "  py -3.15 scripts/run-qemu.py --bios --iso --keys\n"
            "      Legacy SeaBIOS boot from ISO-9660 with screenshot key verification.\n"
            "  py -3.15 scripts/run-qemu.py --prepare-images\n"
            "      Only stage and pack esp.img + SnakeOS.iso from the current target artifacts.\n\n"
            "Notes:\n"
            "  scripts\\run.ps1 -Help wraps the common production cases and builds for you.\n"
            "  build/SnakeOS.iso and esp.img are cached by content hash; --run-dir DIR keeps\n"
            "  serial.log / report.json / screenshots in DIR instead of build/."
        ),
    )
    ap.add_argument("--gui", action="store_true", help="show the QEMU window (needs a desktop)")
    # 0 = auto: only a safety ceiling. The wait loop stops as soon as the
    # kernel is ready, and a stalled serial log fails early, so a tight fixed
    # deadline is neither needed nor wanted (parallel QEMU runs are slower).
    ap.add_argument("--timeout", type=float, default=0.0,
                    help="hard ceiling in seconds; 0 = auto (120s for --action, 300s otherwise)")
    ap.add_argument("--stall-timeout", type=float, default=30.0,
                    help="fail early when the serial log shows no progress for this many seconds; 0 disables")
    ap.add_argument("--mem", default="512M", help="guest RAM size passed to QEMU -m (e.g. 512M, 5G)")
    ap.add_argument("--qemu", default=DEFAULT_QEMU, metavar="PATH",
                    help=f"qemu-system-x86_64 executable (default: {DEFAULT_QEMU})")
    ap.add_argument("--no-capture", action="store_true",
                    help="skip before/after PPM screenshots and screen pixel-diff capture")
    ap.add_argument("--iso", action="store_true", help="pack build/SnakeOS.iso and boot from CD-ROM")
    ap.add_argument(
        "--usb-iso",
        action="store_true",
        help="pack the hybrid build/SnakeOS.iso and boot it as a USB mass storage "
             "device on xhci.0 (write-to-USB-stick path, 512-byte sectors)",
    )
    ap.add_argument(
        "--hdd-iso",
        action="store_true",
        help="pack the hybrid build/SnakeOS.iso and boot it as a SATA hard disk "
             "on AHCI ide.0 (write-to-hard-disk path, 512-byte sectors)",
    )
    ap.add_argument("--bios", action="store_true", help="boot with SeaBIOS (legacy BIOS) instead of OVMF/UEFI; implies --iso unless --usb-iso/--hdd-iso is used")
    ap.add_argument("--shell-test", action="store_true", help="exercise SH.ELF via the QEMU keyboard")
    ap.add_argument(
        "--resident-shell",
        action="store_true",
        help="expect the production default (post_action=0) to boot initramfs "
             "PID 1 and a resident shell; --interactive leaves the prompt untouched unless --keys is set",
    )
    ap.add_argument(
        "--initrd-case",
        choices=["missing", "corrupt", "no-init", "no-shell", "shell-fault", "two-media", "read-error"],
        default=None,
        help="with --action initrd: boot a private recovery test image",
    )
    ap.add_argument("--tty-test", action="store_true", help="check erasure and key translation at the TTY.ELF prompt")
    ap.add_argument("--keys", action="store_true", help="send arrow keys and diff screenshots")
    ap.add_argument(
        "--console",
        action="store_true",
        help="keep the boot log console on screen instead of sending Enter to enable input diagnostics",
    )
    ap.add_argument(
        "--irq",
        choices=["auto", "legacy", "apic"],
        default="auto",
        help="IRQ/timer backend hint passed to the kernel via QEMU fw_cfg "
             "(legacy = PIC/PIT only, apic = APIC-only, auto = kernel detects)",
    )
    ap.add_argument(
        "--x2apic",
        action="store_true",
        help="expose x2APIC to the guest CPU (-cpu qemu64,+x2apic)",
    )
    ap.add_argument(
        "--action",
        choices=["poweroff", "reboot", "initrd"],
        default=None,
        help="ask the kernel (via fw_cfg) to power off, reboot or run the "
             "initramfs PID 1 verify boot, then check the result",
    )
    ap.add_argument(
        "--serial-stdio",
        action="store_true",
        help="stream COM1 output to this terminal in real time (pure interactive "
             "mode uses raw TTY bytes via opt/snakeos/serial=raw: native ANSI colours, "
             "no [user] tags; automated checks keep tagged output) and forward typed "
             "keys to the guest keyboard (via the monitor); implies --interactive "
             "unless an action runs, Ctrl-] quits",
    )
    ap.add_argument(
        "--interactive",
        action="store_true",
        help="keep QEMU running after the kernel reaches the diagnostic console; wait until the window is closed or Ctrl+C",
    )
    ap.add_argument(
        "--extra-device",
        action="append",
        default=[],
        metavar="SPEC",
        help="extra QEMU -device spec appended to the command line (repeatable), e.g. --extra-device nvme --extra-device qemu-xhci",
    )
    ap.add_argument(
        "--no-xhci",
        action="store_true",
        help="do not attach the qemu-xhci controller (tests the no-controller path)",
    )
    ap.add_argument(
        "--usb-kbd",
        action="store_true",
        help="attach a USB HID keyboard on xhci.0 (needs the xHCI controller)",
    )
    ap.add_argument(
        "--usb-mouse",
        action="store_true",
        help="attach a USB HID mouse on xhci.0 (needs the xHCI controller)",
    )
    ap.add_argument(
        "--no-ps2",
        action="store_true",
        help="pass the fw_cfg hint opt/snakeos/ps2=none so the kernel skips the "
             "8042/PS/2 path (simulates a machine without PS/2 devices)",
    )
    ap.add_argument(
        "--mouse",
        action="store_true",
        help="inject relative mouse moves + a left click through the QEMU monitor, "
             "check decoded input.mouse events and the cursor screen diff",
    )
    ap.add_argument("--as-init", action="store_true",
                    help="run --user-elf as PID 1 from /BIN/INIT.ELF and power off on exit")
    ap.add_argument(
        "--user-elf", metavar="PATH",
        help="run a trusted SnakeOS ELF from a temporary FAT32 disk (NVMe by default or --sata-disk)",
    )
    ap.add_argument(
        "--nvme",
        action="store_true",
        help="attach a raw NVMe namespace (build/nvme.img, created as a 16 MiB GPT disk with a FAT32 data volume if missing/unformatted)",
    )
    ap.add_argument(
        "--nvme-disk",
        metavar="PATH",
        default=None,
        help="attach the given raw image as an NVMe namespace (implies --nvme; created zero-filled 16 MiB if missing, never formatted)",
    )
    ap.add_argument(
        "--sata-disk",
        nargs="?",
        const="@default",
        default=None,
        metavar="PATH",
        help="attach a raw image as a SATA disk on the q35 AHCI controller "
             "(default build/sata.img, created as a 16 MiB MBR disk with a FAT32 data volume if missing/unformatted)",
    )
    ap.add_argument(
        "--run-dir",
        default=None,
        help="directory for per-run artifacts (serial.log, report.json, screenshots, OVMF vars); default build/",
    )
    ap.add_argument(
        "--monitor-port",
        type=int,
        default=MON_PORT,
        help=f"TCP port for the QEMU monitor (default {MON_PORT})",
    )
    ap.add_argument(
        "--prepare-images",
        action="store_true",
        help="only build the boot images (esp.img + SnakeOS.iso, reusing fresh ones) and exit",
    )
    args = ap.parse_args()
    if args.serial_stdio:
        # Keep stdout for the raw COM1 stream; diagnostics go to stderr.
        sys.stdout.flush()
        sys.stdout = sys.stderr
        # Skip the 0.9s settle + screendump + PNG capture so keyboard input
        # starts right after the shell prompt instead of ~2s later.
        args.no_capture = True
    if args.prepare_images:
        prepare_images()
        return
    RUN_DIR = os.path.abspath(args.run_dir) if args.run_dir else BUILD
    os.makedirs(RUN_DIR, exist_ok=True)
    if args.shell_test and (not args.user_elf or args.as_init or args.tty_test):
        ap.error("--shell-test requires --user-elf without --as-init or --tty-test")
    if args.tty_test and (not args.user_elf or args.as_init):
        ap.error("--tty-test requires --user-elf without --as-init")
    if args.resident_shell and (args.action or args.user_elf):
        ap.error("--resident-shell cannot combine with --action or --user-elf")
    if args.as_init and (not args.user_elf or args.keys or args.mouse or args.interactive):
        ap.error("--as-init requires --user-elf and powers off before the interactive console")
    if args.serial_stdio and not args.action and not args.as_init:
        args.interactive = True
    if args.user_elf:
        if (args.action or args.nvme_disk or args.sata_disk not in (None, "@default")
                or (args.nvme and args.sata_disk)):
            ap.error("--user-elf needs one disposable disk and no ACPI action")
        try:
            with open(args.user_elf, "rb") as source:
                program = source.read(mkuser.MAX_USER_IMAGE + 1)
            if len(program) > mkuser.MAX_USER_IMAGE:
                raise ValueError("user ELF exceeds the boot fixture file limit")
            mkuser.validate_user_elf(program, args.user_elf)
            shell = os.path.join(ROOT, "build", "user", "SH.ELF")
            app = None
            if os.path.isfile(shell) and os.path.samefile(args.user_elf, shell):
                path = os.path.join(os.path.dirname(shell), "MYAPP.ELF")
                with open(path, "rb") as source:
                    app = source.read(mkuser.MAX_USER_IMAGE + 1)
                mkuser.validate_user_elf(app, path)
            elif args.shell_test:
                ap.error("--shell-test requires build/user/SH.ELF")
            fixture = os.path.join(ROOT, "build", "user", "DISK.ELF")
            exec_target = None
            if not args.as_init and os.path.isfile(fixture) and os.path.samefile(args.user_elf, fixture):
                child = os.path.join(os.path.dirname(fixture), "EXEC.ELF")
                with open(child, "rb") as source:
                    exec_target = source.read(mkuser.MAX_USER_IMAGE + 1)
                mkuser.validate_user_elf(exec_target, child)
            # Keep the directory alive until QEMU has released the image.
            program_dir = tempfile.TemporaryDirectory(dir=RUN_DIR, prefix="elf-")
            disk = os.path.join(program_dir.name, "program.img")
            mkdisk.create_program_disk(disk, "mbr" if args.sata_disk else "gpt", program, init=args.as_init,
                                       exec_target=exec_target, app=app)
        except (OSError, ValueError) as error:
            ap.error(str(error))
        if args.sata_disk:
            args.sata_disk = disk
        else:
            args.nvme_disk = disk
        target = "INIT" if args.as_init else "HELLO"
        print(f"[run] {args.user_elf} -> /BIN/{target}.ELF ({len(program)} bytes)")
    if args.nvme_disk:
        args.nvme = True
    if sum(bool(x) for x in (args.iso, args.usb_iso, args.hdd_iso)) > 1:
        sys.exit("--iso, --usb-iso and --hdd-iso are mutually exclusive")
    if args.bios and not (args.usb_iso or args.hdd_iso):
        args.iso = True
    if args.initrd_case:
        if args.action != "initrd" or args.user_elf:
            ap.error("--initrd-case requires --action initrd and no --user-elf")
        if args.usb_iso or args.hdd_iso:
            ap.error("--initrd-case boots a private custom ISO via --iso")
        args.iso = True
    if args.usb_iso and args.no_xhci:
        sys.exit("--usb-iso needs the qemu-xhci controller (drop --no-xhci)")
    if args.hdd_iso and args.sata_disk:
        sys.exit("--hdd-iso and --sata-disk both use the AHCI ide.0 port")
    if args.no_xhci and (args.usb_kbd or args.usb_mouse):
        sys.exit("--usb-kbd/--usb-mouse need the qemu-xhci controller (drop --no-xhci)")
    result = {
        "firmware": "bios" if args.bios else "uefi",
        "iso": bool(args.iso),
        "usb_iso": bool(args.usb_iso),
        "hdd_iso": bool(args.hdd_iso),
        "action": args.action,
        "irq_arg": args.irq,
        "x2apic_arg": bool(args.x2apic),
        "mem": args.mem,
        "usb_kbd": bool(args.usb_kbd),
        "usb_mouse": bool(args.usb_mouse),
        "no_ps2": bool(args.no_ps2),
        "mouse": bool(args.mouse),
        "nvme": bool(args.nvme),
        "sata": bool(args.sata_disk),
        "qemu_exit": None,
        "ready": False,
        "initrd_shell": False,
        "keys_ok": True,
        "mouse_ok": True,
        "key_events": [],
        "mouse_events": [],
        "screen_diff": None,
        "mouse_diff": None,
        "report": {},
    }

    for path in (LOADER_EFI, KERNEL_ELF):
        if not os.path.isfile(path):
            sys.exit(f"missing build artifact: {path}\n(run `cargo build --release` first)")
    if not os.path.isfile(args.qemu):
        sys.exit(f"missing QEMU: {args.qemu}")
    os.makedirs(RUN_DIR, exist_ok=True)

    hybrid = args.usb_iso or args.hdd_iso
    case_stage = None
    if args.initrd_case:
        case_stage = tempfile.TemporaryDirectory(dir=RUN_DIR, prefix="initrd-case-")
        img = build_initrd_case_iso(args.initrd_case, case_stage.name)
    else:
        img = pack_image(iso=args.iso or hybrid)
    if not args.iso and not hybrid:
        pass  # pack_image already printed the image path

    serial_log = os.path.join(RUN_DIR, "serial.log")
    # Truncate in place instead of removing: the QEMU chardev overwrites the
    # file anyway, and in-place truncation keeps the runner idempotent without
    # issuing a filesystem delete for every scenario.
    with open(serial_log, "wb"):
        pass

    cmd = [
        args.qemu,
        "-machine", "q35",
        "-m", args.mem,
        "-smp", "1",
        "-no-reboot",
    ]
    cpu = "qemu64,+smep,+smap"
    if args.x2apic:
        cpu += ",+x2apic"
    cmd += ["-cpu", cpu]
    if args.irq != "auto":
        cmd += ["-fw_cfg", f"name=opt/snakeos/mode,string={args.irq}"]
    if args.action or args.user_elf:
        action = args.action or ("init" if args.as_init else "elf")
        cmd += ["-fw_cfg", f"name=opt/snakeos/action,string={action}"]
    if args.no_ps2:
        cmd += ["-fw_cfg", "name=opt/snakeos/ps2,string=none"]
    # Raw user output intentionally omits the [user] tag that keeps user bytes
    # from being parsed as report keys; only enable it when no automated shell
    # or action assertions will run.
    raw_serial = args.serial_stdio and not (
        args.action or args.user_elf or args.keys or args.shell_test or args.tty_test
    )
    if raw_serial:
        cmd += ["-fw_cfg", "name=opt/snakeos/serial,string=raw"]
    if args.bios:
        print("[run] firmware: SeaBIOS (legacy BIOS boot, El Torito no-emulation)")
    else:
        vars_src = os.path.join(OVMF_DIR, "vars.fd")
        code_fd = os.path.join(OVMF_DIR, "code.fd")
        vars_fd = os.path.join(RUN_DIR, "OVMF_VARS.fd")
        shutil.copyfile(vars_src, vars_fd)
        print("[run] firmware: OVMF (UEFI boot)")
        cmd += [
            "-drive", f"if=pflash,format=raw,readonly=on,file={code_fd}",
            "-drive", f"if=pflash,format=raw,file={vars_fd}",
        ]
    if args.usb_iso:
        print("[run] boot medium: USB mass storage on xhci.0 (hybrid ISO)")
        cmd += ["-drive", f"id=usbiso,if=none,format=raw,file={img},snapshot=on"]
    elif args.hdd_iso:
        # snapshot=on: the kernel's AHCI self-test writes the last sector
        # (the backup GPT header) and restores it; the overlay keeps the
        # on-disk SnakeOS.iso pristine even if QEMU is killed mid-test.
        print("[run] boot medium: SATA disk on AHCI ide.0 (hybrid ISO)")
        cmd += [
            "-drive", f"id=hdd0,if=none,format=raw,file={img},snapshot=on",
            "-device", "ide-hd,drive=hdd0,bus=ide.0,bootindex=0",
        ]
    elif args.iso:
        # Attach the ISO as a CD-ROM on the q35 AHCI controller.
        cmd += [
            "-drive", f"id=cd0,if=none,media=cdrom,format=raw,file={img}",
            "-device", "ide-cd,drive=cd0,bootindex=0",
        ]
    else:
        cmd += [
            "-drive", f"id=esp,if=none,format=raw,file={img},snapshot=on",
            "-device", "virtio-blk-pci,drive=esp,bootindex=0",
        ]
    cmd += [
        "-vga", "std",
        # QEMU edu device: MSI self-test target (1234:11e8, BAR0 1 MiB MMIO,
        # IRQ raise/ack registers); also used by the stage 4d DMA self-test.
        "-device", "edu",
        "-net", "none",
        "-chardev", f"file,id=com1,path={serial_log}",
        "-serial", "chardev:com1",
        "-monitor", f"tcp:127.0.0.1:{args.monitor_port},server,nowait",
    ]
    if not args.no_xhci:
        # xHCI controller; USB HID devices are only attached on request so the
        # default regression keeps exercising the PS/2-only path.
        cmd += ["-device", "qemu-xhci,id=xhci"]
        if args.usb_iso:
            cmd += ["-device", "usb-storage,drive=usbiso,bus=xhci.0,bootindex=0"]
        if args.usb_kbd:
            cmd += ["-device", "usb-kbd,bus=xhci.0"]
        if args.usb_mouse:
            cmd += ["-device", "usb-mouse,bus=xhci.0"]
    if args.nvme:
        # Raw NVMe namespace for the stage 6a block driver (identify + read/
        # write/flush self-test), the stage 6c partition scan and the stage 6d
        # FAT32 volume. The default image is created as a 16 MiB GPT disk with
        # a FAT32 data partition (HELLO.TXT + DOCS/README.TXT); a custom
        # --nvme-disk image is never formatted.
        nvme_path = args.nvme_disk or os.path.join(BUILD, "nvme.img")
        if args.nvme_disk is None:
            action = mkdisk.ensure_disk(nvme_path, "gpt")
            print(f"[run] nvme: {nvme_path} ({os.path.getsize(nvme_path) // 1024} KiB, gpt+fat32, {action})")
        else:
            if not os.path.exists(nvme_path):
                with open(nvme_path, "wb") as f:
                    f.truncate(16 * 1024 * 1024)
            print(f"[run] nvme: {nvme_path} ({os.path.getsize(nvme_path) // 1024} KiB)")
        cmd += [
            "-drive", f"id=nvme0,if=none,format=raw,file={nvme_path}",
            "-device", "nvme,drive=nvme0,serial=snakeos",
        ]
    if args.sata_disk:
        # Raw SATA disk on the q35 AHCI controller (stage 6b): port 0
        # (ide.0) is free in every mode; the boot CD-ROM uses ide.2. The
        # default image is created as a 16 MiB MBR disk with a FAT32 data
        # partition (stage 6d); a custom PATH image is never formatted.
        if args.sata_disk == "@default":
            sata_path = os.path.join(RUN_DIR, "saves.img") if args.action == "initrd" else os.path.join(BUILD, "sata.img")
            action = mkdisk.ensure_disk(sata_path, "mbr")
            print(f"[run] sata: {sata_path} ({os.path.getsize(sata_path) // 1024} KiB, mbr+fat32, {action})")
        else:
            sata_path = args.sata_disk
            if not os.path.exists(sata_path):
                with open(sata_path, "wb") as f:
                    f.truncate(16 * 1024 * 1024)
            print(f"[run] sata: {sata_path} ({os.path.getsize(sata_path) // 1024} KiB)")
        cmd += [
            "-drive", f"id=sata0,if=none,format=raw,file={sata_path}",
            "-device", "ide-hd,drive=sata0,bus=ide.0",
        ]
    if args.initrd_case == "two-media":
        other = os.path.join(RUN_DIR, "second.iso")
        cmd += ["-drive", f"id=cd1,if=none,media=cdrom,format=raw,file={other}",
                "-device", "ide-cd,bus=ide.1,drive=cd1,bootindex=3"]
    for spec in args.extra_device:
        cmd += ["-device", spec]
    cmd += ["-display", "sdl"] if args.gui else ["-display", "none"]
    print("[run] " + " ".join(cmd))
    proc = subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    relay = None
    if args.serial_stdio:
        relay = SerialRelay(serial_log, sys.__stdout__.buffer)
        relay.start()
        print("[run] serial-stdio: streaming COM1 to this terminal", flush=True)
    ok = False
    keys_ok = True
    mouse_ok = True
    mon = None
    input_relay = None
    expected_source = "BIOS" if args.bios else "UEFI"
    timeout = args.timeout if args.timeout > 0 else (
        240.0 if args.action == "initrd" else (120.0 if args.action else 300.0)
    )
    stall_timeout = args.stall_timeout
    if args.interactive and args.user_elf and not args.timeout:
        timeout, stall_timeout = float("inf"), 0
    if (args.action and args.action != "initrd") or args.as_init:
        # ACPI shutdown/reset test: the kernel powers off or resets right after
        # init; QEMU should exit cleanly (ACPI powerdown -> exit code 0).
        try:
            rc = proc.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            rc = None
            proc.kill()
            proc.wait()
        if relay is not None:
            relay.close()
        data = ""
        if os.path.exists(serial_log):
            data = open(serial_log, "rb").read().decode("utf-8", "replace")
        rep, _, _ = parse_reports(data)
        expected_action = "poweroff" if args.as_init else args.action
        saw = rep.get("acpi.action") == expected_action
        result["qemu_exit"] = rc
        result["report"] = rep
        print(f"[run] ACPI {expected_action}: qemu exit={rc}, reported={'yes' if saw else 'no'}")
        if os.path.exists(serial_log) and relay is None:
            print("---- serial.log ----")
            print(data)
            print("--------------------")
        if proc.stderr is not None:
            err = proc.stderr.read().decode("utf-8", "replace").strip()
            if err:
                print("[qemu stderr]", err[:2000])
        write_summary(result)
        if rc == 0 and saw:
            if args.as_init:
                if (rep.get("boot.source") != expected_source or rep.get("boot.post_action") != "4"
                        or rep.get("user.disk.bytes") != str(len(program))
                        or rep.get("user.disk") != "ok" or "kernel.ready" in rep):
                    sys.exit("[run] PID 1 did not start as requested")
                status = rep.get("user.init.status")
                print(f"[run] PID 1 status={status}")
                if status != "0":
                    sys.exit(1)
            return
        print("[run] FAILED: ACPI action test")
        sys.exit(1)
    initrd_mode = args.action == "initrd"
    initrd_interactive_done = False
    initrd_powered_off = False
    resident_shell_ok = False
    shell_prompt = "snakeos:" if raw_serial else "[user] snakeos:"
    try:
        started = time.time()
        deadline = started + timeout
        ready_at = None
        saw_ready = False
        rep = {}
        fatal = False
        stalled = False
        timed_out = False
        last_size = -1
        last_progress = started
        while True:
            now = time.time()
            if now >= deadline:
                timed_out = True
                break
            if proc.poll() is not None:
                if initrd_mode and os.path.exists(serial_log):
                    data = open(serial_log, "rb").read().decode("utf-8", "replace")
                    rep, _, _ = parse_reports(data)
                    if rep.get("initrd.pid1") == "ok" and proc.returncode == 0:
                        initrd_powered_off = True
                        ok = True
                if initrd_powered_off:
                    print(f"[run] initrd PID 1 verify passed; QEMU ACPI poweroff exit={proc.returncode}")
                else:
                    print(f"[run] QEMU exited early with code {proc.returncode}")
                break
            if os.path.exists(serial_log):
                size = os.path.getsize(serial_log)
                if size != last_size:
                    last_size = size
                    last_progress = now
                data = open(serial_log, "rb").read().decode("utf-8", "replace")
                rep, _, _ = parse_reports(data)
                if args.shell_test and mon is None and "[user] snakeos:" in data:
                    mon = Monitor(args.monitor_port)
                    check_shell(mon, serial_log)
                if args.tty_test and mon is None and "[user] Type a line, then press Enter:" in data:
                    mon = Monitor(args.monitor_port)
                    check_tty_erase(mon)
                    for key in ("shift-a", "b", "ret"):
                        mon.cmd(f"sendkey {key}")
                if (args.resident_shell and not resident_shell_ok
                        and shell_prompt in data and rep.get("boot.source") == expected_source):
                    if mon is None:
                        mon = Monitor(args.monitor_port)
                    if not args.interactive or args.keys:
                        check_resident_shell(mon, serial_log)
                        if args.keys:
                            # The resident Shell owns input. Check translated
                            # escape sequences do not pollute command text.
                            for key in ("left", "up", "down", "right"):
                                mon.cmd(f"sendkey {key}")
                            send_line(mon, "echo keysok")
                            expect_user(serial_log, b"keysok")
                            expect_user(serial_log, b"snakeos:", 5)
                            print("[run] shell keyboard check passed")
                    resident_shell_ok = True
                    ok = True
                    break
                if (initrd_mode and args.initrd_case is None and not initrd_interactive_done
                        and "[user] snakeos:" in data):
                    if mon is None:
                        mon = Monitor(args.monitor_port)
                    check_initrd_shell(mon, serial_log, args)
                    initrd_interactive_done = True
                if initrd_mode and rep.get("initrd.pid1") == "ok":
                    try:
                        rc = proc.wait(timeout=20)
                    except subprocess.TimeoutExpired:
                        rc = None
                    initrd_powered_off = rc == 0
                    ok = initrd_powered_off
                    print(f"[run] initrd PID 1 reported ok; QEMU exit={rc}")
                    break
                if rep.get("kernel.ready") == "1" and rep.get("boot.source") == expected_source and ready_at is None:
                    ready_at = now
                    ok = True
                    print(f"[run] kernel reached diagnostic console after {ready_at - started:.1f}s")
                    break
                if rep.get("kernel.ready") == "1" and rep.get("boot.source") != expected_source:
                    saw_ready = True
                # Fast-fail: a panic/fatal marker means the run will never
                # reach the diagnostic console; stop waiting for the full timeout.
                if "[kernel] FATAL:" in data or "!!! PANIC !!!" in data:
                    fatal = True
                    print("[run] kernel reported a fatal error; stopping early")
                    break
            # Fast-fail: a boot that stopped producing serial output (e.g. a
            # deadlock) should not sit until the safety ceiling.
            if stall_timeout > 0 and now - last_progress > stall_timeout:
                stalled = True
                print(f"[run] no serial output progress for {stall_timeout:.0f}s; stopping early")
                break
            time.sleep(0.05)
        if saw_ready and not ok:
            print(f"[run] kernel reached diagnostic console but reported boot.source={rep.get('boot.source')!r}, expected {expected_source!r}")
        if fatal and not ok:
            pass  # serial tail is printed below

        if ok and not initrd_powered_off:
            # The kernel stops on the boot-log console (Linux tty style) and
            # waits for Enter before enabling input diagnostics; send one through the
            # monitor, exactly like a user pressing Enter on a real machine.
            if mon is None:
                mon = Monitor(args.monitor_port)
            if not args.console and not args.resident_shell:
                mon.cmd("sendkey ret")
                time.sleep(0.3)
            else:
                print("[run] boot console left on screen" if args.console else "[run] resident shell left running on console")

        if ok and not initrd_powered_off and not args.no_capture:
            time.sleep(0.9)
            if mon is None:
                mon = Monitor(args.monitor_port)
            ppm1 = os.path.join(RUN_DIR, "screen-1.ppm")
            mon.cmd(f"screendump {ppm1}")
            for _ in range(40):
                if os.path.exists(ppm1) and os.path.getsize(ppm1) > 1024:
                    break
                time.sleep(0.05)
            if os.path.exists(ppm1):
                w, h = ppm2png.convert(ppm1, os.path.join(RUN_DIR, "screen-1.png"))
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
                ppm2 = os.path.join(RUN_DIR, "screen-2.ppm")
                mon.cmd(f"screendump {ppm2}")
                for _ in range(40):
                    if os.path.exists(ppm2) and os.path.getsize(ppm2) > 1024:
                        break
                    time.sleep(0.05)
                if os.path.exists(ppm2):
                    ppm2png.convert(ppm2, os.path.join(RUN_DIR, "screen-2.png"))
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
                ppm3 = os.path.join(RUN_DIR, "screen-3.ppm")
                mon.cmd(f"screendump {ppm3}")
                for _ in range(40):
                    if os.path.exists(ppm3) and os.path.getsize(ppm3) > 1024:
                        break
                    time.sleep(0.05)
                base_ppm = os.path.join(RUN_DIR, "screen-2.ppm") if args.keys and not args.resident_shell else ppm1
                if os.path.exists(ppm3) and os.path.exists(base_ppm):
                    ppm2png.convert(ppm3, os.path.join(RUN_DIR, "screen-3.png"))
                    w3, h3, mchanged = screen_diff(base_ppm, ppm3)
                    result["mouse_diff"] = mchanged
                    print(f"[run] screen-3.png {w3}x{h3}, mouse pixels changed: {mchanged}")
        if ok and not initrd_powered_off and args.interactive:
            # Keep the interactive loop outside the `not no_capture` block:
            # --serial-stdio forces no_capture to skip screenshots, but must
            # still start SerialInput and stay alive until the user quits.
            if args.serial_stdio:
                input_relay = SerialInput(mon)
                input_relay.start()
                print(
                    "[run] serial-stdio: COM1 is streaming here; typed keys go to the guest keyboard.\n"
                    "[run] Press Ctrl-] to close QEMU.",
                    flush=True,
                )
            else:
                print(
                    "[run] QEMU is still running in the interactive window.\n"
                    "[run] Close the window (or press Ctrl+C here) when you are done.",
                    flush=True,
                )
            while proc.poll() is None:
                time.sleep(0.2)
            print(f"[run] QEMU closed (exit code {proc.returncode})")
    except KeyboardInterrupt:
        print("\n[run] interrupted, closing QEMU...")
    finally:
        if input_relay is not None:
            input_relay.close()
        if proc.poll() is None:
            if mon is not None:
                try:
                    mon.cmd("quit")
                except OSError:
                    pass
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
        if relay is not None:
            relay.close()
        if mon is not None:
            mon.close()
        if proc.stderr is not None:
            err = proc.stderr.read().decode("utf-8", "replace").strip()
            if err:
                print("[qemu stderr]", err[:2000])

    if os.path.exists(serial_log):
        data = open(serial_log, "rb").read().decode("utf-8", "replace")
        rep, key_events, mouse_events = parse_reports(data)
        result["report"] = rep
        if not result["key_events"]:
            result["key_events"] = key_events
        if not result["mouse_events"]:
            result["mouse_events"] = mouse_events
        if relay is None:
            print("---- serial.log ----")
            print(data)
            print("--------------------")
    result["qemu_exit"] = proc.returncode
    result["ready"] = bool(ok)
    result["initrd_shell"] = bool(initrd_powered_off)
    result["resident_shell"] = bool(resident_shell_ok)
    result["keys_ok"] = bool(keys_ok)
    result["mouse_ok"] = bool(mouse_ok)
    write_summary(result)
    if args.resident_shell and not resident_shell_ok:
        sys.exit("[run] FAILED: resident shell did not start (boot.recovery fallback or failure)")
    if not ok:
        if stalled:
            print(f"[run] FAILED: kernel did not reach the diagnostic console (no serial output progress for {stall_timeout:.0f}s)")
        elif timed_out:
            print(f"[run] FAILED: kernel did not reach the diagnostic console within the {timeout:.0f}s safety ceiling")
        else:
            print("[run] FAILED: kernel did not reach the diagnostic console")
        sys.exit(1)
    if args.user_elf:
        report = result["report"]
        if (report.get("user.disk") != "ok"
                or report.get("user.disk.bytes") != str(len(program))
                or report.get("boot.post_action") != "3"):
            sys.exit("[run] disk ELF did not run; check the mounted volume and ELF layout")
        status = report.get("user.disk.status")
        print(f"[run] disk ELF status={status}")
        if status != "0":
            sys.exit(1)
    if not keys_ok:
        print("[run] FAILED: keyboard events were not decoded by the kernel")
        sys.exit(1)
    if not mouse_ok:
        print("[run] FAILED: mouse events were not decoded by the kernel")
        sys.exit(1)


if __name__ == "__main__":
    main()
