"""Production ISO selection, data disks and boot verification."""
import os
from pathlib import Path
import struct

from . import BUILD, build_info
import mkdisk

# Named boot profiles for `--boot MODE`. Each one selects the prebuilt ISO from
# make-iso.ps1, the NVMe disk, the kernel feature flags that must be inside the
# ISO, and the kernel reports that must show up once the resident shell starts.
BOOT_MODES = {
    "live": {
        "what": "read-only Live production",
        "iso": "SnakeOS.iso",
        "flags": 0,
        "build": r".\scripts\make-iso.ps1",
        "root": "initramfs",
        "mode": "read-only",
    },
    "login": {
        "what": "Live with login",
        "iso": "SnakeOS-login.iso",
        "flags": 0,
        "build": r".\scripts\make-iso.ps1 -Accounts build\accounts.db",
        "root": "initramfs",
        "mode": "read-only",
    },
    "persistent": {
        "what": "persistent root",
        "iso": "SnakeOS-root.iso",
        "flags": 8,
        "build": r".\scripts\make-iso.ps1 -PersistentRoot",
        "root": "persistent",
        "disk": "root.img",
    },
    "source": {
        "what": "source volume",
        "iso": "SnakeOS-source.iso",
        "flags": 4,
        "build": r".\scripts\make-iso.ps1 -EnableSource",
        "root": "initramfs",
        "source": "mounted",
        "disk": "rust-source.img",
    },
    "saves": {
        "what": "writable FAT32 saves",
        "iso": "SnakeOS-saves.iso",
        "flags": 2,
        "build": r".\scripts\make-iso.ps1 -EnableSaves",
        "root": "initramfs",
        "mode": "read-write",
        "runtime": "mounted",
        "disk": "nvme.img",
    },
}

FLAG_NAMES = ((1, "selftest"), (2, "disk-write"), (4, "source-write"), (8, "persistent-root"))


def flag_text(flags):
    names = [name for bit, name in FLAG_NAMES if flags & bit]
    return "+".join(names) if names else "none"


def check_boot_iso(mode, ap):
    """Return the prebuilt ISO for MODE after checking its kernel feature flags."""
    spec = BOOT_MODES[mode]
    path = os.path.join(BUILD, spec["iso"])
    if not os.path.isfile(path):
        ap.error(f"--boot {mode}: missing {path}; build it with {spec['build']}")
    try:
        with open(path, "rb") as f:
            image = f.read()
        flags = build_info.features(build_info.iso_kernel(image))
        if mode == "login":
            import mkaccounts
            import mkinitramfs
            entries = mkinitramfs.parse(build_info.iso_file(image, b"INITRD.IMG;1"))
            mkaccounts.validate(entries.get(".accounts") or b"")
    except (OSError, ValueError, IndexError, struct.error) as error:
        ap.error(f"--boot {mode}: invalid ISO {spec['iso']}: {error}")
    if flags != spec["flags"]:
        ap.error(
            f"--boot {mode}: {spec['iso']} contains a [{flag_text(flags)}] kernel, "
            f"expected [{flag_text(spec['flags'])}]; rebuild it with {spec['build']}"
        )
    return path


def prepare_boot_disk(args, ap):
    """Pick the NVMe disk for the boot profile, creating a missing default one."""
    spec = BOOT_MODES[args.boot]
    default = spec.get("disk")
    disk = args.nvme_disk
    if disk is None and default:
        disk = os.path.join(BUILD, default)
        if args.boot == "persistent" and not os.path.isfile(disk):
            import mkroot
            mkroot.build(Path(disk))
            print(f"[run] persistent root: created {disk} (64 MiB journal)")
        elif args.boot == "source" and not os.path.isfile(disk):
            ap.error(
                f"--boot source: missing {disk}; import a Rust source tree first "
                "(python tools/mksource.py <rustc-sysroot>/lib/rustlib/src/rust build/rust-source.img)"
            )
        elif args.boot == "saves" and not os.path.exists(disk):
            action = mkdisk.ensure_disk(disk, "gpt")
            print(f"[run] saves disk: {disk} ({os.path.getsize(disk) // 1024} KiB, gpt+fat32, {action})")
    elif disk is not None and not os.path.isfile(disk):
        ap.error(f"--boot {args.boot}: missing disk image {disk}")
    return disk


def boot_report_problem(mode, rep):
    """Return a message when the booted kernel did not reach the mode's state."""
    spec = BOOT_MODES[mode]
    if rep.get("fs.root") != spec["root"]:
        fallback = rep.get("fs.root_fallback")
        hint = f" (fallback: {fallback})" if fallback else ""
        return f"expected fs.root={spec['root']}, got {rep.get('fs.root')!r}{hint}"
    if "mode" in spec and rep.get("fs.runtime.mode") != spec["mode"]:
        return f"expected fs.runtime.mode={spec['mode']}, got {rep.get('fs.runtime.mode')!r}"
    if "source" in spec and rep.get("fs.source") != spec["source"]:
        return "source volume not mounted (fs.source missing); check the NVMe source image"
    if "runtime" in spec and rep.get("fs.runtime") != spec["runtime"]:
        return "no FAT32 data volume for /mnt/SAVES (fs.runtime is not mounted)"
    return None
