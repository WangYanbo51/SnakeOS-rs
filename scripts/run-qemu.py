#!/usr/bin/env python3
"""Run SnakeOS-rs under QEMU: build the disk/ISO image, boot, probe, capture.

Usage: run-qemu.py [--gui] [--timeout SEC] [--no-capture] [--qemu PATH]
                   [--iso] [--usb-iso] [--hdd-iso] [--bios] [--keys] [--mouse]
                   [--interactive] [--irq auto|legacy|apic] [--action poweroff|reboot]
                   [--usb-kbd] [--usb-mouse] [--no-ps2] [--no-xhci]
                   [--nvme] [--nvme-disk PATH] [--sata-disk [PATH]]
                   [--extra-device SPEC] [--mem SIZE] [--x2apic]

Storage disks (default images are 16 MiB; see tools/mkdisk.py):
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
     for screendump/sendkey,
  4. waits until the kernel prints its "entering demo loop" line (or timeout),
  5. takes two screenshots (before/after simulated arrow keys), converts them
     to PNG and checks that the play-field pixels actually changed.

Exit code 0 only if the kernel reached the demo loop.
"""
import argparse
import os
import shutil
import socket
import subprocess
import sys
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "tools"))

import mkdisk  # noqa: E402
import mkfat  # noqa: E402
import mkiso  # noqa: E402
import ppm2png  # noqa: E402

LOADER_EFI = os.path.join(ROOT, "build", "target", "x86_64-unknown-uefi", "release", "snake-loader.efi")
KERNEL_ELF = os.path.join(ROOT, "build", "target", "x86_64-unknown-none", "release", "snake-kernel")
OVMF_DIR = os.path.join(ROOT, ".tools", "ovmf", "edk2-stable202611-r1-bin", "x64")
DEFAULT_QEMU = os.path.join(ROOT, ".tools", "qemu", "mingw64", "bin", "qemu-system-x86_64.exe")
BUILD = os.path.join(ROOT, "build")
READY_MARK = b"entering demo loop"
MON_PORT = 45555


class Monitor:
    def __init__(self, port):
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
        self.sock.sendall(line.encode() + b"\n")
        time.sleep(0.15)
        return self._drain().decode("utf-8", "replace")

    def close(self):
        try:
            self.sock.close()
        except OSError:
            pass


