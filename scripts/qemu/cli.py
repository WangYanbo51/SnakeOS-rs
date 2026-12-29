import argparse

from . import DEFAULT_QEMU, MON_PORT
from .profiles import BOOT_MODES


def parser():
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
            "      Production kernel: verify it mounts initramfs and reaches snakeos:/$.\n"
            "  py -3.15 scripts/run-qemu.py --resident-shell --serial-stdio\n"
            "      Stream COM2 live to this terminal, type into the guest shell, Ctrl-] quits.\n"
            "  py -3.15 scripts/run-qemu.py --resident-shell --gui --interactive\n"
            "      Open a QEMU window and stay until it is closed (or Ctrl+C).\n"
            "  py -3.15 scripts/run-qemu.py --bios --iso --keys\n"
            "      Legacy SeaBIOS boot from ISO-9660 with screenshot key verification.\n"
            "  py -3.15 scripts/run-qemu.py --prepare-images\n"
            "      Only stage and pack esp.img + SnakeOS.iso from the current target artifacts.\n"
            "  py -3.15 scripts/run-qemu.py --boot live --bios\n"
            "      Production read-only Live image (build/SnakeOS.iso) via SeaBIOS CD-ROM.\n"
            "  py -3.15 scripts/run-qemu.py --boot persistent --gui --interactive\n"
            "      Persistent root: build/SnakeOS-root.iso + build/root.img on NVMe.\n"
            "  py -3.15 scripts/run-qemu.py --boot source --serial-stdio\n"
            "      Source volume: build/SnakeOS-source.iso + build/rust-source.img on NVMe.\n"
            "  py -3.15 scripts/run-qemu.py --boot saves --gui --interactive\n"
            "      Writable saves: build/SnakeOS-saves.iso + build/nvme.img on NVMe.\n\n"
            "Notes:\n"
            "  scripts\\run.ps1 opens the boot menu. Select dev to build from source.\n"
            "  build/SnakeOS.iso and esp.img are cached by content hash; --run-dir DIR keeps\n"
            "  serial.log / report.json / screenshots in DIR instead of build/.\n"
            "  --boot MODE boots the prebuilt make-iso.ps1 ISO for that mode (it verifies the\n"
            "  kernel feature flags inside it) and keeps artifacts in build/boot-<mode>/."
        ),
    )
    ap.add_argument("--gui", action="store_true", help="show the default QEMU window")
    ap.add_argument("--display", choices=("auto", "gtk", "sdl"), default="auto",
                    help="window backend for --gui (auto matches direct QEMU invocation)")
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
        "--boot",
        choices=BOOT_MODES,
        default=None,
        metavar="MODE",
        help="named boot profile that picks the ISO, NVMe disk and expected kernel state "
             "itself: live = build/SnakeOS.iso (read-only production, initramfs root), "
             "login = build/SnakeOS-login.iso (login prompt), "
             "persistent = build/SnakeOS-root.iso + build/root.img, "
             "source = build/SnakeOS-source.iso + build/rust-source.img, "
             "saves = build/SnakeOS-saves.iso + build/nvme.img (writable /mnt/SAVES). "
             "Boots the CD-ROM via UEFI by default (--bios for SeaBIOS), expects the "
             "resident shell and keeps artifacts in build/boot-<mode>/",
    )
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
        "--rdrand", action="store_true", help="expose RDRAND to the guest CPU",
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
        help="stream raw COM2 user output (COM1 retains tagged logs) and forward typed "
             "keys to the guest keyboard (via the monitor); implies --interactive "
             "unless an action runs; Ctrl+C goes to the guest, Ctrl-] quits",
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
    return ap
