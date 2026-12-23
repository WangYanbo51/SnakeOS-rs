param(
    # 0 = auto: generous safety ceiling; each chain stops as soon as
    # kernel.ready=1 (or fails early on panic/FATAL or a stalled serial log).
    [double]$Timeout = 0,
    [switch]$SkipBuild,
    # 0 = auto (min(8, CPU count)); 1 = run chains one at a time.
    [int]$Parallel = 0
)
# One-command baseline regression for SnakeOS-rs.
#
# Builds loader + kernel (kernel with `--features selftest,disk-write`, so the
# development self-tests run and emit `[report] key=value` lines), boots
# every mode under QEMU and asserts on the structured report written by
# `scripts/run-qemu.py` to `build\report.json`. The write policy is the
# independent `disk-write` feature, orthogonal to `selftest`: only this
# regression build writes disks (disposable QEMU test images), while
# production builds (`scripts\make-iso.ps1`, no features) mount FAT32
# read-only and never write or flush.
#
# The contract checked here is `[report] key=value` data (parsed into JSON and
# compared by key/value), plus QEMU/runner exit codes, decoded key events and
# screenshot pixel diffs. Free-form `[kernel]` log prose is never asserted on.
#
# Before building, a layering guard (`scripts/check_layers.py`) builds the
# top-level module dependency graph from crate::/$crate:: paths, brace
# imports, crate-root `use mod::` imports and macro bodies, then checks it
# against the dependency table in docs/DESIGN.md (C-LAYER-1): allowed edges
# only, drivers -> fs limited to fs::block, macros only expand to $crate::log,
# and the graph must be acyclic. A violation fails the run immediately.
#
# Modes:
#   1. uefi-disk    : UEFI disk image (OVMF + virtio-blk), legacy PIC/PIT
#   2. uefi-iso     : UEFI ISO (OVMF + CD-ROM), APIC-only + x2APIC
#   3. bios-iso     : BIOS ISO (SeaBIOS El Torito), legacy PIC/PIT
#   4. bios-apic    : BIOS ISO, no irq hint (auto -> APIC/xAPIC)
#   5. uefi-highmem : UEFI disk, 5 GiB RAM (allocator page > 4 GiB + heap)
#   6. bios-highmem : BIOS ISO, 5 GiB RAM (BIOS path also reaches > 4 GiB)
#   7. usb-apic     : UEFI disk, APIC-only, USB kbd+mouse only (no PS/2)
#   8. usb-legacy   : BIOS ISO, legacy PIC/PIT, USB kbd+mouse only (no PS/2)
#   8b. usb-hub     : UEFI disk, APIC-only, USB mouse behind a usb-hub on
#                     xhci.0 port 1 + USB keyboard on a root port (no PS/2)
#   9. storage-apic : UEFI disk, APIC-only, NVMe namespace with GPT partition
#  10. storage-sata : UEFI disk, APIC-only, SATA disk (MBR) on AHCI
#                     (9-10 also cover stage 6c partition scan + VFS self-tests,
#                      stage 6d FAT32 mount/read/write/persist on the disk and
#                      stage 6e runtime filesystem API + demo high-score/boot-log
#                      persistence on the mounted volume)
#  11. bios-hdd     : BIOS SATA disk, hybrid ISO on AHCI ide.0 (MBR boot code +
#                     512-byte stage 2 path), legacy PIC/PIT
#  12. uefi-hdd     : UEFI SATA disk, hybrid ISO on AHCI ide.0 (GPT ESP +
#                     512-byte BlockIO ISO-9660 path), APIC-only
#  13. bios-usb     : BIOS USB stick, hybrid ISO on xHCI usb-storage (MBR boot
#                     code + 512-byte stage 2 path), legacy PIC/PIT
#  14. uefi-usb     : UEFI USB stick, hybrid ISO on xHCI usb-storage (GPT ESP +
#                     512-byte BlockIO ISO-9660 path), APIC-only
#  15. acpi-poweroff / acpi-reboot : ACPI shutdown/reset on APIC-only backend
#
# Modes 1-6 keep the PS/2-only input path with no USB devices attached; modes
# 7-8 attach usb-kbd + usb-mouse on xhci.0 and pass the fw_cfg hint
# opt/snakeos/ps2=none so the kernel skips the 8042 and only USB HID feeds the
# input ring (keys, mouse motion, button press, cursor pixel diff). Modes
# 13-14 attach a USB mass-storage device (the hybrid ISO) so xHCI enumerates
# one non-HID device; the kernel still takes input from PS/2. Modes 11-14 boot
# the same hybrid SnakeOS.iso as a 512-byte-sector disk (BIOS MBR + stage 2,
# UEFI GPT ESP + loader BlockIO), while modes 1-4 keep covering the 2048-byte
# El Torito CD-ROM path.
#
# Logs, screenshots and report.json copies are kept in build\baseline\.
# Boot images are built once per run (reused when loader/kernel are unchanged)
# and the 15 QEMU chains run in parallel (`-Parallel N`; default 0 = auto,
# min(8, CPU count); 1 = one at a time). Each chain writes to its own
# build\baseline\work\<mode>\ dir.
# Timeout is not a tight fixed deadline: `-Timeout 0` (default) lets each
# chain run to completion under a generous safety ceiling, stop as soon as
# the kernel reports ready, and fail early on panic/FATAL, QEMU exit, or when
# the serial log stops making progress. Pass `-Timeout N` only to force a hard
# ceiling in seconds.
# Usage: scripts\check.ps1 [-Timeout 0] [-SkipBuild] [-Parallel 0]
$ErrorActionPreference = "Continue"  # cargo writes progress to stderr

$root = Split-Path -Parent $PSScriptRoot
$env:RUSTUP_HOME = Join-Path $root ".tools\toolchain\rustup"
$env:CARGO_HOME = Join-Path $root ".tools\toolchain\cargo"
$cargo = Join-Path $root ".tools\toolchain\cargo\bin\cargo.exe"

# The helper scripts only need the Python standard library; any Python 3 works.
. (Join-Path $PSScriptRoot "common.ps1")
$py = Find-Python
if (-not $py) {
    Write-Host "[baseline] FAIL: Python 3 not found (set PYTHON or add it to PATH)"
    exit 1
}
$pyExe = $py.Exe
$pyArgs = $py.Args

if (-not $SkipBuild -and -not (Test-Path $cargo)) {
    Write-Host "[baseline] FAIL: cargo not found: $cargo"
    exit 1
}
if (Test-Path $cargo) { Show-Toolchain -Cargo $cargo -Root $root }

$runner = Join-Path $root "scripts\run-qemu.py"
$buildDir = Join-Path $root "build"
$reportPath = Join-Path $buildDir "report.json"
$baseline = Join-Path $buildDir "baseline"
if (Test-Path $baseline) { Remove-Item -Recurse -Force $baseline }
New-Item -ItemType Directory -Force -Path $baseline | Out-Null

function Invoke-Capture {
    param(
        [string]$Exe,
        [string[]]$Arguments,
        [string]$LogPath
    )
    $lines = & $Exe @Arguments 2>&1 | ForEach-Object { "$_" }
    $code = $LASTEXITCODE
    $text = ($lines -join "`n")
    if ($LogPath) { Set-Content -Path $LogPath -Value $text -Encoding UTF8 }
    return @{ ExitCode = $code; Text = $text }
}

function Read-Json {
    param([string]$Path)
    if (-not (Test-Path $Path)) { return $null }
    try {
        return (Get-Content -Raw -Path $Path -Encoding UTF8 | ConvertFrom-Json)
    } catch {
        return $null
    }
}

