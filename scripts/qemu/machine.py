import os
import shutil

from . import BUILD, OVMF_DIR
import mkdisk


def command(args, img, serial_log, tty_log):
    run_dir = os.path.dirname(serial_log)
    cmd = [
        args.qemu,
        "-machine", "q35",
        "-m", args.mem,
        "-smp", "1",
    ]
    # Interactive resident sessions must survive a guest reboot.
    if not (args.resident_shell and args.interactive):
        cmd.append("-no-reboot")
    cpu = "qemu64,+smep,+smap"
    if args.rdrand:
        cpu += ",+rdrand"
    if args.x2apic:
        cpu += ",+x2apic"
    cmd += ["-cpu", cpu]
    if args.irq != "auto":
        cmd += ["-fw_cfg", f"name=opt/snakeos/mode,string={args.irq}"]
    if args.action or args.user_elf:
        action = args.action or ("init" if args.as_init else "elf")
        cmd += ["-fw_cfg", f"name=opt/snakeos/action,string={action}"]
    if args.no_ps2:
        cmd += ["-fw_cfg", "name=opt/snakeos/ps2,string=none"]
    if args.serial_stdio:
        cmd += ["-fw_cfg", "name=opt/snakeos/serial,string=raw"]
    if args.bios:
        print("[run] firmware: SeaBIOS (legacy BIOS boot, El Torito no-emulation)")
    else:
        vars_src = os.path.join(OVMF_DIR, "vars.fd")
        code_fd = os.path.join(OVMF_DIR, "code.fd")
        vars_fd = os.path.join(run_dir, "OVMF_VARS.fd")
        shutil.copyfile(vars_src, vars_fd)
        print("[run] firmware: OVMF (UEFI boot)")
        cmd += [
            "-drive", f"if=pflash,format=raw,readonly=on,file={code_fd}",
            "-drive", f"if=pflash,format=raw,file={vars_fd}",
        ]
    if args.usb_iso:
        print("[run] boot medium: USB mass storage on xhci.0 (hybrid ISO)")
        cmd += ["-drive", f"id=usbiso,if=none,format=raw,file={img},snapshot=on"]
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
            "-drive", f"id=esp,if=none,format=raw,file={img},snapshot=on",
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
        "-monitor", f"tcp:127.0.0.1:{args.monitor_port},server,nowait",
    ]
    if args.serial_stdio:
        cmd += ["-chardev", f"file,id=com2,path={tty_log}", "-serial", "chardev:com2"]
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
            sata_path = os.path.join(run_dir, "saves.img") if args.action == "initrd" else os.path.join(BUILD, "sata.img")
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
    if args.initrd_case == "two-media":
        other = os.path.join(run_dir, "second.iso")
        cmd += ["-drive", f"id=cd1,if=none,media=cdrom,format=raw,file={other}",
                "-device", "ide-cd,bus=ide.1,drive=cd1,bootindex=3"]
    for spec in args.extra_device:
        cmd += ["-device", spec]
    # Omitting -display uses the same frontend as a direct QEMU launch.
    if not args.gui:
        cmd += ["-display", "none"]
    elif args.display != "auto":
        cmd += ["-display", args.display]
    return cmd
