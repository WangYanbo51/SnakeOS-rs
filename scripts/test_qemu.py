"""Host regressions for the QEMU launcher. No VM or kernel rebuild required."""
import io
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from qemu import image, build_info, machine, profiles
from qemu.cli import parser
from qemu.monitor import Monitor
from qemu.reports import parse_reports
from qemu.serial import SerialRelay, TTY_START


class LauncherTests(unittest.TestCase):
    @unittest.skipUnless(shutil.which("pwsh"), "requires PowerShell")
    def test_powershell_shortcuts(self):
        runner = Path(__file__).with_name("run.ps1")
        def preview(*options):
            return subprocess.run(
                ["pwsh", "-NoProfile", "-File", str(runner), *options, "-Preview"],
                capture_output=True, timeout=20,
            )

        default = preview("persistent")
        self.assertEqual(default.returncode, 0, default.stderr)
        self.assertIn(b"--boot persistent --bios --gui --interactive --display auto", default.stdout)
        serial = preview("live", "-Uefi", "-SerialStdio")
        self.assertEqual(serial.returncode, 0, serial.stderr)
        self.assertIn(b"--boot live --serial-stdio", serial.stdout)
        self.assertNotIn(b"--bios", serial.stdout)
        self.assertNotEqual(preview("-Gui", "-Serial").returncode, 0)

    def test_display_selection(self):
        for options, expected in [
            ([], "none"), (["--gui"], None),
            (["--gui", "--display", "gtk"], "gtk"),
            (["--gui", "--display", "sdl"], "sdl"),
        ]:
            with self.subTest(options=options):
                args = parser().parse_args(["--bios", "--iso", *options])
                args.resident_shell = args.interactive = True
                with patch("builtins.print"):
                    cmd = machine.command(args, "os.iso", "serial.log", "tty.log")
                self.assertNotIn("-no-reboot", cmd)
                if expected is None:
                    self.assertNotIn("-display", cmd)
                else:
                    self.assertEqual(cmd[cmd.index("-display") + 1], expected)

    def test_existing_save_disk_is_not_reformatted(self):
        ap = parser()
        args = ap.parse_args(["--boot", "saves"])
        with tempfile.TemporaryDirectory() as folder, patch.object(profiles, "BUILD", folder):
            path = Path(folder) / "nvme.img"
            path.write_bytes(b"existing data")
            with patch.object(profiles.mkdisk, "ensure_disk") as create:
                self.assertEqual(profiles.prepare_boot_disk(args, ap), str(path))
                create.assert_not_called()
            self.assertEqual(path.read_bytes(), b"existing data")

    def test_profile_reports(self):
        live = {"fs.root": "initramfs", "fs.runtime.mode": "read-only"}
        self.assertIsNone(profiles.boot_report_problem("login", live))
        self.assertIsNone(profiles.boot_report_problem("live", live))
        self.assertIsNotNone(profiles.boot_report_problem("persistent", live))
        self.assertIsNotNone(profiles.boot_report_problem("source", live))

    def test_kernel_section(self):
        data = bytearray(320)
        data[:6] = b"\x7fELF\x02\x01"
        struct.pack_into("<Q", data, 40, 64)
        struct.pack_into("<HHH", data, 58, 64, 3, 1)
        struct.pack_into("<QQ", data, 128 + 24, 256, 16)
        data[256:272] = b"\0.snakeos.build\0"
        struct.pack_into("<I", data, 192, 1)
        struct.pack_into("<QQ", data, 192 + 24, 272, 12)
        for flags in range(16):
            struct.pack_into("<8sBBH", data, 272, b"SNAKEOS\0", 1, flags, 0)
            self.assertEqual(build_info.features(data), flags)
        data[281] = 16
        with self.assertRaises(ValueError):
            build_info.features(data)
        data[281] = 0
        data[280] = 2
        with self.assertRaises(ValueError):
            build_info.features(data)
        with self.assertRaises(ValueError):
            build_info.features(data[:265])

    def test_cache_inputs_and_overwritten_image(self):
        with tempfile.TemporaryDirectory(dir=Path(__file__).resolve().parents[1]) as tmp:
            root = Path(tmp)
            stage = root / "esp"
            stage.mkdir()
            deps = ["src/bios/stage2.ld", "src/bios/mbr.ld", "src/boot-abi/src/lib.rs"]
            for name in deps + ["loader", "kernel", "esp/initrd.img", "tools/mkinitramfs.py",
                                "tools/mkfat.py", "tools/mkiso.py", "tools/mkbios.py",
                                "src/bios/src/lib.rs", "src/bios/mbr/src/lib.rs"]:
                file = root / name
                file.parent.mkdir(parents=True, exist_ok=True)
                file.write_bytes(b"A")
            with patch.multiple(image, ROOT=tmp, LOADER_EFI=str(root / "loader"),
                                KERNEL_ELF=str(root / "kernel")):
                for name in deps:
                    old = image.image_digest(stage, True)
                    (root / name).write_bytes(b"B")
                    self.assertNotEqual(old, image.image_digest(stage, True))
            iso = root / "sample.iso"
            iso.write_bytes(b"abc")
            image.write_image_digest(str(iso), old)
            self.assertTrue(image.cached_image_valid(str(iso), old))
            iso.write_bytes(b"def")
            self.assertFalse(image.cached_image_valid(str(iso), old))

    def test_relay_handoff_split_between_reads(self):
        out = io.BytesIO()
        with tempfile.TemporaryFile() as source:
            relay = SerialRelay("", out)
            for chunk in [b"firmware" + TTY_START[:3], TTY_START[3:] + b"\x1b[", b"0mA\0BIOS",
                          TTY_START + b"B\0UEFI" + TTY_START + b"C"]:
                source.write(chunk)
                source.flush()
                relay._drain(source)
        self.assertEqual(out.getvalue(), b"\x1b[0mABC")

    def test_only_physical_log_lines_are_reports(self):
        rep, _, _ = parse_reports("[report] id=kernel\r\n[user] line\u2028[report] id=guest\r\n")
        self.assertEqual(rep, {"id": "kernel"})

    def test_each_key_consumes_its_split_reply(self):
        class Peer:
            def __init__(self):
                self.pending = [b"QEMU\r\n(qemu) "]

            def sendall(self, command):
                if self.pending:
                    raise AssertionError("unread reply")
                self.pending.extend([command, b"\r\n(qem", b"u) "])

            def recv(self, size):
                return self.pending.pop(0)

            def settimeout(self, timeout):
                pass

            def close(self):
                pass

        peer = Peer()
        with patch("socket.create_connection", return_value=peer):
            monitor = Monitor(0)
            for _ in range(2048):
                monitor.send_key("a")
            self.assertFalse(peer.pending)
            monitor.close()


if __name__ == "__main__":
    unittest.main()
