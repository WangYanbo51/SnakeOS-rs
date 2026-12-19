param(
    [double]$Timeout = 45,
    [switch]$SkipBuild
)
# One-command baseline regression for SnakeOS-rs.
# Builds loader + kernel, then boots and asserts three paths:
#   1. uefi-disk : build/esp.img under OVMF
#   2. uefi-iso  : build/SnakeOS.iso under OVMF (CD-ROM)
#   3. bios-iso  : build/SnakeOS.iso under SeaBIOS (El Torito floppy emulation)
# Logs and screenshots are kept in build\baseline\.
# Usage: scripts\check.ps1 [-Timeout 45] [-SkipBuild]
$ErrorActionPreference = "Continue"  # cargo writes progress to stderr

$root = Split-Path -Parent $PSScriptRoot
$env:RUSTUP_HOME = Join-Path $root ".toolchain\rustup"
$env:CARGO_HOME = Join-Path $root ".toolchain\cargo"
$cargo = Join-Path $root ".toolchain\cargo\bin\cargo.exe"

# The helper scripts only need the Python standard library; any Python 3 works.
$pyExe = $null
$pyArgs = @()
foreach ($cand in @("py", "python")) {
    $cmd = Get-Command $cand -ErrorAction SilentlyContinue
    if ($cmd) {
        $pyExe = $cmd.Source
        if ($cand -eq "py") { $pyArgs = @("-3.15") }
        break
    }
}
if (-not $pyExe) {
    $fallback = "C:\Users\WYB51\AppData\Local\Python\pythoncore-3.15-64\python.exe"
    if (Test-Path $fallback) { $pyExe = $fallback }
}
if (-not $pyExe) {
    Write-Host "[baseline] FAIL: Python 3 not found in PATH"
    exit 1
}

if (-not $SkipBuild -and -not (Test-Path $cargo)) {
    Write-Host "[baseline] FAIL: cargo not found: $cargo"
    exit 1
}

$runner = Join-Path $root "scripts\run-qemu.py"
$buildDir = Join-Path $root "build"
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

function Test-Marker {
    param(
        [string]$Text,
        [string]$Pattern
    )
    return [bool]($Text -match $Pattern)
}

$failed = $false
$summary = New-Object System.Collections.ArrayList
$timeoutText = $Timeout.ToString([System.Globalization.CultureInfo]::InvariantCulture)

