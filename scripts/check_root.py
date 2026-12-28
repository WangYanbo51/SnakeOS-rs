"""Exercise disposable root images. Run after make-iso.ps1 -PersistentRoot."""
import argparse
from pathlib import Path
import tempfile

from check_serial import session
from qemu import BUILD, KERNEL_ELF
from qemu.build_info import features
import mkdisk
import mkroot
import mksource
from source_tar import tree

OFF = ("log", b"[report] acpi.action=poweroff", b"")


def check(folder, port, case):
    work = folder / case
    work.mkdir()
    root = work / "root.img"
    sata = None
    if case == "multi":
        sata = work / "second.img"
        mkdisk.ensure_disk(str(root), "gpt")
        mkdisk.ensure_disk(str(sata), "mbr")
        report = session(work, port, "resident", True, [
            ("tty", b"snakeos:", b"cat /mnt/HELLO.TXT;cat /mnt2/HELLO.TXT\r"),
            ("twice", b"Hello from FAT32!", b"touch /mnt2/test\r"),
            ("tty", b"EROFS", b"shutdown\r"), OFF,
        ], disk=root, sata=sata, reboots=0)
        if report.get("fs.fat_count") != "2":
            raise RuntimeError("expected two FAT32 mounts")
        return
    if case == "shadow":
        # A disk cannot supply PID 1, the shell, or aliases for either.
        seed = work / "tree"
        for directory in ("BIN", "etc", "home"):
            (seed / directory).mkdir(parents=True)
        for path in ("init", "BIN/SH.ELF", "etc/locale"):
            (seed / path).write_bytes(b"invalid\n")
        mksource.pack(sorted(mksource.paths(seed)), root, 2, root=seed, magic=mksource.ROOT_MAGIC)
        before = root.read_bytes()
        report = session(work, port, "resident", False, [
            ("tty", b"SnakeOS sh - type help", b"cat /live/HELLO.TXT;locale\r"),
            ("tty", b"\r\nen_US\r\n", b"touch /etc/../BIN/no;echo bad > /live/init\r"),
            ("twice", b"EROFS", b"shutdown\r"), OFF,
        ], disk=root, reboots=0)
        if report.get("fs.root") != "persistent" or root.read_bytes() != before:
            raise RuntimeError("system files must be pinned to Live")
        return
    if case != "missing":
        mkroot.build(root, journal_mib=2)
    if case == "invalid":
        with root.open("r+b") as f:
            f.seek(48)
            value = f.read(1)[0]
            f.seek(48)
            f.write(bytes([value ^ 1]))  # Corrupt the header CRC.
    elif case == "ambiguous":
        sata = work / "other.img"
        mkroot.build(sata, journal_mib=2)
    elif case == "persistent":
        src = work / "src"
        src.mkdir()
        (src / "probe").write_bytes(b"another mount\n")
        sata = work / "source.img"
        mksource.build(src, sata, journal_mib=1)
        report = session(work, port, "resident", True, [
            ("tty", b"snakeos:", b"cat /src/probe\r"),
            ("tty", b"\r\nanother mount\r\n", b"touch /BIN/no;echo bad > /init\r"),
            ("tty", b"EROFS", b"edit /home/file;echo finished\r"),
            ("tty", b"Ctrl+S save", b"kept\r\x13"),
            ("tty", b"Saved  Ctrl+Q", b"\x11"),
            ("tty", b"finished\r\n", b"echo reset > /tmp/session;echo zh_CN > /etc/locale;cat /home/file\r"),
            ("tty", b"\r\nkept\r\n", b"reboot\r"),
            ("log", b"[report] acpi.action=reboot", b""),
            ("tty", "SnakeOS sh - 输入 help".encode(), b"locale;cat /home/file;cat /tmp/session || echo cleared\r"),
            ("tty", b"\r\nzh_CN\r\n", b""),
            ("rebooted", b"\r\nkept\r\n", b""),
            ("tty", b"\r\ncleared\r\n", b"shutdown\r"), OFF,
        ], disk=root, sata=sata)
        if report.get("fs.root") != "persistent" or report.get("fs.source") != "mounted":
            raise RuntimeError("expected both persistent root and source mounts")
        with root.open("rb") as disk:
            files = tree(disk)
            if (files["home/file"].read(disk) != b"kept\n" or
                    files["etc/locale"].read(disk) != b"zh_CN\n" or
                    set(files) != {"etc", "home", "etc/locale", "home/file"}):
                raise RuntimeError("unexpected persistent files")
        return
    before = root.read_bytes() if root.exists() else None
    report = session(work, port, "resident", False, [
        ("tty", b"snakeos:", b"touch /probe\r"),
        ("tty", b"EROFS", b"shutdown\r"), OFF,
    ], disk=root if before else None, sata=sata, reboots=0)
    expected = None if case == "live" else case
    if report.get("fs.root") != "initramfs" or report.get("fs.root_fallback") != expected:
        raise RuntimeError(f"expected Live fallback ({case})")
    if before and root.read_bytes() != before:
        raise RuntimeError("recovery wrote to root disk")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=46221)
    tests = ["persistent", "invalid", "missing", "ambiguous", "multi", "shadow"]
    parser.add_argument("--case", choices=tests + ["live"])
    args = parser.parse_args()
    if features(Path(KERNEL_ELF).read_bytes()) != (0 if args.case == "live" else 8):
        parser.error("build the default kernel for --case live, or -PersistentRoot for root tests")
    cases = [args.case] if args.case else tests
    with tempfile.TemporaryDirectory(dir=BUILD, prefix="root-check-") as tmp:
        for i, case in enumerate(cases):
            check(Path(tmp), args.port + i, case)
            print(f"[root] {case}: ok", flush=True)


if __name__ == "__main__":
    main()