def pack_image(iso=False):
    # Stage the two boot artifacts in place (overwrite); the staging directory
    # only ever holds these files, so no destructive wipe is needed.
    stage = os.path.join(BUILD, "esp")
    os.makedirs(os.path.join(stage, "EFI", "BOOT"), exist_ok=True)
    shutil.copyfile(LOADER_EFI, os.path.join(stage, "EFI", "BOOT", "BOOTX64.EFI"))
    shutil.copyfile(KERNEL_ELF, os.path.join(stage, "kernel.elf"))
    if iso:
        img = os.path.join(BUILD, "SnakeOS.iso")
        info = mkiso.build_iso(stage, img)
        print(
            f"[run] iso: {img} ({os.path.getsize(img) // 1024} KiB, "
            f"EFI image lba {info['esp_lba']}, BIOS image lba {info['bios_lba']}, "
            f"boot catalog lba {info['catalog_lba']}, hybrid GPT ESP lba "
            f"{info['esp_lba_512']} x 512 B)"
        )
        return img
    img = os.path.join(BUILD, "esp.img")
    mkfat.build(stage, img)
    return img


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
    path = os.path.join(BUILD, "report.json")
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


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--gui", action="store_true", help="show the QEMU window (needs a desktop)")
    ap.add_argument("--timeout", type=float, default=40.0)
    ap.add_argument("--mem", default="512M", help="guest RAM size passed to QEMU -m (e.g. 512M, 5G)")
    ap.add_argument("--qemu", default=DEFAULT_QEMU)
    ap.add_argument("--no-capture", action="store_true")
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
    ap.add_argument("--keys", action="store_true", help="send arrow keys and diff screenshots")
    ap.add_argument(
        "--console",
        action="store_true",
        help="keep the boot log console on screen instead of sending Enter to start the demo",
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
        choices=["poweroff", "reboot"],
        default=None,
        help="ask the kernel (via fw_cfg) to power off or reboot through ACPI "
             "right after init, then check that QEMU exits cleanly",
    )
    ap.add_argument(
        "--interactive",
        action="store_true",
        help="keep QEMU running after the kernel reaches the demo loop; wait until the window is closed or Ctrl+C",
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
    args = ap.parse_args()
    if args.nvme_disk:
        args.nvme = True
    if sum(bool(x) for x in (args.iso, args.usb_iso, args.hdd_iso)) > 1:
        sys.exit("--iso, --usb-iso and --hdd-iso are mutually exclusive")
    if args.bios and not (args.usb_iso or args.hdd_iso):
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
    os.makedirs(BUILD, exist_ok=True)

    hybrid = args.usb_iso or args.hdd_iso
    img = pack_image(iso=args.iso or hybrid)
    if not args.iso and not hybrid:
        print(f"[run] image: {img} ({os.path.getsize(img) // 1024} KiB)")

    serial_log = os.path.join(BUILD, "serial.log")
    if os.path.exists(serial_log):
        os.remove(serial_log)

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
    if args.action:
        cmd += ["-fw_cfg", f"name=opt/snakeos/action,string={args.action}"]
    if args.no_ps2:
        cmd += ["-fw_cfg", "name=opt/snakeos/ps2,string=none"]
    if args.bios:
        print("[run] firmware: SeaBIOS (legacy BIOS boot, El Torito no-emulation)")
    else:
        vars_src = os.path.join(OVMF_DIR, "vars.fd")
        code_fd = os.path.join(OVMF_DIR, "code.fd")
        vars_fd = os.path.join(BUILD, "OVMF_VARS.fd")
        shutil.copyfile(vars_src, vars_fd)
        print("[run] firmware: OVMF (UEFI boot)")
        cmd += [
            "-drive", f"if=pflash,format=raw,readonly=on,file={code_fd}",
            "-drive", f"if=pflash,format=raw,file={vars_fd}",
        ]
    if args.usb_iso:
        print("[run] boot medium: USB mass storage on xhci.0 (hybrid ISO)")
        cmd += ["-drive", f"id=usbiso,if=none,format=raw,file={img}"]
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
            "-drive", f"id=esp,if=none,format=raw,file={img}",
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
        "-monitor", f"tcp:127.0.0.1:{MON_PORT},server,nowait",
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
            sata_path = os.path.join(BUILD, "sata.img")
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
    for spec in args.extra_device:
        cmd += ["-device", spec]
    cmd += ["-display", "sdl"] if args.gui else ["-display", "none"]
    print("[run] " + " ".join(cmd))
    proc = subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    ok = False
    keys_ok = True
    mouse_ok = True
    mon = None
    expected_source = "BIOS" if args.bios else "UEFI"
    if args.action:
        # ACPI shutdown/reset test: the kernel powers off or resets right after
        # init; QEMU should exit cleanly (ACPI powerdown -> exit code 0).
        try:
            rc = proc.wait(timeout=args.timeout)
        except subprocess.TimeoutExpired:
            rc = None
            proc.kill()
            proc.wait()
        data = ""
        if os.path.exists(serial_log):
            data = open(serial_log, "rb").read().decode("utf-8", "replace")
        rep, _, _ = parse_reports(data)
        saw = rep.get("acpi.action") == args.action
        result["qemu_exit"] = rc
        result["report"] = rep
        print(f"[run] ACPI {args.action}: qemu exit={rc}, reported={'yes' if saw else 'no'}")
        if os.path.exists(serial_log):
            print("---- serial.log ----")
            print(data)
            print("--------------------")
        if proc.stderr is not None:
            err = proc.stderr.read().decode("utf-8", "replace").strip()
            if err:
                print("[qemu stderr]", err[:2000])
        write_summary(result)
        if rc == 0 and saw:
            return
        print("[run] FAILED: ACPI action test")
        sys.exit(1)
    try:
        deadline = time.time() + args.timeout
        ready_at = None
        saw_ready = False
        while time.time() < deadline:
            if proc.poll() is not None:
                print(f"[run] QEMU exited early with code {proc.returncode}")
                break
            if os.path.exists(serial_log):
                data = open(serial_log, "rb").read().decode("utf-8", "replace")
                rep, _, _ = parse_reports(data)
                if rep.get("kernel.ready") == "1" and rep.get("boot.source") == expected_source and ready_at is None:
                    ready_at = time.time()
                    ok = True
                    print(f"[run] kernel reached demo loop after {args.timeout - (deadline - ready_at):.1f}s")
                    break
                if rep.get("kernel.ready") == "1" and rep.get("boot.source") != expected_source:
                    saw_ready = True
            time.sleep(0.25)
        if saw_ready and not ok:
            print(f"[run] kernel reached demo loop but reported boot.source={rep.get('boot.source')!r}, expected {expected_source!r}")

        if ok:
            # The kernel stops on the boot-log console (Linux tty style) and
            # waits for Enter before entering the demo; send one through the
            # monitor, exactly like a user pressing Enter on a real machine.
            mon = Monitor(MON_PORT)
            if not args.console:
                mon.cmd("sendkey ret")
                time.sleep(0.4)
            else:
                print("[run] boot console left on screen (--console)")

        if ok and not args.no_capture:
            time.sleep(1.5)
            if mon is None:
                mon = Monitor(MON_PORT)
            ppm1 = os.path.join(BUILD, "screen-1.ppm")
            mon.cmd(f"screendump {ppm1}")
            for _ in range(40):
                if os.path.exists(ppm1) and os.path.getsize(ppm1) > 1024:
                    break
                time.sleep(0.1)
            if os.path.exists(ppm1):
                w, h = ppm2png.convert(ppm1, os.path.join(BUILD, "screen-1.png"))
                print(f"[run] screen-1.png {w}x{h}")
            if args.keys:
                # Drive the keyboard through the QEMU monitor (HMP sendkey is
                # routed to every keyboard, PS/2 and/or USB HID), then check
                # the kernel's serial log for the decoded key events.
                for k in ("left", "up", "down", "right"):
                    mon.cmd(f"sendkey {k}")
                    time.sleep(0.08)
                wanted = ("Left", "Up", "Down", "Right")
                key_events = []
                key_deadline = time.time() + 3.0
                while time.time() < key_deadline:
                    log_now = open(serial_log, "rb").read().decode("utf-8", "replace")
                    _, key_events, _ = parse_reports(log_now)
                    pressed_keys = {e["key"] for e in key_events if e["state"] == "down"}
                    if all(k in pressed_keys for k in wanted):
                        break
                    time.sleep(0.1)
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
                ppm2 = os.path.join(BUILD, "screen-2.ppm")
                mon.cmd(f"screendump {ppm2}")
                for _ in range(40):
                    if os.path.exists(ppm2) and os.path.getsize(ppm2) > 1024:
                        break
                    time.sleep(0.1)
                if os.path.exists(ppm2):
                    ppm2png.convert(ppm2, os.path.join(BUILD, "screen-2.png"))
                    w2, h2, changed = screen_diff(ppm1, ppm2)
                    result["screen_diff"] = changed
                    print(f"[run] screen-2.png {w2}x{h2}, pixels changed between shots: {changed}")
            if args.mouse:
                # Relative mouse moves + a left click through the monitor; HMP
                # routes them to every mouse (PS/2 and/or USB HID). Check the
                # decoded input.mouse reports and that the cursor pixels moved.
                for dx, dy in ((40, 25), (35, 30), (-15, 20), (25, 20)):
                    mon.cmd(f"mouse_move {dx} {dy}")
                    time.sleep(0.1)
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
                    time.sleep(0.1)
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
                ppm3 = os.path.join(BUILD, "screen-3.ppm")
                mon.cmd(f"screendump {ppm3}")
                for _ in range(40):
                    if os.path.exists(ppm3) and os.path.getsize(ppm3) > 1024:
                        break
                    time.sleep(0.1)
                base_ppm = os.path.join(BUILD, "screen-2.ppm") if args.keys else ppm1
                if os.path.exists(ppm3) and os.path.exists(base_ppm):
                    ppm2png.convert(ppm3, os.path.join(BUILD, "screen-3.png"))
                    w3, h3, mchanged = screen_diff(base_ppm, ppm3)
                    result["mouse_diff"] = mchanged
                    print(f"[run] screen-3.png {w3}x{h3}, mouse pixels changed: {mchanged}")
            if args.interactive:
                print(
                    "[run] QEMU is still running - play with the arrow keys / WASD in the QEMU window.\n"
                    "[run] Close the window (or press Ctrl+C here) when you are done.",
                    flush=True,
                )
                while proc.poll() is None:
                    time.sleep(0.2)
                print(f"[run] QEMU closed (exit code {proc.returncode})")
    except KeyboardInterrupt:
        print("\n[run] interrupted, closing QEMU...")
    finally:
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
        print("---- serial.log ----")
        print(data)
        print("--------------------")
    result["qemu_exit"] = proc.returncode
    result["ready"] = bool(ok)
    result["keys_ok"] = bool(keys_ok)
    result["mouse_ok"] = bool(mouse_ok)
    write_summary(result)
    if not ok:
        print("[run] FAILED: kernel did not reach the demo loop")
        sys.exit(1)
    if not keys_ok:
        print("[run] FAILED: keyboard events were not decoded by the kernel")
        sys.exit(1)
    if not mouse_ok:
        print("[run] FAILED: mouse events were not decoded by the kernel")
        sys.exit(1)


if __name__ == "__main__":
    main()