# Structured report lookup: missing key returns $null.
function Rep {
    param($Report, [string]$Key)
    if ($null -eq $Report) { return $null }
    $prop = $Report.PSObject.Properties[$Key]
    if ($null -eq $prop) { return $null }
    if ($null -eq $prop.Value) { return $null }
    return [string]$prop.Value
}

# Decimal number from a report value; accepts 0x-prefixed hex too (the kernel
# reports addresses/ports in hex). Anything else returns $null.
function RepNum {
    param($Report, [string]$Key)
    $v = Rep $Report $Key
    if ($null -eq $v) { return $null }
    $s = $v.Trim()
    if ($s -match '^0[xX][0-9a-fA-F]+$') {
        try {
            return [double][Convert]::ToUInt64($s.Substring(2), 16)
        } catch {
            return $null
        }
    }
    $n = 0.0
    $ok = [double]::TryParse(
        $s,
        [System.Globalization.NumberStyles]::Float,
        [System.Globalization.CultureInfo]::InvariantCulture,
        [ref]$n
    )
    if ($ok) { return $n }
    return $null
}

function Add-Check {
    param($Checks, [string]$Name, [bool]$Pass)
    [void]$Checks.Add(@{ Name = $Name; Pass = $Pass })
}

$failed = $false
$summary = New-Object System.Collections.ArrayList
$timeoutText = $Timeout.ToString([System.Globalization.CultureInfo]::InvariantCulture)
if ($Parallel -le 0) {
    $Parallel = [Math]::Min(8, [Math]::Max(2, [Environment]::ProcessorCount))
}
if ($Timeout -le 0) {
    Write-Host "[baseline] timeout: auto (per-chain safety ceiling, early exit on ready/stall)"
} else {
    Write-Host "[baseline] timeout: $Timeout s hard ceiling per chain"
}
Write-Host "[baseline] parallel: $Parallel chain(s) at a time"