Push-Location $root
try {
    if (-not $SkipBuild) {
        Write-Host "[baseline] building snake-loader (x86_64-unknown-uefi)..."
        $b1 = Invoke-Capture -Exe $cargo -LogPath (Join-Path $baseline "build-loader.log") `
            -Arguments @("build", "--release", "-p", "snake-loader", "--target", "x86_64-unknown-uefi")
        Write-Host "[baseline] building snake-kernel (x86_64-unknown-none)..."
        $b2 = Invoke-Capture -Exe $cargo -LogPath (Join-Path $baseline "build-kernel.log") `
            -Arguments @("build", "--release", "-p", "snake-kernel", "--target", "x86_64-unknown-none")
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
            Label = "UEFI disk image (OVMF + virtio-blk)"
            Source = "UEFI"
            Kind = "UEFI"
            RunArgs = @("--keys", "--timeout", $timeoutText)
        },
        @{
            Name = "uefi-iso"
            Label = "UEFI ISO (OVMF + CD-ROM)"
            Source = "UEFI"
            Kind = "UEFI"
            RunArgs = @("--iso", "--keys", "--timeout", $timeoutText)
        },
        @{
            Name = "bios-iso"
            Label = "BIOS ISO (SeaBIOS + El Torito floppy emulation)"
            Source = "BIOS"
            Kind = "BIOS"
            RunArgs = @("--bios", "--keys", "--timeout", $timeoutText)
        }
    )

    foreach ($mode in $modes) {
        $name = $mode.Name
        Write-Host ""
        Write-Host "[baseline] running $name : $($mode.Label)"

        $logPath = Join-Path $baseline "$name.log"
        $runArgs = @($runner) + $mode.RunArgs
        $r = Invoke-Capture -Exe $pyExe -Arguments $runArgs -LogPath $logPath
        $text = $r.Text

        $serial = Join-Path $buildDir "serial.log"
        if (Test-Path $serial) {
            Copy-Item $serial (Join-Path $baseline "$name.serial.log") -Force
        }
        foreach ($shot in @("screen-1", "screen-2")) {
            $src = Join-Path $buildDir "$shot.png"
            if (Test-Path $src) {
                Copy-Item $src (Join-Path $baseline "$name-$shot.png") -Force
            }
        }

        $checks = New-Object System.Collections.ArrayList
        [void]$checks.Add(@{ Name = "QEMU runner exit 0"; Pass = ($r.ExitCode -eq 0) })
        if ($mode.Kind -eq "UEFI") {
            [void]$checks.Add(@{
                Name = "uefi-rs loader banner"
                Pass = (Test-Marker $text "\[loader\] SnakeOS-rs loader \(uefi-rs\)")
            })
            [void]$checks.Add(@{
                Name = "ExitBootServices reached"
                Pass = (Test-Marker $text "\[loader\] exiting boot services\.\.\.")
            })
        } else {
            [void]$checks.Add(@{
                Name = "BIOS stage2 banner"
                Pass = (Test-Marker $text "\[bios\] SnakeOS-rs BIOS loader \(stage2\)")
            })
            [void]$checks.Add(@{
                Name = "BIOS entered long mode"
                Pass = (Test-Marker $text "\[bios\] long mode, boot config ready; entering kernel")
            })
        }
        [void]$checks.Add(@{ Name = "kernel GDT/IDT installed"; Pass = (Test-Marker $text "\[kernel\] own GDT and IDT installed") })
        [void]$checks.Add(@{
            Name = "own page tables active (NX=1 WP=1)"
            Pass = (Test-Marker $text "\[kernel\] paging: own page tables active, cr3 0x[0-9a-f]+, pml4 0x[0-9a-f]+, \d+ table pages, \d+ x 2MiB \+ \d+ x 4KiB mappings, NX=1 WP=1")
        })
        $probes = @(
            @{ Name = "page protection: .text not writable";   Pattern = "paging: probe \.text write\s+ok \(err=0x3 cr2=0x[0-9a-f]+\)" },
            @{ Name = "page protection: .rodata not writable"; Pattern = "paging: probe \.rodata write\s+ok \(err=0x3 cr2=0x[0-9a-f]+\)" },
            @{ Name = "page protection: .data not executable"; Pattern = "paging: probe \.data execute\s+ok \(err=0x11 cr2=0x[0-9a-f]+\)" },
            @{ Name = "page protection: NULL page fault";      Pattern = "paging: probe NULL write\s+ok \(err=0x2 cr2=0x0\)" },
            @{ Name = "page protection: stack guard fault";    Pattern = "paging: probe stack guard write\s+ok \(err=0x2 cr2=0x[0-9a-f]+\)" }
        )
        foreach ($p in $probes) {
            [void]$checks.Add(@{ Name = $p.Name; Pass = (Test-Marker $text $p.Pattern) })
        }
        [void]$checks.Add(@{
            Name = "protection self-test 5/5"
            Pass = (Test-Marker $text "\[kernel\] paging: protection self-test ok \(5/5 faults caught\)")
        })
        [void]$checks.Add(@{
            Name = "boot source = $($mode.Source)"
            Pass = (Test-Marker $text ("\[kernel\] boot source: " + $mode.Source))
        })
        [void]$checks.Add(@{ Name = "video mode reported"; Pass = (Test-Marker $text "\[kernel\] video: \d+x\d+ stride \d+ fmt ") })
        [void]$checks.Add(@{ Name = "back buffer allocated"; Pass = (Test-Marker $text "\[kernel\] back buffer: \d+ KiB") })
        [void]$checks.Add(@{ Name = "demo loop reached"; Pass = (Test-Marker $text "\[kernel\] entering demo loop") })
        [void]$checks.Add(@{
            Name = "PIC remapped 0x20/0x28, PIT 1000 Hz, IRQ0/IRQ1 unmasked"
            Pass = (Test-Marker $text "\[kernel\] irq: PIC remapped to 0x20/0x28, PIT 1000 Hz, unmask IRQ0/IRQ1")
        })
        [void]$checks.Add(@{
            Name = "PS/2 keyboard on IRQ1 (8042 flushed)"
            Pass = (Test-Marker $text "\[kernel\] input: PS/2 keyboard on IRQ1, 8042 output buffer flushed")
        })
        [void]$checks.Add(@{
            Name = "PIT ticks alive (tick > 0)"
            Pass = (Test-Marker $text "\[kernel\] timer: ticks alive \(tick=[1-9]\d*\)")
        })
        [void]$checks.Add(@{
            Name = "no exceptions / unexpected IRQs"
            Pass = (-not (Test-Marker $text "!!! (CPU EXCEPTION|PAGE FAULT|PANIC) !!!|irq: unexpected vector"))
        })
        [void]$checks.Add(@{ Name = "4 key events decoded"; Pass = (Test-Marker $text "kernel decoded 4 key event\(s\)") })
        foreach ($k in @("Left", "Up", "Down", "Right")) {
            [void]$checks.Add(@{
                Name = "key event: $k"
                Pass = (Test-Marker $text ("key event: " + $k + " -> box "))
            })
        }

        $diffVal = 0
        $diffPass = $false
        if ($text -match "pixels changed between shots:\s*(\d+)") {
            $diffVal = [int]$Matches[1]
            if ($diffVal -gt 500) { $diffPass = $true }
        }
        [void]$checks.Add(@{ Name = "frame changed (pixels > 500, got $diffVal)"; Pass = $diffPass })
        [void]$checks.Add(@{
            Name = "screen-1/2 PNG saved"
            Pass = ((Test-Path (Join-Path $baseline "$name-screen-1.png")) -and (Test-Path (Join-Path $baseline "$name-screen-2.png")))
        })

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
            ($text -split "`n" | Select-Object -Last 20) | ForEach-Object { Write-Host ("  " + $_) }
        } else {
            Write-Host "  [OK] $name"
        }

        $status = "FAIL"
        if ($modePass) { $status = "PASS" }
        [void]$summary.Add(("{0,-9} {1}  (pixels changed: {2})" -f $name, $status, $diffVal))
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
