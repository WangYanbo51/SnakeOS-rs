"""Boot disposable Live images using existing production build artifacts."""
from pathlib import Path
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import time

from qemu import BUILD, DEFAULT_QEMU, ROOT
from qemu.keyboard import HMP_KEYS
from qemu.monitor import Monitor

sys.path.insert(0, str(Path(ROOT) / "tools"))
import mkaccounts
import mkinitramfs
import mkiso


def boot(folder, entries, steps, passwords):
    stage = folder / "esp"
    efi = stage / "EFI/BOOT"
    efi.mkdir(parents=True, exist_ok=True)
    target = Path(BUILD) / "target"
    shutil.copy(target / "x86_64-unknown-uefi/release/snake-loader.efi", efi / "BOOTX64.EFI")
    shutil.copy(target / "x86_64-unknown-none/release/snake-kernel", stage / "kernel.elf")
    (stage / "initrd.img").write_bytes(mkinitramfs.build(entries))
    iso = folder / "test.iso"
    mkiso.build_iso(str(stage), str(iso))
    log, tty = folder / "kernel.log", folder / "tty.log"
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    cmd = [DEFAULT_QEMU, "-machine", "q35", "-m", "512M", "-display", "none",
           "-cpu", "qemu64,+smep,+smap", "-cdrom", str(iso), "-no-reboot",
           "-fw_cfg", "name=opt/snakeos/serial,string=raw",
           "-serial", f"file:{log}", "-serial", f"file:{tty}",
           "-monitor", f"tcp:127.0.0.1:{port},server,nowait"]
    with subprocess.Popen(cmd) as proc:
        mon = None
        try:
            cursor = 0
            for expected, line in steps:
                deadline = time.monotonic() + 90
                while True:
                    output = tty.read_bytes() if tty.exists() else b""
                    pos = output.find(expected, cursor)
                    if pos >= 0:
                        cursor = pos + len(expected)
                        break
                    if proc.poll() is not None or time.monotonic() > deadline:
                        raise RuntimeError(f"missing {expected!r}")
                    time.sleep(.05)
                print("observed", expected, flush=True)
                if line is not None:
                    mon = mon or Monitor(port)
                    for char in line + "\n":
                        mon.send_key(HMP_KEYS.get(char, char))
                        time.sleep(.06)
            if steps[-1][0] == b"login unavailable":
                deadline = time.monotonic() + 20
                while b"shell failure limit reached" not in tty.read_bytes():
                    if proc.poll() is not None or time.monotonic() > deadline:
                        raise RuntimeError("missing recovery after login failure")
                    time.sleep(.1)
            elif proc.wait(timeout=15):
                raise RuntimeError("poweroff failed")
        finally:
            if mon:
                mon.close()
            if proc.poll() is None:
                proc.kill()
            proc.wait()
    output = tty.read_bytes() + log.read_bytes()
    if any(p in output for p in passwords):
        raise RuntimeError("password leaked to serial")
    if steps[-1][0] == b"login unavailable" and b"$ " in output:
        raise RuntimeError("invalid accounts opened a shell")


def main():
    root, guest = (secrets.token_hex(8) for _ in range(2))
    passwords = root.encode(), guest.encode()
    data = mkaccounts.build(*passwords)
    for malformed in (b"", data[:-1], data + b"x", b"X" + data[1:],
                      data[:56] + data[8:56]):
        try:
            mkaccounts.validate(malformed)
        except ValueError:
            continue
        raise AssertionError("accepted invalid account database")
    entries = mkinitramfs.default_entries(accounts=data)
    with tempfile.TemporaryDirectory(dir=BUILD) as tmp:
        folder = Path(tmp)
        boot(folder, entries, [
            (b"login: ", "root"), (b"Password: ", guest),
            (b"Login incorrect", None),
            (b"login: ", "guest"), (b"Password: ", guest),
            (b"$ ", "whoami"), (b"\r\nguest\r\n", "cat /.accounts"),
            (b"EACCES", "cat /BIN/../.accounts"),
            (b"EACCES", "poweroff"), (b"ENOTSUP", "logout"),
            (b"login: ", "root"), (b"Password: ", root),
            (b"$ ", "whoami"), (b"\r\nroot\r\n", "poweroff"),
        ], passwords)
        entries[".accounts"] = data[:-1]
        boot(folder, entries, [(b"login unavailable", None)], passwords)
        del entries[".accounts"]
        boot(folder, entries, [(b"login unavailable", None)], passwords)
        boot(folder, mkinitramfs.default_entries(), [(b"$ ", "poweroff")], passwords)
    print("login: ok")


if __name__ == "__main__":
    main()
