"""End-to-end host terminal tests. Run after building the kernel and user ELFs."""
import argparse
import filecmp
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time

from qemu import BUILD, ROOT
from qemu.serial import TTY_START


def session(folder, port, program, bios, steps, as_init=False, disk=None, sata=None, reboots=1):
    run = folder / (program + ("-init" if as_init else ""))

    run.mkdir()
    cmd = [sys.executable, str(Path(ROOT) / "scripts/run-qemu.py"),
           "--run-dir", str(run), "--serial-stdio", "--monitor-port", str(port),
           "--timeout", "300" if disk else "90", "--stall-timeout", "150" if disk else "30"]
    if disk:
        cmd.extend(["--nvme-disk", str(disk)])
    if sata:
        cmd.extend(["--sata-disk", str(sata)])
    if as_init:
        cmd.append("--as-init")
    if bios:
        cmd.append("--bios")
    if program == "resident":
        cmd.append("--resident-shell")
    else:
        cmd.extend(["--user-elf", str(Path(BUILD) / "user" / (program + ".ELF"))])
    tty = run / "tty.log"
    log = run / "serial.log"
    with (run / "stdout").open("wb") as out, (run / "stderr").open("wb") as err:
        proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=out, stderr=err)
        try:
            for path, needle, keys in steps:
                source = log if path == "log" else tty
                count = 2 if path in ("rebooted", "twice") else 1
                deadline = time.monotonic() + (180 if disk else 60)
                while not source.exists() or source.read_bytes().count(needle) < count:
                    if proc.poll() is not None or time.monotonic() >= deadline:
                        if disk and log.exists():
                            print(log.read_bytes()[-1024:].decode(errors="replace"))
                        raise RuntimeError(f"{program}: missing {needle!r} in {source}")
                    time.sleep(.05)
                if keys:
                    proc.stdin.write(keys)
                    proc.stdin.flush()
            if proc.wait(timeout=15):
                raise RuntimeError(f"{program} exited {proc.returncode}")
        finally:
            if proc.poll() is None:
                try:
                    proc.stdin.write(b"\x1d")
                    proc.stdin.flush()
                    proc.wait(timeout=5)
                except (OSError, subprocess.TimeoutExpired):
                    proc.kill()
                    proc.wait()
            proc.stdin.close()
    boots = tty.read_bytes().split(TTY_START)[1:]
    expected = b"".join(boot.partition(b"\0")[0] for boot in boots)
    if (run / "stdout").read_bytes() != expected:
        raise RuntimeError("relay differed from COM2 log")
    report = json.loads((run / "report.json").read_text())["report"]
    if report.get("serial.raw") != "1" or report.get("boot.source") != ("BIOS" if bios else "UEFI"):
        raise RuntimeError("missing raw serial flag or corrupted COM1 report")
    if b"[user] " in tty.read_bytes() or b"[user] " not in log.read_bytes():
        raise RuntimeError("COM1 and COM2 output not separated")
    if program != "resident" and report.get("user.init.status" if as_init else "user.disk.status") != "0":
        raise RuntimeError("disk program did not exit normally")
    if program == "resident":
        if len(boots) != reboots + 1 or report.get("acpi.action") != "poweroff":
            raise RuntimeError(f"expected {reboots} reboot(s) followed by ACPI poweroff")
    print(f"[serial] {run.name}: ok")
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, help="test a disposable copy of a rust-src volume")
    parser.add_argument("--port", type=int, default=46128)
    parser.add_argument("--resident", action="store_true", help="test the production shell")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(dir=BUILD, prefix="serial-check-") as folder:
        root = Path(folder)
        try:
            if args.source:
                disk = root / "source.img"
                shutil.copyfile(args.source, disk)
                if args.resident:
                    session(root, args.port, "resident", True, [
                        ("tty", b"snakeos:", b"cat /src/library/core/Cargo.toml\r"),
                        ("tty", b'name = "core"', b"touch /src/check\r"),
                        ("tty", b"EROFS", b"reboot\r"),
                        ("log", b"[report] acpi.action=reboot", b""),
                        ("rebooted", b"SnakeOS sh - type help", b"shutdown\r"),
                        ("log", b"[report] acpi.action=poweroff", b""),
                    ], disk=disk)
                    if not filecmp.cmp(args.source, disk, shallow=False):
                        raise RuntimeError("production kernel modified source disk")
                    print("[serial] source read-only: ok")
                    return
                session(root, args.port, "resident", True, [
                    ("tty", b"snakeos:", b"cat /src/library/core/Cargo.toml\r"),
                    ("tty", b'name = "core"', b"echo old > /src/dst;echo kept > /src/new;ln /src/new /src/alias;mv /src/new /src/dst;rm /src/alias;cat /src/dst\r"),
                    ("tty", b"\r\nkept\r\n", b"reboot\r"),
                    ("log", b"[report] acpi.action=reboot", b""),
                    ("rebooted", b"SnakeOS sh - type help", b"cat /src/dst\r"),
                    ("rebooted", b"\r\nkept\r\n", b"shutdown\r"),
                    ("log", b"[report] acpi.action=poweroff", b""),
                ], disk=disk)
                archive = root / "export.tar"
                subprocess.run([sys.executable, str(Path(ROOT) / "tools/source_tar.py"),
                                str(disk), str(archive)], check=True)
                with tarfile.open(archive) as tar:
                    if (tar.extractfile("dst").read() != b"kept\n" or
                            {"new", "alias"}.intersection(tar.getnames())):
                        raise RuntimeError("source journal export mismatch")
                print("[serial] source replay and export: ok")
                return
            if not args.resident:
                session(root, args.port, "TTY", False, [
                    ("tty", b"Type a line", b"Hex\x08llo\r"),
                    ("tty", b"line: Hello\r\n", b""),
                    ("tty", b"console and raw input ok", b""),
                    ("log", b"kernel.ready=1", b"\x1d")])
                session(root, args.port + 2, "TTY", False, [
                    ("tty", b"Type a line", b"discard\x15kept\x04"),
                    ("tty", b"line: kept\r\n", b"")], as_init=True)
                eof = root / "empty-line"
                eof.mkdir()
                session(eof, args.port + 2, "TTY", False, [
                    ("tty", b"Type a line", b"\x04"),
                    ("tty", b"EOF\r\n", b"")], as_init=True)
            steps = [
                ("tty", b"snakeos:", b"echo xx\recho y\recho zz\r"),
                ("tty", b"\r\nzz\r\n", b"\x1b[A\x1b[A\x1b[A\x1b[B\x1b[B\x03"),
                ("tty", b"^C", b"sleep 30000\r"),
                ("tty", b"sleeping", b"\x03"),
                ("tty", b"interrupted", b"sleep 30000 | cat &\r"),
                ("tty", b"[1] running sleep", b"jobs\r"),
                ("twice", b"[1] running sleep", b"fg %1\r"),
                ("tty", b"[1] foreground sleep", b"\x1a"),
                ("tty", b"[1] stopped sleep", b"bg %1 && echo resumed-job\r"),
                ("tty", b"\r\nresumed-job\r\n", b"kill %1 && echo killed-job\r"),
                ("tty", b"\r\nkilled-job\r\n", b"cat & sleep 100; jobs\r"),
                ("tty", b"stopped cat", b"kill %1 && echo released-cat\r"),
                ("tty", b"\r\nreleased-cat\r\n", b"echo [report] boot.source=guest\r"),
                ("tty", b"\r\n[report] boot.source=guest\r\n", b"echo done\x1b[D\x1b[C\r"),
                ("tty", b"\r\ndone\r\n", b"locale zh_CN;help\r"),
                ("tty", "切换语言".encode(), b"locale en | cat;locale >/tmp/lang;cat /tmp/lang\r"),
                ("tty", b"\r\nzh_CN\r\n", b"locale bad || which locale\r"),
                ("tty", "locale 是 Shell 内建命令".encode(), b"cat /tmp/missing\r"),
                ("tty", "ENOENT 文件或目录不存在".encode(), b"cat >\r"),
                ("tty", "语法错误".encode(), b"locale en_US;which locale\r"),
                ("tty", b"locale is a shell builtin", b"ps | cat;free;mount;lsblk;lspci;lscpu\r"),
                ("tty", b"PID PPID STATE NAME", b""),
                ("tty", b"MemFree:", b""),
                ("tty", b"/proc procfs ro", b""),
                ("tty", b"/sys sysfs ro", b""),
                ("tty", b"ID NAME BLOCKS BLOCK_BYTES", b""),
                ("tty", b"BDF VENDOR:DEVICE", b""),
                ("tty", b"Architecture: x86_64", b"dmesg -l error;dmesg -l info > /tmp/boot.log;head /tmp/boot.log\r"),
                ("tty", b"\r\ninfo [", b"dmesg -w -l info\r"),
                ("tty", b"fs::runtime: [report] fs.root=", b"\x03"),
                ("twice", b"interrupted", b"logger first second && cat /tmp/logd.log\r"),
                ("tty", b"\r\nfirst\r\nsecond\r\n", b"logger '' || echo rejected\r"),
                ("tty", b"\r\nrejected\r\n", b"export TZ=UTC;export PATH=/tmp:/BIN;echo tz-$TZ;env\r"),
                ("tty", b"\r\ntz-UTC\r\n", b""),
                ("tty", b"\r\nPATH=/tmp:/BIN\r\n", b"unset TZ;echo untz-$TZ;which ls;which edit;cd /tmp;edit code.rs\r"),
                ("tty", b"\r\nuntz-\r\n", b""),
                ("tty", b"/BIN/LS.ELF", b""),
                ("tty", b"/BIN/EDIT.ELF", b""),
                ("tty", b"Ctrl+S save", b"fn main() {}\x13"),
                ("tty", b"Saved  Ctrl+Q", b"\x11"),
                ("tty", b"snakeos:\x1b[94m/tmp\x1b[0m$ ", b"edit code.rs\r"),
                ("twice", b"edit - /tmp/code.rs\x1b[2;1H\x1b[Kfn main() {}", b"\x1b[F\x1b[D \x13"),
                ("twice", b"Saved  Ctrl+Q", b"\x11"),
                ("twice", b"snakeos:\x1b[94m/tmp\x1b[0m$ ", b"cat code.rs\r"),
                ("tty", b"\r\nfn main() { }", b"echo keep > msg;cp msg MSG && cat MSG\r"),
                ("tty", b"\r\nkeep\r\n", b"echo newer > msg;cp msg MSG && cat MSG\r"),
                ("tty", b"\r\nnewer\r\n", b"cp msg ./msg || cat msg\r"),
                ("tty", b"\r\nEINVAL\r\nnewer\r\n", b"cat mS\t\t\x03")]
            steps.append(("tty", b"MSG  ", b"cd /bi\t;pwd\r" if args.resident
                          else b"cp /BIN/MYAPP.ELF /bin/myapp.elf || myapp\r"))
            if args.resident:
                steps.append(("tty", b"\r\n/BIN\r\n", b"cat /utf8\t\r"))
                steps.extend([
                    ("tty", "\u4f60\u597d\uff0cSnakeOS".encode(), b"edit /UTF8.TXT;echo released\r"),
                    ("tty", b"edit - /UTF8.TXT", b"\x1b[C\x7f\x13"),
                    ("tty", b"EROFS", b""),
                    ("tty", "\x1b[K\u597d\uff0cSnakeOS".encode(), b"\x11"),
                    ("tty", b"Ctrl+Q again to discard", b"\x11"),
                    ("tty", b"released\r\n", b"poweroff | cat;reboot extra || echo safe\r"),
                    ("tty", b"\r\nsafe\r\n", b"reboot\r"),
                    ("log", b"[report] acpi.action=reboot", b""),
                    ("rebooted", b"SnakeOS sh - type help", b"shutdown\r"),
                    ("log", b"[report] acpi.action=poweroff", b""),
                ])
            else:
                steps.append(("tty", b"Hello, from my app!", b"poweroff\r"))
                steps.append(("tty", b"\r\nENOTSUP\r\n", b"sleep 30000 & exit\r"))
                steps.append(("log", b"kernel.ready=1", b"\x1d"))
            shell = "resident" if args.resident else "SH"
            session(root, args.port + 1, shell, True, steps)
            tty = (root / shell / "tty.log").read_bytes()
            if not args.resident and not re.search(rb"\r\nerror \[\d+\.\d{3}\] sys: \[report\] proc\.fault=", tty):
                raise RuntimeError("dmesg omitted kernel selftest faults")
            follow = tty.split(b"dmesg -w -l info", 2)[-1].split(b"interrupted", 1)[0]
            if not re.search(rb"\r\ninfo \[\d+\.\d{3}\] fs::runtime: \[report\] fs.root=", follow):
                raise RuntimeError("missing timestamped kernel log in follow mode")
            if re.search(rb"\r\n(?:warn|error) \[", follow):
                raise RuntimeError("dmesg -l info leaked another level")
            if args.resident:
                if not re.search(rb"\r\n1 0 \w+ init\r\n", tty):
                    raise RuntimeError("ps omitted init")
                if len(re.findall(rb"\bSH\.ELF\r\n", tty)) < 2:
                    raise RuntimeError("ps omitted exec or fork names")
            # Five history changes, then Ctrl+C repaints the final line once.
            recall = tty.split(b"\r\nzz\r\n", 1)[1].split(b"^C", 1)[0]
            plain = re.sub(rb"\x1b\[[0-9;?]*[a-zA-Z]", b"", recall)
            lines = [row.rstrip() for row in plain.split(b"\r")[1:] if row.strip()]
            if lines != [b"echo zz", b"echo y", b"echo xx", b"echo y", b"echo zz", b"echo zz"]:
                raise RuntimeError(f"wrong history redraw sequence: {recall!r}")
        except Exception:
            for path in root.glob("*/*"):
                if path.name in ("stderr", "tty.log", "serial.log"):
                    print(path.name, repr(path.read_bytes()[-500:]), file=sys.stderr)
            raise


if __name__ == "__main__":
    main()
