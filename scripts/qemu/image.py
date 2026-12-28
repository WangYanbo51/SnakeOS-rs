import os
from pathlib import Path
import shutil
import struct
import sys
import tempfile

from . import BUILD, ROOT, KERNEL_ELF, LOADER_EFI
import mkuser
import mkfat
import mkiso
import mkinitramfs


def stage_initrd(stage):
    """Write `initrd.img` into the staging root (only when bytes change, so
    image freshness mtimes stay stable across parallel QEMU runs)."""
    user_dir = os.path.join(BUILD, "user")
    needed = [
        os.path.join(user_dir, name)
        for name in ("INITD.ELF", "SH.ELF", "MYAPP.ELF", "GFXTEST.ELF", "SNAKE.ELF", *mkuser.TOOL_ELFS)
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
            os.path.join(ROOT, "src", "bios", "stage2.ld"),
            os.path.join(ROOT, "src", "bios", "mbr.ld"),
            os.path.join(ROOT, "src", "boot-abi", "src", "lib.rs"),
            os.path.join(ROOT, "src", "bios", "src", "lib.rs"),
            os.path.join(ROOT, "src", "bios", "mbr", "src", "lib.rs"),
        ]
    # mkfat walks the staging tree, including any extra files.
    inputs.extend(str(p) for p in sorted(Path(stage).rglob("*")) if p.is_file())
    for path in inputs:
        data = Path(path).read_bytes()
        digest.update(os.path.relpath(path, ROOT).replace(os.sep, "/").encode() + b"\0")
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


def pack_custom_iso(stage_dir, run_dir):
    """Pack an ISO from an already-populated private staging dir into run_dir.

    Used by recovery scenarios that need a missing/corrupted/alternate
    initrd without touching shared `build/` boot images.
    """
    iso_out = os.path.join(run_dir, "case.iso")
    mkiso.build_iso(stage_dir, iso_out)
    return iso_out


def build_initrd_case_iso(case, stage_dir):
    """Fault-injection images stay in the per-run directory."""
    run_dir = os.path.dirname(stage_dir)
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
            with tempfile.TemporaryDirectory(dir=run_dir) as other:
                with open(os.path.join(other, "initrd.img"), "wb") as f:
                    f.write(mkinitramfs.build(entries))
                mkiso.build_iso(other, os.path.join(run_dir, "second.iso"))
        else:
            with open(os.path.join(stage_dir, "initrd.img"), "wb") as f:
                f.write(mkinitramfs.build(entries))
    image = pack_custom_iso(stage_dir, run_dir)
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
    # Stage the two boot artifacts in place (only when bytes differ).
    sync_file(LOADER_EFI, os.path.join(stage, "EFI", "BOOT", "BOOTX64.EFI"))
    sync_file(KERNEL_ELF, os.path.join(stage, "kernel.elf"))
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
