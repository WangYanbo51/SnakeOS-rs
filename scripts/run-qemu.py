#!/usr/bin/env python3
"""Run SnakeOS-rs under QEMU: build the disk/ISO image, boot, probe, capture.

Usage: run-qemu.py [--gui] [--timeout SEC] [--no-capture] [--qemu PATH]
                   [--iso] [--bios] [--keys] [--interactive]

Firmware:
  default   OVMF (UEFI): pflash code + writable vars copy
  --bios    SeaBIOS (legacy BIOS): boots the ISO's El Torito floppy-emulation
            entry (BIOSBOOT.IMG: stage1 + stage2 + kernel), implies --iso

What it does
  1. stages target/.../snake-loader.efi as /EFI/BOOT/BOOTX64.EFI and
     target/.../snake-kernel as /kernel.elf,
  2. packs build/esp.img (FAT16, see tools/mkfat.py) or build/SnakeOS.iso
     (dual-boot ISO-9660, see tools/mkiso.py + tools/mkbios.py),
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

import mkfat  # noqa: E402
import mkiso  # noqa: E402
import ppm2png  # noqa: E402

LOADER_EFI = os.path.join(ROOT, "target", "x86_64-unknown-uefi", "release", "snake-loader.efi")
KERNEL_ELF = os.path.join(ROOT, "target", "x86_64-unknown-none", "release", "snake-kernel")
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
            f"boot catalog lba {info['catalog_lba']})"
        )
        return img
    img = os.path.join(BUILD, "esp.img")
    mkfat.build(stage, img)
    return img


def parse_reports(text):
    """Parse `[report] key=value` lines into (last-wins map, key-event list)."""
    rep = {}
    key_events = []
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
    return rep, key_events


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
    ap.add_argument("--bios", action="store_true", help="boot with SeaBIOS (legacy BIOS) instead of OVMF/UEFI; implies --iso")
    ap.add_argument("--keys", action="store_true", help="send arrow keys and diff screenshots")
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
    args = ap.parse_args()
    if args.bios:
        args.iso = True
    result = {
        "firmware": "bios" if args.bios else "uefi",
        "iso": bool(args.iso),
        "action": args.action,
        "irq_arg": args.irq,
        "x2apic_arg": bool(args.x2apic),
        "mem": args.mem,
        "qemu_exit": None,
        "ready": False,
        "keys_ok": True,
        "key_events": [],
        "screen_diff": None,
        "report": {},
    }

    for path in (LOADER_EFI, KERNEL_ELF):
        if not os.path.isfile(path):
            sys.exit(f"missing build artifact: {path}\n(run `cargo build --release` first)")
    if not os.path.isfile(args.qemu):
        sys.exit(f"missing QEMU: {args.qemu}")
    os.makedirs(BUILD, exist_ok=True)

    img = pack_image(iso=args.iso)
    if not args.iso:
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
    if args.bios:
        print("[run] firmware: SeaBIOS (legacy BIOS boot, El Torito floppy emulation)")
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
    if args.iso:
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
        # xHCI controller for the stage 5b driver skeleton. No USB devices are
        # attached by default; stages 5c/5d add usb-kbd/usb-mouse on xhci.0.
        cmd += ["-device", "qemu-xhci,id=xhci"]
    for spec in args.extra_device:
        cmd += ["-device", spec]
    cmd += ["-display", "sdl"] if args.gui else ["-display", "none"]
    print("[run] " + " ".join(cmd))
    proc = subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    ok = False
    keys_ok = True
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
        rep, _ = parse_reports(data)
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
                rep, _ = parse_reports(data)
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

        if ok and not args.no_capture:
            time.sleep(1.5)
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
                # Drive the PS/2 keyboard through the QEMU monitor, then check
                # the kernel's serial log for the decoded key events.
                for k in ("left", "up", "down", "right"):
                    mon.cmd(f"sendkey {k}")
                    time.sleep(0.08)
                wanted = ("Left", "Up", "Down", "Right")
                key_events = []
                key_deadline = time.time() + 3.0
                while time.time() < key_deadline:
                    log_now = open(serial_log, "rb").read().decode("utf-8", "replace")
                    _, key_events = parse_reports(log_now)
                    pressed_keys = {e["key"] for e in key_events if e["state"] == "down"}
                    if all(k in pressed_keys for k in wanted):
                        break
                    time.sleep(0.1)
                time.sleep(0.2)
                log_now = open(serial_log, "rb").read().decode("utf-8", "replace")
                _, key_events = parse_reports(log_now)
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
        rep, key_events = parse_reports(data)
        result["report"] = rep
        if not result["key_events"]:
            result["key_events"] = key_events
        print("---- serial.log ----")
        print(data)
        print("--------------------")
    result["qemu_exit"] = proc.returncode
    result["ready"] = bool(ok)
    result["keys_ok"] = bool(keys_ok)
    write_summary(result)
    if not ok:
        print("[run] FAILED: kernel did not reach the demo loop")
        sys.exit(1)
    if not keys_ok:
        print("[run] FAILED: keyboard events were not decoded by the kernel")
        sys.exit(1)


if __name__ == "__main__":
    main()
