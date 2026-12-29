#!/usr/bin/env python3
"""Boot SnakeOS, drive interactive sessions or run the regression probes."""
import os
import subprocess
import sys
import tempfile
import time

from qemu import ROOT, BUILD, KERNEL_ELF, LOADER_EFI
from qemu.cli import parser
from qemu.profiles import BOOT_MODES, boot_report_problem, check_boot_iso, prepare_boot_disk
from qemu.image import pack_image, prepare_images, build_initrd_case_iso
from qemu.keyboard import send_line
from qemu.machine import command
from qemu.monitor import Monitor
from qemu.probes import (capture, check_initrd_shell, check_resident_shell,
                         check_shell, check_tty_erase, check_virtual_terminals, expect_user)
from qemu.reports import parse_reports, write_summary
from qemu.serial import SerialInput, SerialRelay, host_console
import mkdisk
import mkuser

def main():
    ap = parser()
    args = ap.parse_args()
    if args.serial_stdio:
        # Keep stdout for the raw COM2 stream; diagnostics go to stderr.
        sys.stdout.flush()
        sys.stdout = sys.stderr
        # Skip the 0.9s settle + screendump + PNG capture so keyboard input
        # starts right after the shell prompt instead of ~2s later.
        args.no_capture = True
        if not (args.action or args.user_elf or args.prepare_images):
            args.resident_shell = True
    with host_console(args.serial_stdio) as interrupt:
        run(ap, args, interrupt)