Push-Location $root
try {
    # Layering guard: build the real top-level module dependency graph
    # (crate::/$crate:: paths, brace imports, crate-root `use mod::`, macro
    # bodies) and check it against the dependency table in docs/DESIGN.md
    # (C-LAYER-1): allowed edges only, drivers -> fs limited to fs::block,
    # macros may only expand to $crate::log, and the graph must be acyclic.
    $layerScript = Join-Path $root "scripts\check_layers.py"
    $layerOut = & $pyExe @($layerScript) 2>&1 | ForEach-Object { "$_" }
    $layerCode = $LASTEXITCODE
    $layerOut | ForEach-Object { Write-Host $_ }
    if ($layerCode -ne 0) {
        Write-Host "[baseline] FAIL: source layering violations (see above)"
        exit 1
    }

    # Fixture guard: shared test-volume constants must match between the
    # host tooling (tools/mkfat.py) and the kernel self-tests.
    $fixScript = Join-Path $root "scripts\check_fixtures.py"
    $fixOut = & $pyExe @($fixScript) 2>&1 | ForEach-Object { "$_" }
    $fixCode = $LASTEXITCODE
    $fixOut | ForEach-Object { Write-Host $_ }
    if ($fixCode -ne 0) {
        Write-Host "[baseline] FAIL: fixture constant mismatch (see above)"
        exit 1
    }

    if (-not $SkipBuild) {
        Write-Host "[baseline] building snake-loader (x86_64-unknown-uefi)..."
        $b1 = Invoke-Capture -Exe $cargo -LogPath (Join-Path $baseline "build-loader.log") `
            -Arguments @("build", "--release", "-p", "snake-loader", "--target", "x86_64-unknown-uefi")
        Write-Host "[baseline] building snake-kernel (x86_64-unknown-none, --features selftest,disk-write)..."
        $b2 = Invoke-Capture -Exe $cargo -LogPath (Join-Path $baseline "build-kernel.log") `
            -Arguments @("build", "--release", "-p", "snake-kernel", "--target", "x86_64-unknown-none", "--features", "selftest,disk-write")
        if ($b1.ExitCode -ne 0 -or $b2.ExitCode -ne 0) {
            Write-Host "[baseline] FAIL: build failed (loader exit $($b1.ExitCode), kernel exit $($b2.ExitCode))"
            if ($b1.ExitCode -ne 0) {
                ($b1.Text -split "`n" | Select-Object -Last 15) | ForEach-Object { Write-Host ("  " + $_) }
            }
            if ($b2.ExitCode -ne 0) {
                ($b2.Text -split "`n" | Select-Object -Last 15) | ForEach-Object { Write-Host ("  " + $_) }
            }
            exit 1
        }
    } else {
        Write-Host "[baseline] skipping cargo build (-SkipBuild)"
    }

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

    # Build both boot images once per check (reused when loader/kernel are
    # unchanged) so parallel chains never race on the same output file.
    $prepLog = Join-Path $baseline "prepare-images.log"
    $prep = Invoke-Capture -Exe $pyExe -LogPath $prepLog -Arguments @($runner, "--prepare-images")
    if ($prep.ExitCode -ne 0) {
        Write-Host "[baseline] FAIL: boot image preparation failed"
        ($prep.Text -split "`n" | Select-Object -Last 15) | ForEach-Object { Write-Host ("  " + $_) }
        exit 1
    }
    ($prep.Text -split "`n") | Where-Object { $_ -match '^\[run\]' } | ForEach-Object { Write-Host $_ }

    # Optional parallel pre-run: launch up to $Parallel runner processes, each
    # isolated by --run-dir and a distinct monitor port. The sequential loop
    # below then only reads their logs/artifacts and runs the assertions.
    $preRun = @{}
    if ($Parallel -gt 1) {
        Write-Host "[baseline] launching $($modes.Count) QEMU chains, up to $Parallel in parallel"
        $workRoot = Join-Path $baseline "work"
        New-Item -ItemType Directory -Force -Path $workRoot | Out-Null
        $queue = New-Object System.Collections.Queue
        $idx = 0
        foreach ($m in $modes) {
            $queue.Enqueue(@{ Mode = $m; Index = $idx })
            $idx++
        }
        $active = New-Object System.Collections.ArrayList
        while ($queue.Count -gt 0 -or $active.Count -gt 0) {
            while ($active.Count -lt $Parallel -and $queue.Count -gt 0) {
                $item = $queue.Dequeue()
                $m = $item.Mode
                $mName = $m.Name
                $work = Join-Path $workRoot $mName
                New-Item -ItemType Directory -Force -Path $work | Out-Null
                $outLog = Join-Path $baseline "$mName.log"
                $errLog = Join-Path $baseline "$mName.stderr.log"
                $port = 45600 + $item.Index * 2
                $argParts = @()
                if ($pyArgs) { $argParts += @($pyArgs) }
                $argParts += "`"$runner`""
                foreach ($a in $m.RunArgs) { $argParts += "`"$a`"" }
                $argParts += @("--run-dir", "`"$work`"", "--monitor-port", "$port")
                # Use System.Diagnostics.Process directly: Windows PowerShell
                # 5.1's Start-Process chokes when the environment contains both
                # HTTPS_PROXY and https_proxy (Git Bash sets both).
                $psi = New-Object System.Diagnostics.ProcessStartInfo
                $psi.FileName = $pyExe
                $psi.Arguments = ($argParts -join " ")
                $psi.UseShellExecute = $false
                $psi.CreateNoWindow = $true
                $psi.RedirectStandardOutput = $true
                $psi.RedirectStandardError = $true
                $proc = New-Object System.Diagnostics.Process
                $proc.StartInfo = $psi
                [void]$proc.Start()
                $outTask = $proc.StandardOutput.ReadToEndAsync()
                $errTask = $proc.StandardError.ReadToEndAsync()
                [void]$active.Add(@{
                    Name = $mName
                    Proc = $proc
                    OutTask = $outTask
                    ErrTask = $errTask
                    Out = $outLog
                    Err = $errLog
                })
            }
            Start-Sleep -Milliseconds 100
            for ($i = $active.Count - 1; $i -ge 0; $i--) {
                $entry = $active[$i]
                if ($entry.Proc.HasExited) {
                    $entry.Proc.WaitForExit()
                    $outText = [string]$entry.OutTask.Result
                    $errText = [string]$entry.ErrTask.Result
                    Set-Content -Path $entry.Out -Value $outText -Encoding UTF8
                    if ($errText) { Set-Content -Path $entry.Err -Value $errText -Encoding UTF8 }
                    $preRun[$entry.Name] = @{
                        ExitCode = $entry.Proc.ExitCode
                        Out = $entry.Out
                        Err = $entry.Err
                    }
                    $active.RemoveAt($i)
                }
            }
        }
    }

    foreach ($mode in $modes) {
        $name = $mode.Name
        Write-Host ""
        Write-Host "[baseline] running $name : $($mode.Label)"

        $logPath = Join-Path $baseline "$name.log"
        $workDir = Join-Path (Join-Path $baseline "work") $name
        if ($preRun.ContainsKey($name)) {
            $outText = ""
            if (Test-Path $preRun[$name].Out) {
                $outText = [string](Get-Content -Raw -Path $preRun[$name].Out -ErrorAction SilentlyContinue)
            }
            if (Test-Path $preRun[$name].Err) {
                $errText = [string](Get-Content -Raw -Path $preRun[$name].Err -ErrorAction SilentlyContinue)
                if ($errText) { $outText = $outText + "`n" + $errText }
            }
            $r = @{ ExitCode = $preRun[$name].ExitCode; Text = $outText }
            $runReportPath = Join-Path $workDir "report.json"
            $runSerial = Join-Path $workDir "serial.log"
            $runShotDir = $workDir
        } else {
            # Overwrite with an empty summary instead of deleting: a stale report
            # must never be mistaken for this run's output, and avoiding the delete
            # keeps repeated regressions free of filesystem-delete confirmations.
            Set-Content -Path $reportPath -Value '{}' -Encoding UTF8
            $runArgs = @($runner) + $mode.RunArgs
            $r = Invoke-Capture -Exe $pyExe -Arguments $runArgs -LogPath $logPath
            $runReportPath = $reportPath
            $runSerial = Join-Path $buildDir "serial.log"
            $runShotDir = $buildDir
        }
        $text = $r.Text
        $sum = Read-Json $runReportPath
        $rep = $null
        if ($null -ne $sum) { $rep = $sum.report }
        if (Test-Path $runReportPath) {
            Copy-Item $runReportPath (Join-Path $baseline "$name.report.json") -Force
        }

        if (Test-Path $runSerial) {
            Copy-Item $runSerial (Join-Path $baseline "$name.serial.log") -Force
        }
        foreach ($shot in @("screen-1", "screen-2", "screen-3")) {
            $src = Join-Path $runShotDir "$shot.png"
            if (Test-Path $src) {
                Copy-Item $src (Join-Path $baseline "$name-$shot.png") -Force
            }
        }

        $checks = New-Object System.Collections.ArrayList

        # ---- runner / boot ---------------------------------------------------
        Add-Check $checks "QEMU runner exit 0" ($r.ExitCode -eq 0)
        Add-Check $checks "structured report.json produced" ($null -ne $sum)
        Add-Check $checks "kernel reached demo loop (report kernel.ready)" (($null -ne $sum) -and ($sum.ready -eq $true))
        Add-Check $checks "no panic marker" (-not ($text -match "!!! PANIC !!!|\[kernel\] FATAL:"))
        Add-Check $checks "boot source = $($mode.Source)" ((Rep $rep "boot.source") -eq $mode.Source)
        Add-Check $checks "boot ABI version 4" ((Rep $rep "boot.abi") -eq "4")
        Add-Check $checks "boot irq_mode = $($mode.IrqModeCode)" ((Rep $rep "boot.irq_mode") -eq $mode.IrqModeCode)
        Add-Check $checks "boot post_action = 0 (no action requested)" ((Rep $rep "boot.post_action") -eq "0")
        $ps2Code = "0"
        if ($mode.NoPs2) { $ps2Code = "1" }
        Add-Check $checks "boot ps2_mode = $ps2Code" ((Rep $rep "boot.ps2_mode") -eq $ps2Code)
        Add-Check $checks "kernel base/entry reported" ((Rep $rep "boot.kernel_base") -ne $null -and (Rep $rep "boot.kernel_entry") -ne $null)

        # ---- paging / memory -------------------------------------------------
        Add-Check $checks "paging: own tables active, NX=1 WP=1, mappings" `
            ((Rep $rep "paging.nx") -eq "1" -and (Rep $rep "paging.wp") -eq "1" -and (RepNum $rep "paging.mapped_2m") -gt 0 -and (RepNum $rep "paging.table_pages") -gt 0)
        Add-Check $checks "paging: protection self-test 5/5 faults" `
            ((Rep $rep "paging.selftest") -eq "ok" -and (Rep $rep "paging.faults") -eq "5/5")
        Add-Check $checks "paging: 2MiB split/merge round trip" ((Rep $rep "paging.splitmerge") -eq "ok")
        Add-Check $checks "mem: allocator self-test + DMA region ok" `
            ((Rep $rep "mem.selftest") -eq "ok" -and (Rep $rep "mem.dma") -eq "ok")
        Add-Check $checks "mem: allocator stats reported (regions/low/high/free/max_phys)" `
            ((RepNum $rep "mem.regions") -gt 0 -and (RepNum $rep "mem.low_pages") -gt 0 -and (RepNum $rep "mem.free_pages") -gt 0 -and (RepNum $rep "mem.max_phys_end") -gt 0)
        if ($mode.HighMem) {
            Add-Check $checks "mem: page above 4 GiB allocated/written/freed" `
                ((Rep $rep "mem.high") -eq "1" -and (RepNum $rep "mem.high_pages") -gt 0)
        } else {
            Add-Check $checks "mem: high-memory test skipped (no RAM above 4 GiB)" ((Rep $rep "mem.high") -eq "0")
        }
        Add-Check $checks "vmem: self-test (double map, attributes, RO/NX, SMEP/SMAP, split/merge)" `
            ((Rep $rep "vmem.selftest") -eq "ok" -and (Rep $rep "vmem.attrs") -eq "ok" -and (Rep $rep "vmem.perms") -eq "ok")
        Add-Check $checks "cpu: PAT WC, PCID (when supported), SMEP, SMAP enabled" `
            ((Rep $rep "cpu.pat") -eq "1" -and ((Rep $rep "cpu.pcid") -eq "0" -or (Rep $rep "cpu.pcid") -eq "1") -and (Rep $rep "cpu.smep") -eq "1" -and (Rep $rep "cpu.smap") -eq "1")
        Add-Check $checks "heap: self-test ok (Box/Vec/String/align/churn/leak-free)" `
            ((Rep $rep "heap.selftest") -eq "ok" -and (RepNum $rep "heap.reserved_kib") -gt 0 -and (Rep $rep "heap.live_bytes") -eq "0")
        Add-Check $checks "framebuffer mapped WC in vmem window" `
            ((Rep $rep "vmem.fb_mem") -eq "WC" -and (RepNum $rep "gfx.back_buffer_kib") -gt 0 -and (RepNum $rep "video.width") -gt 0)
        Add-Check $checks "video mode + back buffer reported" `
            ((RepNum $rep "video.height") -gt 0 -and (RepNum $rep "video.stride") -gt 0 -and (Rep $rep "video.format") -ne $null -and (RepNum $rep "gfx.back_buffer_kib") -gt 0)

        # ---- threads ---------------------------------------------------------
        Add-Check $checks "thread: scheduler ready (boot + idle, guard pages)" ((Rep $rep "thread.ready") -eq "1")
        Add-Check $checks "thread: context switch self-test" ((Rep $rep "thread.context") -eq "ok" -and (Rep $rep "thread.selftest") -eq "ok")
        Add-Check $checks "thread: tick preemption + FPU/SSE state + sleep/wake" `
            ((Rep $rep "thread.preempt") -eq "ok" -and (Rep $rep "thread.fpu") -eq "ok" -and (Rep $rep "thread.sleep") -eq "ok")
        Add-Check $checks "thread: preemptive scheduler active" ((Rep $rep "thread.sched") -eq "ok")
        Add-Check $checks "thread: stack guard page + unmapped on join" ((Rep $rep "thread.guard") -eq "ok")
        Add-Check $checks "thread: detach auto-reclaim" ((Rep $rep "thread.detach") -eq "ok")
        Add-Check $checks "thread: tid churn + stack slot reuse" ((Rep $rep "thread.churn") -eq "ok")
        Add-Check $checks "thread: mixed preemption stress / leak-free" ((Rep $rep "thread.stress") -eq "ok")

        # ---- synchronization -------------------------------------------------
        foreach ($k in @("spinlock", "mutex", "semaphore", "completion", "misuse")) {
            Add-Check $checks "sync: $k self-test" ((Rep $rep "sync.$k") -eq "ok")
        }
        Add-Check $checks "sync: selftest completed" ((Rep $rep "sync.selftest") -eq "ok")

        # ---- PCI / device model / DMA ---------------------------------------
        Add-Check $checks "pci: ECAM access selected from MCFG" ((Rep $rep "pci.access") -eq "ecam" -and (RepNum $rep "pci.ecam_segments") -gt 0)
        Add-Check $checks "pci: devices enumerated (MSI/MSI-X counts)" `
            ((RepNum $rep "pci.devices") -gt 0 -and (Rep $rep "pci.msi") -ne $null -and (Rep $rep "pci.msix") -ne $null)
        Add-Check $checks "pci: config self-test (ECAM vs legacy, BAR/cap sane)" ((Rep $rep "pci.selftest") -eq "ok")
        Add-Check $checks "device: model ready (MMIO/IO resources distributed)" `
            ((RepNum $rep "device.total") -gt 0 -and (RepNum $rep "device.mmio") -gt 0 -and (RepNum $rep "device.bound") -ge 1)
        Add-Check $checks "device: model self-test (match/probe/timeout/BAR/vector contract)" ((Rep $rep "device.selftest") -eq "ok")
        Add-Check $checks "dma: buffer self-test" ((Rep $rep "dma.buffer") -eq "ok")
        Add-Check $checks "dma: edu DMA round-trip" ((Rep $rep "dma.edu") -eq "ok")

        # ---- block layer / NVMe (stage 6a) ----------------------------------
        Add-Check $checks "block: abstraction self-test (mock disk, bounds, registry)" `
            ((Rep $rep "block.selftest") -eq "ok")
        Add-Check $checks "partition: MBR/GPT parser + CRC32 + slice self-test" `
            ((Rep $rep "partition.mbr") -eq "ok" -and (Rep $rep "partition.gpt") -eq "ok" -and (Rep $rep "partition.slice") -eq "ok" -and (Rep $rep "partition.selftest") -eq "ok")
        Add-Check $checks "cache: block cache self-test (hit/LRU writeback/flush/bounds)" `
            ((Rep $rep "cache.hit") -eq "ok" -and (Rep $rep "cache.lru") -eq "ok" -and (Rep $rep "cache.flush") -eq "ok" -and (Rep $rep "cache.bounds") -eq "ok" -and (Rep $rep "cache.selftest") -eq "ok")
        Add-Check $checks "vfs: path/mount/io/dir + MBR/GPT partition-cache chain self-test" `
            ((Rep $rep "vfs.path") -eq "ok" -and (Rep $rep "vfs.mount") -eq "ok" -and (Rep $rep "vfs.io") -eq "ok" -and (Rep $rep "vfs.dir") -eq "ok" -and (Rep $rep "vfs.partition") -eq "ok" -and (Rep $rep "vfs.selftest") -eq "ok")
        Add-Check $checks "fat32: BPB/FSInfo/chain/IO/dir/VFS self-test on in-memory volume" `
            ((Rep $rep "fs.bpb") -eq "ok" -and (Rep $rep "fs.chain") -eq "ok" -and (Rep $rep "fs.io") -eq "ok" -and (Rep $rep "fs.dir") -eq "ok" -and (Rep $rep "fs.vfs") -eq "ok" -and (Rep $rep "fs.selftest") -eq "ok")
        Add-Check $checks "fs: runtime write policy = read-write (selftest+disk-write build; production build is read-only)" `
            ((Rep $rep "fs.runtime.mode") -eq "read-write")
        if (-not $mode.Nvme -and -not $mode.Sata -and -not $mode.HddIso) {
            Add-Check $checks "partition: no data disk attached -> 0 devices, scheme none" `
                ((Rep $rep "partition.devices") -eq "0" -and (Rep $rep "partition.scheme") -eq "none" -and (Rep $rep "partition.count") -eq "0")
        }
        if ($mode.Nvme) {
            Add-Check $checks "nvme: controller present, identify ok, version/serial/model reported" `
                ((Rep $rep "nvme.present") -eq "1" -and (Rep $rep "nvme.identify") -eq "ok" -and (Rep $rep "nvme.version") -ne $null -and (Rep $rep "nvme.serial") -ne $null -and (Rep $rep "nvme.model") -ne $null)
            Add-Check $checks "nvme: namespace geometry (namespaces >= 1, nsze > 0, lba 512 B, io depth >= 2)" `
                ((RepNum $rep "nvme.namespaces") -ge 1 -and (RepNum $rep "nvme.nsze") -gt 0 -and (Rep $rep "nvme.lba_size") -eq "512" -and (RepNum $rep "nvme.io_depth") -ge 2)
            Add-Check $checks "nvme: read/write/flush round-trip self-test (sector restored)" `
                ((Rep $rep "nvme.read") -eq "ok" -and (Rep $rep "nvme.write") -eq "ok" -and (Rep $rep "nvme.flush") -eq "ok" -and (Rep $rep "nvme.selftest") -eq "ok")
            Add-Check $checks "nvme: completions interrupt-driven (MSI-X/MSI on APIC backend)" `
                ((Rep $rep "nvme.irq") -eq "msi")
            Add-Check $checks "partition: GPT basic-data partition found on NVMe disk (SNAKEOS, LBA 2048, 30687 blocks)" `
                ((Rep $rep "partition.devices") -eq "1" -and (Rep $rep "partition.scheme") -eq "gpt" -and (Rep $rep "partition.count") -eq "1" -and (Rep $rep "partition.first.type") -eq "basic-data" -and (Rep $rep "partition.first.start") -eq "2048" -and (Rep $rep "partition.first.blocks") -eq "30687" -and (Rep $rep "partition.first.name") -eq "SNAKEOS")
            Add-Check $checks "fs: FAT32 volume mounted on NVMe GPT partition (label SNAKEOS-RS, 30183 clusters x 512 B, HELLO.TXT + DOCS/README.TXT)" `
                ((Rep $rep "fs.present") -eq "1" -and (Rep $rep "fs.volume") -eq "fat32" -and (Rep $rep "fs.label") -eq "SNAKEOS-RS" -and (Rep $rep "fs.cluster_bytes") -eq "512" -and (Rep $rep "fs.clusters") -eq "30183" -and (Rep $rep "fs.readdir") -eq "ok" -and (Rep $rep "fs.hello") -eq "ok" -and (Rep $rep "fs.subdir") -eq "ok")
            Add-Check $checks "fs: multi-cluster write/truncate/unlink + mkdir on NVMe disk" `
                ((Rep $rep "fs.write") -eq "ok" -and (Rep $rep "fs.mkdir") -eq "ok")
            Add-Check $checks "fs: persistence marker on NVMe disk (created on first boot, ok after remount)" `
                (@("created", "ok") -contains (Rep $rep "fs.persist"))
            Add-Check $checks "fs: runtime volume mounted on NVMe (fs.runtime=mounted, nvme0, SNAKEOS-RS, 30183 clusters)" `
                ((Rep $rep "fs.runtime") -eq "mounted" -and (Rep $rep "fs.runtime.device") -eq "nvme0" -and (Rep $rep "fs.runtime.label") -eq "SNAKEOS-RS" -and (Rep $rep "fs.runtime.clusters") -eq "30183")
            Add-Check $checks "fs: runtime API self-test ok (read_file HELLO.TXT, write/read/stat/list/unlink API.TXT)" `
                ((Rep $rep "fs.api") -eq "ok")
        } else {
            Add-Check $checks "nvme: no controller attached -> skipped (present=0, identify=skipped)" `
                ((Rep $rep "nvme.present") -eq "0" -and (Rep $rep "nvme.identify") -eq "skipped")
        }

        # ---- AHCI / SATA (stage 6b) -----------------------------------------
        if ($mode.Sata) {
            Add-Check $checks "ahci: controller + SATA disk present, identify ok, version/model reported" `
                ((Rep $rep "ahci.present") -eq "1" -and (Rep $rep "ahci.identify") -eq "ok" -and (Rep $rep "ahci.type") -eq "sata" -and (Rep $rep "ahci.version") -ne $null -and (Rep $rep "ahci.model") -ne $null)
            Add-Check $checks "ahci: geometry (port >= 0, sectors > 0, lba 512 B)" `
                ((RepNum $rep "ahci.port") -ge 0 -and (RepNum $rep "ahci.sectors") -gt 0 -and (Rep $rep "ahci.lba_size") -eq "512")
            Add-Check $checks "ahci: read/write/flush round-trip self-test (sector restored)" `
                ((Rep $rep "ahci.read") -eq "ok" -and (Rep $rep "ahci.write") -eq "ok" -and (Rep $rep "ahci.flush") -eq "ok" -and (Rep $rep "ahci.selftest") -eq "ok")
            Add-Check $checks "ahci: completions interrupt-driven (MSI on APIC backend)" `
                ((Rep $rep "ahci.irq") -eq "msi")
            Add-Check $checks "partition: MBR FAT32 partition found on SATA disk (type 0x0C, LBA 2048, 30720 blocks)" `
                ((Rep $rep "partition.devices") -eq "1" -and (Rep $rep "partition.scheme") -eq "mbr" -and (Rep $rep "partition.count") -eq "1" -and (Rep $rep "partition.first.type") -eq "fat32" -and (Rep $rep "partition.first.start") -eq "2048" -and (Rep $rep "partition.first.blocks") -eq "30720" -and (Rep $rep "partition.first.name") -eq "-")
            Add-Check $checks "fs: FAT32 volume mounted on SATA MBR partition (label SNAKEOS-RS, 30214 clusters x 512 B, HELLO.TXT + DOCS/README.TXT)" `
                ((Rep $rep "fs.present") -eq "1" -and (Rep $rep "fs.volume") -eq "fat32" -and (Rep $rep "fs.label") -eq "SNAKEOS-RS" -and (Rep $rep "fs.cluster_bytes") -eq "512" -and (Rep $rep "fs.clusters") -eq "30214" -and (Rep $rep "fs.readdir") -eq "ok" -and (Rep $rep "fs.hello") -eq "ok" -and (Rep $rep "fs.subdir") -eq "ok")
            Add-Check $checks "fs: multi-cluster write/truncate/unlink + mkdir on SATA disk" `
                ((Rep $rep "fs.write") -eq "ok" -and (Rep $rep "fs.mkdir") -eq "ok")
            Add-Check $checks "fs: persistence marker on SATA disk (created on first boot, ok after remount)" `
                (@("created", "ok") -contains (Rep $rep "fs.persist"))
            Add-Check $checks "fs: runtime volume mounted on SATA (fs.runtime=mounted, ahci0, SNAKEOS-RS, 30214 clusters)" `
                ((Rep $rep "fs.runtime") -eq "mounted" -and (Rep $rep "fs.runtime.device") -eq "ahci0" -and (Rep $rep "fs.runtime.label") -eq "SNAKEOS-RS" -and (Rep $rep "fs.runtime.clusters") -eq "30214")
            Add-Check $checks "fs: runtime API self-test ok (read_file HELLO.TXT, write/read/stat/list/unlink API.TXT)" `
                ((Rep $rep "fs.api") -eq "ok")
        } elseif ($mode.HddIso) {
            Add-Check $checks "ahci: hybrid ISO boot disk present, identify + read/write/flush selftest ok" `
                ((Rep $rep "ahci.present") -eq "1" -and (Rep $rep "ahci.identify") -eq "ok" -and (Rep $rep "ahci.type") -eq "sata" -and (RepNum $rep "ahci.sectors") -gt 0 -and (Rep $rep "ahci.lba_size") -eq "512" -and (Rep $rep "ahci.read") -eq "ok" -and (Rep $rep "ahci.write") -eq "ok" -and (Rep $rep "ahci.flush") -eq "ok" -and (Rep $rep "ahci.selftest") -eq "ok")
            $wantAhciIrq = if ((Rep $rep "irq.backend") -eq "apic") { "msi" } else { "poll" }
            Add-Check $checks "ahci: completion path follows the interrupt backend ($wantAhciIrq)" `
                ((Rep $rep "ahci.irq") -eq $wantAhciIrq)
            Add-Check $checks "partition: hybrid ISO disk has GPT with the EFI System Partition (2880 blocks)" `
                ((Rep $rep "partition.devices") -eq "1" -and (Rep $rep "partition.scheme") -eq "gpt" -and (Rep $rep "partition.count") -eq "1" -and (Rep $rep "partition.first.type") -eq "other" -and (RepNum $rep "partition.first.start") -gt 0 -and (RepNum $rep "partition.first.blocks") -eq 2880 -and (Rep $rep "partition.first.name") -eq "EFI System")
        } else {
            Add-Check $checks "ahci: no SATA disk attached -> skipped (present=0, identify=skipped)" `
                ((Rep $rep "ahci.present") -eq "0" -and (Rep $rep "ahci.identify") -eq "skipped")
        }
        if (-not $mode.Nvme -and -not $mode.Sata) {
            Add-Check $checks "fs: no FAT32 data volume on the boot medium -> skipped (present=0)" `
                ((Rep $rep "fs.present") -eq "0" -and (Rep $rep "fs.volume") -eq "none" -and (Rep $rep "fs.label") -eq "-" -and (Rep $rep "fs.cluster_bytes") -eq "0" -and (Rep $rep "fs.clusters") -eq "0" -and (Rep $rep "fs.readdir") -eq "skipped" -and (Rep $rep "fs.hello") -eq "skipped" -and (Rep $rep "fs.subdir") -eq "skipped" -and (Rep $rep "fs.write") -eq "skipped" -and (Rep $rep "fs.mkdir") -eq "skipped" -and (Rep $rep "fs.persist") -eq "skipped")
            Add-Check $checks "fs: runtime volume not mounted (fs.runtime=none, fs.api=skipped)" `
                ((Rep $rep "fs.runtime") -eq "none" -and (Rep $rep "fs.runtime.device") -eq "-" -and (Rep $rep "fs.runtime.label") -eq "-" -and (Rep $rep "fs.runtime.clusters") -eq "0" -and (Rep $rep "fs.api") -eq "skipped")
            Add-Check $checks "demo: no filesystem -> high score not persisted (loaded 0, best 0, saved none), boot log not saved (count 0)" `
                ((Rep $rep "fs.hiscore.loaded") -eq "0" -and (Rep $rep "fs.hiscore.best") -eq "0" -and (Rep $rep "fs.hiscore.saved") -eq "none" -and (Rep $rep "fs.bootlog") -eq "0" -and (Rep $rep "fs.bootlog.saved") -eq "failed")
        } else {
            $hiBest = RepNum $rep "fs.hiscore.best"
            $hiLoaded = RepNum $rep "fs.hiscore.loaded"
            $hiSaved = Rep $rep "fs.hiscore.saved"
            $hiConsistent = $false
            if ($null -ne $hiBest -and $null -ne $hiLoaded) {
                if ($hiSaved -eq "none") {
                    $hiConsistent = ($hiBest -eq $hiLoaded)
                } else {
                    $savedNum = RepNum $rep "fs.hiscore.saved"
                    $hiConsistent = ($null -ne $savedNum -and $savedNum -eq $hiBest -and $hiBest -gt $hiLoaded)
                }
            }
            Add-Check $checks "demo: high score persisted to /SNAKE.HI (4 key presses scored, loaded/best/saved consistent)" `
                ($null -ne $hiBest -and $hiBest -ge 4 -and $hiConsistent)
            Add-Check $checks "demo: boot counter persisted to /SNAKE.LOG (count >= 1, saved ok)" `
                ((RepNum $rep "fs.bootlog") -ge 1 -and (Rep $rep "fs.bootlog.saved") -eq "ok")
        }

        # ---- ACPI ------------------------------------------------------------
        Add-Check $checks "acpi: RSDP -> XSDT/RSDT parsed, APIC MMIO mapped" `
            ((Rep $rep "acpi.present") -eq "1" -and ((Rep $rep "acpi.sdt") -eq "xsdt" -or (Rep $rep "acpi.sdt") -eq "rsdt") -and (RepNum $rep "acpi.tables") -gt 0 -and (RepNum $rep "acpi.parsed") -gt 0 -and (Rep $rep "acpi.apic_mmio_ready") -eq "1")
        Add-Check $checks "acpi: MADT LAPIC + IOAPIC + ISO tables" `
            ((Rep $rep "acpi.madt") -eq "1" -and (RepNum $rep "acpi.cpus") -gt 0 -and (RepNum $rep "acpi.ioapics") -gt 0 -and (RepNum $rep "acpi.iso_count") -gt 0)
        Add-Check $checks "acpi: MADT ISO ISA0 -> GSI2" `
            ((Rep $rep "acpi.iso_isa0_gsi") -eq "2" -and (Rep $rep "acpi.iso_isa0_flags") -eq "0x0")
        Add-Check $checks "acpi: FADT poweroff/PM timer/reset/_S5" `
            ((Rep $rep "acpi.fadt") -eq "1" -and (RepNum $rep "acpi.pm1a_cnt") -gt 0 -and (RepNum $rep "acpi.pm_tmr") -gt 0 -and (RepNum $rep "acpi.reset_reg") -gt 0)
        Add-Check $checks "acpi: MCFG ECAM segments" ((Rep $rep "acpi.mcfg") -eq "1" -and (RepNum $rep "acpi.mcfg_segments") -gt 0)
        Add-Check $checks "acpi: HPET registered + counter running" `
            ((Rep $rep "acpi.hpet") -eq "1" -and (Rep $rep "acpi.hpet_ready") -eq "1" -and (RepNum $rep "acpi.hpet_period_ns") -gt 0 -and (RepNum $rep "acpi.hpet_timers") -gt 0)
        Add-Check $checks "acpi: selftest ok" ((Rep $rep "acpi.selftest") -eq "ok")

        # ---- interrupt / timer backend --------------------------------------
        if ($mode.Backend -eq "legacy") {
            $expectedHint = "legacy"
            Add-Check $checks "irq: hint legacy -> PIC/PIT backend" `
                ((Rep $rep "irq.mode") -eq $expectedHint -and (Rep $rep "irq.backend") -eq "pic" -and (Rep $rep "irq.pic_remap") -eq "1" -and (Rep $rep "irq.pit_hz") -eq "1000")
            Add-Check $checks "irq: APIC never initialised on legacy backend" `
                ((Rep $rep "irq.x2apic") -eq $null -and (Rep $rep "irq.timer_counts_per_ms") -eq $null)
            Add-Check $checks "irq: MSI skipped on legacy PIC backend" ((Rep $rep "irq.msi") -eq "skipped")
        } else {
            $expectedHint = if ($mode.Hint) { $mode.Hint } else { "auto" }
            $x2 = if ($mode.X2Apic) { "1" } else { "0" }
            Add-Check $checks "irq: hint $expectedHint -> APIC backend, x2apic=$x2" `
                ((Rep $rep "irq.mode") -eq $expectedHint -and (Rep $rep "irq.backend") -eq "apic" -and (Rep $rep "irq.x2apic") -eq $x2)
            Add-Check $checks "irq: LAPIC/IOAPIC mapped, spurious vector 47" `
                ((Rep $rep "irq.lapic_base") -eq "0xfee00000" -and (RepNum $rep "irq.ioapic_entries") -gt 0 -and (Rep $rep "irq.spurious_vec") -eq "47")
            if ($mode.NoPs2) {
                Add-Check $checks "irq: PS/2 lines not routed (gsi_kbd/gsi_mouse absent)" `
                    ($null -eq (Rep $rep "irq.gsi_kbd") -and $null -eq (Rep $rep "irq.gsi_mouse"))
            } else {
                Add-Check $checks "irq: keyboard GSI1, mouse GSI12" `
                    ((Rep $rep "irq.gsi_kbd") -eq "1" -and (Rep $rep "irq.gsi_mouse") -eq "12")
            }
            Add-Check $checks "irq: timer calibrated from HPET/PM timer at 1000 Hz" `
                ((RepNum $rep "irq.timer_counts_per_ms") -gt 0 -and (Rep $rep "irq.timer_hz") -eq "1000" -and ((Rep $rep "irq.timer_source") -eq "HPET" -or (Rep $rep "irq.timer_source") -eq "PM timer"))
            Add-Check $checks "irq: MSI delivery via edu (vector 48, 2 interrupts)" `
                ((Rep $rep "irq.msi") -eq "ok" -and (Rep $rep "irq.msi_hits") -eq "2")
            $hasMsix = (RepNum $rep "pci.msix") -gt 0
            $msixOk = if ($hasMsix) { (Rep $rep "irq.msix") -eq "table_ok" -or (Rep $rep "irq.msix") -eq "skipped_bound" } else { (Rep $rep "irq.msix") -eq "no_device" }
            Add-Check $checks "irq: MSI-X table programmed/restored (or skipped when no unbound MSI-X device)" $msixOk
        }
        Add-Check $checks "irq: vector pool ownership self-test" ((Rep $rep "irq.selftest") -eq "ok" -and (Rep $rep "irq.vector_base") -eq "48" -and (Rep $rep "irq.vector_count") -eq "16")

        # ---- xHCI (stage 5b / 5d helpers) -----------------------------------
        Add-Check $checks "xhci: controller present, reset/running, No-Op ok, protocol helpers ok" `
            ((Rep $rep "xhci.present") -eq "1" -and (Rep $rep "xhci.reset") -eq "ok" -and (Rep $rep "xhci.state") -eq "running" -and (Rep $rep "xhci.noop") -eq "ok" -and (Rep $rep "xhci.selftest") -eq "ok" -and (Rep $rep "xhci.ep_selftest") -eq "ok")
        Add-Check $checks "xhci: capability registers sane (slots/ports/intrs/ctx)" `
            ((Rep $rep "xhci.controllers") -eq "1" -and (RepNum $rep "xhci.slots") -gt 0 -and (RepNum $rep "xhci.ports") -gt 0 -and (RepNum $rep "xhci.intrs") -gt 0 -and ((Rep $rep "xhci.ctx_size") -eq "32" -or (Rep $rep "xhci.ctx_size") -eq "64") -and (Rep $rep "xhci.version") -ne $null)
        if ($mode.Backend -eq "legacy") {
            Add-Check $checks "xhci: polled mode on legacy PIC backend (no MSI/MSI-X)" `
                ((Rep $rep "xhci.irq") -eq "poll" -and (RepNum $rep "xhci.irq_hits") -eq 0)
            Add-Check $checks "xhci: firmware handover + scratchpad count reported" `
                ($null -ne (Rep $rep "xhci.legacy") -and (RepNum $rep "xhci.scratchpads") -eq 0)
        } else {
            Add-Check $checks "xhci: MSI-X/MSI vector delivered (vector in 48..63, irq hits > 0)" `
                (((Rep $rep "xhci.irq") -eq "msix" -or (Rep $rep "xhci.irq") -eq "msi") -and (RepNum $rep "xhci.vector") -ge 48 -and (RepNum $rep "xhci.vector") -le 63 -and (RepNum $rep "xhci.irq_hits") -gt 0)
        }
        if ($mode.Usb -eq "both") {
            Add-Check $checks "xhci: 2 USB ports connected, keyboard + mouse enumerated" `
                ((RepNum $rep "xhci.connected") -eq 2 -and (Rep $rep "usb.devices") -eq "2" -and (Rep $rep "usb.hid") -eq "2" -and (Rep $rep "usb.kbd") -eq "1" -and (Rep $rep "usb.mouse") -eq "1")
            Add-Check $checks "usb: HID boot keyboard + mouse endpoints configured (16 TRBs each)" `
                ((Rep $rep "usb.kbd_ep") -eq "0x81" -and (Rep $rep "usb.kbd_mps") -eq "8" -and (Rep $rep "usb.mouse_ep") -eq "0x81" -and (Rep $rep "usb.mouse_mps") -eq "4" -and (Rep $rep "usb.configured") -eq "2" -and (Rep $rep "usb.kbd_ready") -eq "1" -and (Rep $rep "usb.mouse_ready") -eq "1" -and (RepNum $rep "usb.ep_trbs") -eq 32)
        } elseif ($mode.Usb -eq "hub") {
            Add-Check $checks "xhci: 2 USB ports connected, hub + mouse behind hub + keyboard enumerated" `
                ((RepNum $rep "xhci.connected") -eq 2 -and (Rep $rep "usb.devices") -eq "3" -and (Rep $rep "usb.hid") -eq "2" -and (Rep $rep "usb.kbd") -eq "1" -and (Rep $rep "usb.mouse") -eq "1")
            Add-Check $checks "usb: mouse behind hub + keyboard HID endpoints configured (16 TRBs each)" `
                ((Rep $rep "usb.kbd_ep") -eq "0x81" -and (Rep $rep "usb.kbd_mps") -eq "8" -and (Rep $rep "usb.mouse_ep") -eq "0x81" -and (Rep $rep "usb.mouse_mps") -eq "4" -and (Rep $rep "usb.configured") -eq "2" -and (Rep $rep "usb.kbd_ready") -eq "1" -and (Rep $rep "usb.mouse_ready") -eq "1" -and (RepNum $rep "usb.ep_trbs") -eq 32)
        } elseif ($mode.Usb -eq "storage") {
            Add-Check $checks "xhci: 1 USB port connected, mass-storage device enumerated (no HID interfaces)" `
                ((RepNum $rep "xhci.connected") -eq 1 -and (Rep $rep "usb.devices") -eq "1" -and (Rep $rep "usb.hid") -eq "0" -and (Rep $rep "usb.kbd") -eq "0" -and (Rep $rep "usb.mouse") -eq "0" -and (Rep $rep "usb.configured") -eq "0" -and (RepNum $rep "usb.ep_trbs") -eq 0)
        } else {
            Add-Check $checks "xhci: no USB device attached -> 0 connected ports" ((Rep $rep "xhci.connected") -eq "0")
            Add-Check $checks "usb: no USB devices attached -> 0 enumerated, 0 HID interfaces, 0 endpoints configured" `
                ((Rep $rep "usb.devices") -eq "0" -and (Rep $rep "usb.hid") -eq "0" -and (Rep $rep "usb.kbd") -eq "0" -and (Rep $rep "usb.mouse") -eq "0" -and (RepNum $rep "usb.kbd_ep") -eq 0 -and (RepNum $rep "usb.mouse_ep") -eq 0 -and (Rep $rep "usb.configured") -eq "0" -and (Rep $rep "usb.kbd_ready") -eq "0" -and (Rep $rep "usb.mouse_ready") -eq "0" -and (RepNum $rep "usb.ep_trbs") -eq 0)
        }

        # ---- input / timer / keys -------------------------------------------
        if ($mode.NoPs2) {
            Add-Check $checks "input: PS/2 skipped by boot config (ps2_irq=0, ps2_mouse=0, ps2_kbd=0)" `
                ((Rep $rep "input.ps2_irq") -eq "0" -and (Rep $rep "input.ps2_mouse") -eq "0" -and (Rep $rep "input.ps2_kbd") -eq "0")
        } else {
            Add-Check $checks "input: PS/2 keyboard on IRQ1 (scan-enable ack) and PS/2 mouse on IRQ12 initialised" `
                ((Rep $rep "input.ps2_irq") -eq "1" -and (Rep $rep "input.ps2_mouse") -eq "1" -and (Rep $rep "input.ps2_kbd") -eq "1")
        }
        Add-Check $checks "input: event queue self-test (FIFO/capacity/sources)" `
            ((Rep $rep "input.selftest") -eq "ok" -and (Rep $rep "input.queue_capacity") -eq "63")
        Add-Check $checks "input: USB HID boot report decoders self-test (kbd diff, mouse deltas, generic pointer)" `
            ((Rep $rep "input.hid") -eq "ok")
        Add-Check $checks "timer: ticks alive (report timer.alive > 0)" ((RepNum $rep "timer.alive") -gt 0)

        $events = @()
        if ($null -ne $sum -and $null -ne $sum.key_events) { $events = @($sum.key_events) }
        $downKeys = @($events | Where-Object { $_.state -eq "down" } | ForEach-Object { $_.key })
        $upKeys = @($events | Where-Object { $_.state -eq "up" } | ForEach-Object { $_.key })
        foreach ($k in @("Left", "Up", "Down", "Right")) {
            Add-Check $checks "input: key press '$k' decoded" ($downKeys -contains $k)
            Add-Check $checks "input: key release '$k' decoded" ($upKeys -contains $k)
        }
        $expectedInput = "ps2"
        if ($mode.NoPs2) { $expectedInput = "usb" }
        Add-Check $checks "input: all key events tagged source $expectedInput" `
            (($events.Count -gt 0) -and (@($events | Where-Object { $_.source -ne $expectedInput }).Count -eq 0))

        $mdiffVal = 0
        if ($mode.Mouse) {
            $mevents = @()
            if ($null -ne $sum -and $null -ne $sum.mouse_events) { $mevents = @($sum.mouse_events) }
            $moved = @($mevents | Where-Object { $_.dx -ne 0 -or $_.dy -ne 0 })
            $clicked = @($mevents | Where-Object { $_.buttons -ne "0x0" })
            Add-Check $checks "input: mouse motion events decoded ($($moved.Count))" ($moved.Count -gt 0)
            Add-Check $checks "input: mouse button press decoded ($($clicked.Count))" ($clicked.Count -gt 0)
            $expectedMouseSource = "ps2"
            if ($mode.NoPs2) { $expectedMouseSource = "usb" }
            Add-Check $checks "input: all mouse events tagged source $expectedMouseSource" `
                (($mevents.Count -gt 0) -and (@($mevents | Where-Object { $_.source -ne $expectedMouseSource }).Count -eq 0))
            if ($null -ne $sum -and $null -ne $sum.mouse_diff) { $mdiffVal = [int]$sum.mouse_diff }
            Add-Check $checks "screen changed after mouse input (pixels > 30, got $mdiffVal)" ($mdiffVal -gt 30)
            Add-Check $checks "screen-3 PNG saved" (Test-Path (Join-Path $baseline "$name-screen-3.png"))
        }

        $diffVal = 0
        if ($null -ne $sum -and $null -ne $sum.screen_diff) { $diffVal = [int]$sum.screen_diff }
        Add-Check $checks "frame changed (pixels > 500, got $diffVal)" ($diffVal -gt 500)
        Add-Check $checks "screen-1/2 PNG saved" `
            ((Test-Path (Join-Path $baseline "$name-screen-1.png")) -and (Test-Path (Join-Path $baseline "$name-screen-2.png")))

        $modePass = $true
        foreach ($c in $checks) {
            if ($c.Pass) {
                Write-Host ("  [PASS] " + $c.Name)
            } else {
                Write-Host ("  [FAIL] " + $c.Name)
                $modePass = $false
            }
        }
        if (-not $modePass) {
            $failed = $true
            Write-Host "  --- tail of $logPath ---"
            ($text -split "`n" | Select-Object -Last 25) | ForEach-Object { Write-Host ("  " + $_) }
        } else {
            Write-Host "  [OK] $name"
        }

        $status = "FAIL"
        if ($modePass) { $status = "PASS" }
        if ($mode.Mouse) {
            [void]$summary.Add(("{0,-13} {1}  (pixels changed: {2}, mouse: {3})" -f $name, $status, $diffVal, $mdiffVal))
        } else {
            [void]$summary.Add(("{0,-13} {1}  (pixels changed: {2})" -f $name, $status, $diffVal))
        }
    }

    # ---- ACPI poweroff / reboot through BootConfig post_action -----------
    $actionModes = @(
        @{ Name = "acpi-poweroff"; Action = "poweroff"; Code = "1" },
        @{ Name = "acpi-reboot"; Action = "reboot"; Code = "2" }
    )
    foreach ($am in $actionModes) {
        $name = $am.Name
        $action = $am.Action
        Write-Host ""
        Write-Host "[baseline] running $name (ACPI $action on APIC-only backend, UEFI disk)"
        # Overwrite with an empty summary instead of deleting: a stale report
        # must never be mistaken for this run's output, and avoiding the delete
        # keeps repeated regressions free of filesystem-delete confirmations.
        Set-Content -Path $reportPath -Value '{}' -Encoding UTF8
        $logPath = Join-Path $baseline "$name.log"
        $runArgs = @($runner, "--irq", "apic", "--action", $action, "--timeout", $timeoutText)
        $r = Invoke-Capture -Exe $pyExe -Arguments $runArgs -LogPath $logPath
        $text = $r.Text
        $sum = Read-Json $reportPath
        $rep = $null
        if ($null -ne $sum) { $rep = $sum.report }
        if (Test-Path $reportPath) {
            Copy-Item $reportPath (Join-Path $baseline "$name.report.json") -Force
        }
        $serial = Join-Path $buildDir "serial.log"
        if (Test-Path $serial) {
            Copy-Item $serial (Join-Path $baseline "$name.serial.log") -Force
        }

        $checks = New-Object System.Collections.ArrayList
        Add-Check $checks "QEMU runner exit 0" ($r.ExitCode -eq 0)
        Add-Check $checks "QEMU exited cleanly on ACPI $action (exit 0)" (($null -ne $sum) -and ($sum.qemu_exit -eq 0))
        Add-Check $checks "kernel reported acpi.action = $action" ((Rep $rep "acpi.action") -eq $action)
        Add-Check $checks "boot.post_action = $($am.Code) reached kernel" ((Rep $rep "boot.post_action") -eq $am.Code)
        Add-Check $checks "ACPI $action ran on APIC-only backend" ((Rep $rep "irq.backend") -eq "apic" -and (Rep $rep "boot.irq_mode") -eq "2")

        $actionPass = $true
        foreach ($c in $checks) {
            if ($c.Pass) {
                Write-Host ("  [PASS] " + $c.Name)
            } else {
                Write-Host ("  [FAIL] " + $c.Name)
                $actionPass = $false
            }
        }
        if (-not $actionPass) {
            $failed = $true
            Write-Host "  --- tail of $logPath ---"
            ($text -split "`n" | Select-Object -Last 25) | ForEach-Object { Write-Host ("  " + $_) }
        } else {
            Write-Host "  [OK] $name"
        }

        $status = "FAIL"
        if ($actionPass) { $status = "PASS" }
        [void]$summary.Add(("{0,-13} {1}  (QEMU exited 0)" -f $name, $status))
    }

    $resultWord = "FAIL"
    if (-not $failed) { $resultWord = "PASS" }

    Write-Host ""
    Write-Host "================ SnakeOS-rs baseline ================"
    Write-Host "time:   $(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')"
    $commit = "unknown"
    $gitCmd = Get-Command git -ErrorAction SilentlyContinue
    if ($gitCmd) {
        $head = & git -C $root rev-parse --short HEAD 2>$null
        if ($LASTEXITCODE -eq 0 -and $head) { $commit = ($head | Select-Object -First 1) }
    }
    Write-Host "commit: $commit"
    Write-Host "result: $resultWord"
    foreach ($line in $summary) { Write-Host $line }
    Write-Host "artifacts: $baseline"
    Write-Host "====================================================="

    $summaryLines = @(
        "SnakeOS-rs baseline check",
        "time:   $(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')",
        "commit: $commit",
        "result: $resultWord",
        ""
    ) + $summary
    Set-Content -Path (Join-Path $baseline "summary.txt") -Value $summaryLines -Encoding UTF8

    if ($failed) { exit 1 } else { exit 0 }
} finally {
    Pop-Location
}
