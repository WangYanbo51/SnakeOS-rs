# QEMU chain table for scripts/check.ps1 (one hashtable per boot mode).

function Get-CheckModes {
    param([string]$TimeoutText)
    $modes = @(
        @{
            Name = "uefi-disk"
            Label = "UEFI disk image (OVMF + virtio-blk, legacy PIC/PIT)"
            Source = "UEFI"
            Kind = "UEFI"
            Backend = "legacy"
            Hint = "legacy"
            IrqModeCode = "1"
            X2Apic = $false
            HighMem = $false
            RunArgs = @("--keys", "--timeout", $timeoutText, "--irq", "legacy")
        },
        @{
            Name = "uefi-iso"
            Label = "UEFI ISO (OVMF + CD-ROM, APIC-only, x2APIC)"
            Source = "UEFI"
            Kind = "UEFI"
            Backend = "apic"
            Hint = "apic"
            IrqModeCode = "2"
            X2Apic = $true
            HighMem = $false
            RunArgs = @("--iso", "--keys", "--timeout", $timeoutText, "--irq", "apic", "--x2apic")
        },
        @{
            Name = "bios-iso"
            Label = "BIOS ISO (SeaBIOS + El Torito no-emulation, legacy PIC/PIT)"
            Source = "BIOS"
            Kind = "BIOS"
            Backend = "legacy"
            Hint = "legacy"
            IrqModeCode = "1"
            X2Apic = $false
            HighMem = $false
            RunArgs = @("--bios", "--keys", "--timeout", $timeoutText, "--irq", "legacy")
        },
        @{
            Name = "bios-apic"
            Label = "BIOS ISO (SeaBIOS + El Torito no-emulation, auto -> APIC)"
            Source = "BIOS"
            Kind = "BIOS"
            Backend = "apic"
            Hint = $null
            IrqModeCode = "0"
            X2Apic = $false
            HighMem = $false
            RunArgs = @("--bios", "--keys", "--timeout", $timeoutText)
        },
        @{
            Name = "uefi-highmem"
            Label = "UEFI disk (OVMF, 5 GiB RAM, bitmap allocator > 4 GiB + kernel heap)"
            Source = "UEFI"
            Kind = "UEFI"
            Backend = "legacy"
            Hint = "legacy"
            IrqModeCode = "1"
            X2Apic = $false
            HighMem = $true
            RunArgs = @("--keys", "--timeout", $timeoutText, "--irq", "legacy", "--mem", "5G")
        },
        @{
            Name = "bios-highmem"
            Label = "BIOS ISO (SeaBIOS, 5 GiB RAM, bitmap allocator > 4 GiB + kernel heap)"
            Source = "BIOS"
            Kind = "BIOS"
            Backend = "legacy"
            Hint = "legacy"
            IrqModeCode = "1"
            X2Apic = $false
            HighMem = $true
            RunArgs = @("--bios", "--keys", "--timeout", $timeoutText, "--irq", "legacy", "--mem", "5G")
        },
        @{
            Name = "usb-apic"
            Label = "UEFI disk, APIC-only, USB keyboard+mouse only (PS/2 disabled)"
            Source = "UEFI"
            Kind = "UEFI"
            Backend = "apic"
            Hint = "apic"
            IrqModeCode = "2"
            X2Apic = $false
            HighMem = $false
            Usb = "both"
            NoPs2 = $true
            Mouse = $true
            RunArgs = @("--keys", "--mouse", "--timeout", $timeoutText, "--irq", "apic", "--usb-kbd", "--usb-mouse", "--no-ps2")
        },
        @{
            Name = "usb-legacy"
            Label = "BIOS ISO, legacy PIC/PIT, USB keyboard+mouse only (PS/2 disabled)"
            Source = "BIOS"
            Kind = "BIOS"
            Backend = "legacy"
            Hint = "legacy"
            IrqModeCode = "1"
            X2Apic = $false
            HighMem = $false
            Usb = "both"
            NoPs2 = $true
            Mouse = $true
            RunArgs = @("--bios", "--keys", "--mouse", "--timeout", $timeoutText, "--irq", "legacy", "--usb-kbd", "--usb-mouse", "--no-ps2")
        },
        @{
            Name = "usb-hub"
            Label = "UEFI disk, APIC-only, USB mouse behind a usb-hub (port 1) + USB keyboard on a root port (PS/2 disabled)"
            Source = "UEFI"
            Kind = "UEFI"
            Backend = "apic"
            Hint = "apic"
            IrqModeCode = "2"
            X2Apic = $false
            HighMem = $false
            Usb = "hub"
            NoPs2 = $true
            Mouse = $true
            RunArgs = @("--keys", "--mouse", "--timeout", $timeoutText, "--irq", "apic", "--no-ps2",
                "--extra-device", "usb-kbd,bus=xhci.0,port=2",
                "--extra-device", "usb-hub,bus=xhci.0,port=1,id=hub0",
                "--extra-device", "usb-mouse,bus=xhci.0,port=1.1")
        },
        @{
            Name = "storage-apic"
            Label = "UEFI disk, APIC-only, NVMe namespace (GPT + FAT32) attached (block + NVMe + partition scan + VFS + FAT32 + runtime fs API)"
            Source = "UEFI"
            Kind = "UEFI"
            Backend = "apic"
            Hint = "apic"
            IrqModeCode = "2"
            X2Apic = $false
            HighMem = $false
            Nvme = $true
            RunArgs = @("--keys", "--timeout", $timeoutText, "--irq", "apic", "--nvme")
        },
        @{
            Name = "storage-sata"
            Label = "UEFI disk, APIC-only, SATA disk (MBR + FAT32) on AHCI (block + AHCI + partition scan + VFS + FAT32 + runtime fs API)"
            Source = "UEFI"
            Kind = "UEFI"
            Backend = "apic"
            Hint = "apic"
            IrqModeCode = "2"
            X2Apic = $false
            HighMem = $false
            Sata = $true
            RunArgs = @("--keys", "--timeout", $timeoutText, "--irq", "apic", "--sata-disk")
        },
        @{
            Name = "bios-hdd"
            Label = "BIOS SATA disk (SeaBIOS + hybrid MBR, 512-byte sectors, legacy PIC/PIT)"
            Source = "BIOS"
            Kind = "BIOS"
            Backend = "legacy"
            Hint = "legacy"
            IrqModeCode = "1"
            X2Apic = $false
            HighMem = $false
            HddIso = $true
            RunArgs = @("--bios", "--hdd-iso", "--keys", "--timeout", $timeoutText, "--irq", "legacy")
        },
        @{
            Name = "uefi-hdd"
            Label = "UEFI SATA disk (OVMF + hybrid GPT ESP, 512-byte sectors, APIC-only)"
            Source = "UEFI"
            Kind = "UEFI"
            Backend = "apic"
            Hint = "apic"
            IrqModeCode = "2"
            X2Apic = $false
            HighMem = $false
            HddIso = $true
            RunArgs = @("--hdd-iso", "--keys", "--timeout", $timeoutText, "--irq", "apic")
        },
        @{
            Name = "bios-usb"
            Label = "BIOS USB stick (SeaBIOS + xHCI usb-storage, hybrid MBR, 512-byte sectors, legacy PIC/PIT)"
            Source = "BIOS"
            Kind = "BIOS"
            Backend = "legacy"
            Hint = "legacy"
            IrqModeCode = "1"
            X2Apic = $false
            HighMem = $false
            Usb = "storage"
            RunArgs = @("--bios", "--usb-iso", "--keys", "--timeout", $timeoutText, "--irq", "legacy")
        },
        @{
            Name = "uefi-usb"
            Label = "UEFI USB stick (OVMF + xHCI usb-storage, hybrid GPT ESP, 512-byte sectors, APIC-only)"
            Source = "UEFI"
            Kind = "UEFI"
            Backend = "apic"
            Hint = "apic"
            IrqModeCode = "2"
            X2Apic = $false
            HighMem = $false
            Usb = "storage"
            RunArgs = @("--usb-iso", "--keys", "--timeout", $timeoutText, "--irq", "apic")
        }
    )
    # Keep the existing persistent storage cases. Disk ELF runs use fresh
    # volumes and exercise both firmware paths with the same external file.
    $program = Join-Path $PSScriptRoot "..\..\build\user\DISK.ELF"
    foreach ($storage in @($modes | Where-Object { $_.Nvme -or $_.Sata })) {
        $mode = $storage.Clone()
        $mode.DiskElf = $true
        $mode.Name = if ($mode.Nvme) { "elf-nvme" } else { "elf-sata" }
        if ($mode.Sata) {
            $mode.Source = "BIOS"
            $mode.Kind = "BIOS"
            $mode.RunArgs += "--bios"
        }
        $mode.Label = "$($mode.Source) disk ELF from FAT32 ($($mode.Name))"
        $stress = $mode.Clone()
        $stress.Stress = $true
        $stress.Name = $mode.Name.Replace("elf-", "stress-")
        $stress.Label = "$($mode.Source) process lifecycle ($($stress.Name))"
        $stress.RunArgs += @("--user-elf", (Join-Path $PSScriptRoot "..\..\build\user\STRESS.ELF"))
        $tty = $mode.Clone()
        $tty.Tty = $true
        $tty.Name = if ($tty.Nvme) { "tty-usb" } else { "tty-ps2" }
        $tty.Label = "$($tty.Source) Ring 3 console and raw input ($($tty.Name))"
        if ($tty.Nvme) {
            $tty.NoPs2 = $true
            $tty.Usb = "both"
            $tty.RunArgs += @("--usb-kbd", "--usb-mouse", "--no-ps2")
        }
        $tty.RunArgs += @("--tty-test", "--user-elf", (Join-Path $PSScriptRoot "..\..\build\user\TTY.ELF"))
        if ($mode.Nvme) {
            $shell = $mode.Clone()
            $shell.Shell = $true
            $shell.Name = "shell"
            $shell.Label = "UEFI shell, external pipeline and foreground kill"
            $shell.RunArgs += @("--shell-test", "--user-elf", (Join-Path $PSScriptRoot "..\..\build\user\SH.ELF"))
            $modes += $shell
        }
        if ($mode.Nvme) { $mode.RunArgs += "--rdrand" }
        $mode.RunArgs += @("--user-elf", $program)
        $modes += @($mode, $stress, $tty)
    }
    # Initramfs root + resident PID 1 + shell verification (post_action = 5),
    # plus recovery into the console when initrd is missing/corrupt or lacks /init.
    foreach ($spec in @(
        @{ Name = "initrd-uefi"; Label = "UEFI ISO initramfs root + resident PID 1 shell verify + poweroff";
           Source = "UEFI"; Backend = "apic"; Hint = "apic"; IrqModeCode = "2";
           RunArgs = @("--iso", "--action", "initrd", "--irq", "apic", "--usb-kbd", "--usb-mouse", "--no-ps2") },
        @{ Name = "initrd-bios"; Label = "BIOS ISO initramfs root + resident PID 1 shell verify + poweroff";
           Source = "BIOS"; Backend = "legacy"; Hint = "legacy"; IrqModeCode = "1";
           RunArgs = @("--bios", "--action", "initrd", "--irq", "legacy", "--sata-disk") },
        @{ Name = "initrd-missing"; Label = "initrd missing on custom ISO -> console recovery";
           Source = "UEFI"; Backend = "apic"; Hint = "apic"; IrqModeCode = "2"; Case = "missing";
           RunArgs = @("--iso", "--action", "initrd", "--initrd-case", "missing", "--irq", "apic") },
        @{ Name = "initrd-corrupt"; Label = "corrupt initrd on custom ISO -> console recovery";
           Source = "UEFI"; Backend = "apic"; Hint = "apic"; IrqModeCode = "2"; Case = "corrupt";
           RunArgs = @("--iso", "--action", "initrd", "--initrd-case", "corrupt", "--irq", "apic") },
        @{ Name = "initrd-no-init"; Label = "initramfs without /init on custom ISO -> console recovery";
           Source = "UEFI"; Backend = "apic"; Hint = "apic"; IrqModeCode = "2"; Case = "no-init";
           RunArgs = @("--iso", "--action", "initrd", "--initrd-case", "no-init", "--irq", "apic") },
        @{ Name = "initrd-no-shell"; Label = "UEFI initrd no-shell recovery";
           Source = "UEFI"; Backend = "apic"; Hint = "apic"; IrqModeCode = "2"; Case = "no-shell";
           RunArgs = @("--iso", "--action", "initrd", "--initrd-case", "no-shell", "--irq", "apic") },
        @{ Name = "initrd-shell-fault"; Label = "BIOS initrd shell-fault recovery";
           Source = "BIOS"; Backend = "apic"; Hint = "apic"; IrqModeCode = "2"; Case = "shell-fault";
           RunArgs = @("--bios", "--action", "initrd", "--initrd-case", "shell-fault", "--irq", "apic") },
        @{ Name = "initrd-two-media"; Label = "UEFI initrd two-media recovery";
           Source = "UEFI"; Backend = "apic"; Hint = "apic"; IrqModeCode = "2"; Case = "two-media";
           RunArgs = @("--iso", "--action", "initrd", "--initrd-case", "two-media", "--irq", "apic") },
        @{ Name = "initrd-read-error"; Label = "BIOS initrd read-error recovery";
           Source = "BIOS"; Backend = "apic"; Hint = "apic"; IrqModeCode = "2"; Case = "read-error";
           RunArgs = @("--bios", "--action", "initrd", "--initrd-case", "read-error", "--irq", "apic") }
    )) {
        $args = @($spec.RunArgs) + @("--timeout", $timeoutText)
        $m = @{
            Name = $spec.Name
            Label = $spec.Label
            Source = $spec.Source
            Kind = $spec.Source
            Backend = $spec.Backend
            Hint = $spec.Hint
            IrqModeCode = $spec.IrqModeCode
            X2Apic = $false
            HighMem = $false
            Initrd = $true
            RunArgs = $args
        }
        if ($spec.ContainsKey("Case")) { $m.InitrdCase = $spec.Case }
        $modes += $m
    }
    return $modes
}

function Get-ActionModes {
    return @(
        @{ Name = "acpi-poweroff"; Action = "poweroff"; Code = "1" },
        @{ Name = "acpi-reboot"; Action = "reboot"; Code = "2" },
        @{ Name = "user-init"; Action = "poweroff"; Code = "4"; Init = $true }
    )
}