def run(ap, args, interrupt):
    if args.prepare_images:
        prepare_images()
        return
    if args.boot:
        if args.boot == "login" and args.keys:
            ap.error("--keys requires a shell, not a login prompt")
        if (args.action or args.user_elf or args.initrd_case or args.shell_test
                or args.tty_test):
            ap.error(f"--boot {args.boot} cannot combine with --action/--user-elf/"
                     "--initrd-case/--shell-test/--tty-test")
        if args.iso or args.usb_iso or args.hdd_iso or args.sata_disk is not None:
            ap.error(f"--boot {args.boot} selects the boot medium itself; "
                     "drop --iso/--usb-iso/--hdd-iso/--sata-disk")
    run_dir = os.path.abspath(args.run_dir) if args.run_dir else (
        os.path.join(BUILD, "boot-" + args.boot) if args.boot else BUILD)
    os.makedirs(run_dir, exist_ok=True)
    if args.boot:
        boot_spec = BOOT_MODES[args.boot]
        boot_iso = check_boot_iso(args.boot, ap)
        boot_disk = prepare_boot_disk(args, ap)
        args.iso = True
        args.resident_shell = True
        if boot_disk:
            args.nvme_disk = boot_disk
        print(f"[run] boot: {args.boot} ({boot_spec['what']}), iso: {boot_iso}"
              + (f", disk: {boot_disk}" if boot_disk else ""))
        print(f"[run] artifacts: {run_dir}")
    else:
        boot_iso = boot_disk = None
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
            tools = {}
            if os.path.isfile(shell) and os.path.samefile(args.user_elf, shell):
                for name in mkuser.TOOL_ELFS:
                    path = os.path.join(os.path.dirname(shell), name)
                    with open(path, "rb") as binary:
                        tools[name] = binary.read()
                    mkuser.validate_user_elf(tools[name], path)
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
                service = os.path.join(os.path.dirname(fixture), "IPCSVC.ELF")
                with open(service, "rb") as source:
                    tools["IPCSVC.ELF"] = source.read(mkuser.MAX_USER_IMAGE + 1)
                mkuser.validate_user_elf(tools["IPCSVC.ELF"], service)
            # Keep the directory alive until QEMU has released the image.
            program_dir = tempfile.TemporaryDirectory(dir=run_dir, prefix="elf-")
            disk = os.path.join(program_dir.name, "program.img")
            mkdisk.create_program_disk(disk, "mbr" if args.sata_disk else "gpt", program, init=args.as_init,
                                       exec_target=exec_target, app=app, tools=tools)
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
        if not os.path.isfile(path) and not args.boot:
            sys.exit(f"missing build artifact: {path}\n(run `cargo build --release` first)")
    if not os.path.isfile(args.qemu):
        sys.exit(f"missing QEMU: {args.qemu}")
    os.makedirs(run_dir, exist_ok=True)

    hybrid = args.usb_iso or args.hdd_iso
    case_stage = None
    if args.boot:
        img = boot_iso
    elif args.initrd_case:
        case_stage = tempfile.TemporaryDirectory(dir=run_dir, prefix="initrd-case-")
        img = build_initrd_case_iso(args.initrd_case, case_stage.name)
    else:
        img = pack_image(iso=args.iso or hybrid)

    serial_log = os.path.join(run_dir, "serial.log")
    # Truncate in place instead of removing: the QEMU chardev overwrites the
    # file anyway, and in-place truncation keeps the runner idempotent without
    # issuing a filesystem delete for every scenario.
    with open(serial_log, "wb"):
        pass

    tty_log = os.path.join(run_dir, "tty.log")
    if args.serial_stdio:
        with open(tty_log, "wb"):
            pass
    cmd = command(args, img, serial_log, tty_log)
    print("[run] " + " ".join(cmd))
    flags = subprocess.CREATE_NEW_PROCESS_GROUP if os.name == "nt" and args.serial_stdio else 0
    proc = subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, creationflags=flags)
    relay = None
    if args.serial_stdio:
        relay = SerialRelay(tty_log, sys.__stdout__.buffer)
        relay.start()
        print("[run] serial-stdio: streaming COM2 to this terminal", flush=True)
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
    if args.interactive and args.user_elf and not args.timeout and not args.serial_stdio:
        timeout, stall_timeout = float("inf"), 0
    if (args.action and args.action != "initrd") or args.as_init:
        # ACPI shutdown/reset test: the kernel powers off or resets right after
        # init; QEMU should exit cleanly (ACPI powerdown -> exit code 0).
        try:
            if args.as_init and args.serial_stdio:
                deadline = time.monotonic() + timeout
                while proc.poll() is None:
                    if time.monotonic() >= deadline:
                        raise subprocess.TimeoutExpired(cmd, timeout)
                    if input_relay is None:
                        with open(serial_log, "rb") as log:
                            reports, _, _ = parse_reports(log.read().decode("utf-8", "replace"))
                        if "user.disk.bytes" in reports:
                            try:
                                mon = Monitor(args.monitor_port)
                            except OSError:
                                # A non-interactive PID 1 may already be powering off.
                                proc.wait(timeout=2)
                                break
                            input_relay = SerialInput(mon, interrupt)
                            input_relay.start()
                            if not args.timeout:
                                deadline = float("inf")
                    elif input_relay.error:
                        raise SystemExit(f"[run] keyboard relay failed: {input_relay.error}")
                    time.sleep(0.05)
            rc = proc.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            rc = None
            proc.kill()
            proc.wait()
        finally:
            if input_relay is not None:
                input_relay.close()
            if mon is not None:
                mon.close()
            if proc.poll() is None:
                proc.kill()
                proc.wait()
            if relay is not None:
                relay.close()
        if input_relay is not None and input_relay.quit_requested and rc == 0:
            return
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
        write_summary(result, run_dir)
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
    session_ready = False
    boot_problem = None
    login = args.boot == "login"
    shell_prompt = "[user] login: " if login else "[user] snakeos:"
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
                # Disk programs may wait for stdin before kernel.ready. Start
                # forwarding as soon as the loader hands off to the executable.
                if (args.serial_stdio and args.user_elf and not args.tty_test
                        and not args.shell_test and input_relay is None
                        and "user.disk.bytes" in rep):
                    mon = Monitor(args.monitor_port)
                    input_relay = SerialInput(mon, interrupt)
                    input_relay.start()
                    print("[run] disk ELF input connected; Ctrl-] closes QEMU", flush=True)
                    if not args.timeout:
                        deadline, stall_timeout = float("inf"), 0
                if input_relay is not None and input_relay.error:
                    raise SystemExit(f"[run] keyboard relay failed: {input_relay.error}")
                if args.shell_test and mon is None and "[user] snakeos:" in data:
                    mon = Monitor(args.monitor_port)
                    check_shell(mon, serial_log)
                if args.tty_test and mon is None and "[user] Type a line, then press Enter:" in data:
                    mon = Monitor(args.monitor_port)
                    check_tty_erase(mon, run_dir)
                    for key in ("shift-a", "b", "ret"):
                        mon.cmd(f"sendkey {key}")
                if (args.resident_shell and not session_ready
                        and shell_prompt in data and rep.get("boot.source") == expected_source):
                    if args.boot:
                        problem = boot_report_problem(args.boot, rep)
                        if problem:
                            boot_problem = f"--boot {args.boot}: {problem}"
                            break
                    if mon is None:
                        mon = Monitor(args.monitor_port)
                    if not login and (not args.interactive or args.keys):
                        check_resident_shell(mon, serial_log)
                        if args.keys:
                            # The resident Shell owns input. Check translated
                            # escape sequences do not pollute command text.
                            for key in ("left", "up", "down", "right"):
                                mon.cmd(f"sendkey {key}")
                            send_line(mon, "echo keysok")
                            expect_user(serial_log, b"keysok")
                            expect_user(serial_log, b"snakeos:", 5)
                            check_virtual_terminals(mon, serial_log)
                            print("[run] shell keyboard check passed")
                    session_ready = True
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
            if not args.console and not args.resident_shell and input_relay is None:
                mon.cmd("sendkey ret")
                time.sleep(0.3)
            else:
                target = "boot console" if args.console else "login prompt" if login else "resident shell"
                print(f"[run] {target} ready")

        if ok and not initrd_powered_off and not args.no_capture:
            keys_ok, mouse_ok = capture(args, mon, serial_log, result)
        if ok and not initrd_powered_off and args.interactive:
            # Keep the interactive loop outside the `not no_capture` block:
            # --serial-stdio forces no_capture to skip screenshots, but must
            # still start SerialInput and stay alive until the user quits.
            if args.serial_stdio:
                if input_relay is None:
                    input_relay = SerialInput(mon, interrupt)
                    input_relay.start()
                print(
                    "[run] serial-stdio: COM2 is streaming here; typed keys go to the guest keyboard.\n"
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
                if input_relay is not None and input_relay.error:
                    raise SystemExit(f"[run] keyboard relay failed: {input_relay.error}")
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
    result["resident_shell"] = session_ready and not login
    if login:
        result["login_prompt"] = session_ready
    result["keys_ok"] = bool(keys_ok)
    result["mouse_ok"] = bool(mouse_ok)
    write_summary(result, run_dir)
    if input_relay is not None and input_relay.quit_requested and not ok:
        print("[run] closed by user before the program exited")
        return
    if boot_problem:
        sys.exit("[run] FAILED: " + boot_problem)
    if args.resident_shell and not session_ready:
        target = "login prompt" if login else "resident shell"
        sys.exit(f"[run] FAILED: {target} did not start (boot.recovery fallback or failure)")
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
