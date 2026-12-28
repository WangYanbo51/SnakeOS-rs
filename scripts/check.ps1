<#
.SYNOPSIS
    Run the full SnakeOS-rs baseline regression (static checks + QEMU chains).

.DESCRIPTION
    One-command regression gate. Static checks run first and abort immediately
    on failure:
      - scripts/check_layers.py (module dependency graph and asm ownership)
      - scripts/check_fixtures.py (shared fixture and user ELF layout constants)
      - scripts/check_abi_docs.py (docs/abi vs src/user-abi constants/layout)
      - Host unit tests: snake-logic, snake-font, snake-user-abi and user crates
        (libgfx, game, libline, sh)
      - cargo clippy (0 warnings expected) and rustfmt --check
    Unless -SkipBuild is given, it then builds user programs, snake-loader and
    snake-kernel with `--features selftest,disk-write`, prepares the boot images
    once, and runs all QEMU chains (UEFI/BIOS, disk/ISO/hdd/USB, APIC/x2APIC/highmem,
    USB HID, NVMe/SATA, Ring-3 ELF/stress/TTY/shell, ACPI poweroff/reboot, initramfs
    root and recovery cases). Assertions check structured `[report]` values,
    runner/QEMU exit codes, decoded key events and screenshot pixel diffs.

    Results, logs, screenshots and report.json copies are written to build\baseline\
    (summary.txt holds per-chain PASS/FAIL and `result: PASS|FAIL`). Exit code is 0
    on success, non-zero on any failure.

.PARAMETER Timeout
    Per-chain hard safety ceiling in seconds. 0 (default) = auto: chains stop as
    soon as they reach their ready condition and fail early on panic/FATAL, QEMU
    exit, or a stalled serial log; pass a positive number only to force a hard cap.

.PARAMETER SkipBuild
    Skip building user programs and running cargo build, reusing the artifacts
    already in build\target (static checks and image packing still run).
    Prerequisite: build\target must contain a `--features selftest,disk-write`
    kernel build; check.ps1 verifies the kernel binary (and packed images)
    upfront and fails immediately if it is not a test kernel.

.PARAMETER Parallel
    Number of QEMU chains to run concurrently. 0 (default) = auto
    (min(8, CPU count)); 1 = run chains sequentially.

.PARAMETER Help
    Show this help and exit. Equivalent to `-?` or `Get-Help .\scripts\check.ps1 -Detailed`.

.EXAMPLE
    .\scripts\check.ps1
    Full regression with default parallelism (build + static checks + all chains).

.EXAMPLE
    .\scripts\check.ps1 -Parallel 8
    Full regression capped at 8 parallel QEMU chains.

.EXAMPLE
    .\scripts\check.ps1 -SkipBuild -Parallel 4
    Re-run regression against the existing selftest build without recompiling.

.NOTES
    This script builds a selftest kernel into the shared target directory and
    repacks build\SnakeOS.iso / build\esp.img for testing. Afterward, run
    scripts\make-iso.ps1 to restore the production ISO before real-hardware use.
#>
param(
    # 0 = auto: generous safety ceiling; each chain stops as soon as
    # kernel.ready=1 (or fails early on panic/FATAL or a stalled serial log).
    [double]$Timeout = 0,
    [switch]$SkipBuild,
    # 0 = auto (min(8, CPU count)); 1 = run chains one at a time.
    [int]$Parallel = 0,
    [switch]$Help
)
if ($Help) {
    Get-Help $PSCommandPath -Detailed
    return
}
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
# Before building, static checks run and fail the run immediately on error:
#   - `scripts/check_layers.py`: top-level module dependency graph from
#     crate::/$crate:: paths (incl. `super` chains, `as` aliases, `pub(crate) use`),
#     brace imports and macro bodies checked against docs/DESIGN.md (C-LAYER-1):
#     allowed edges only (drivers and fs share the neutral `block` layer; no
#     drivers -> fs special case), macros only expand to $crate::log, graph
#     acyclic; global_asm! symbol ownership (arch cannot reference
#     foreign/unowned asm symbols). Followed by `--selftest`.
#   - `scripts/check_fixtures.py`: test-volume constants shared with tools/
#     and the user image window/linker script (`src/user-abi` layout vs
#     `tools/mkuser.py`/`src/user/user.ld`, placeholder ELF validation).
#   - `scripts/check_abi_docs.py`: the auditable ABI document set under
#     `docs/abi/` (syscall table numbers/names/stability/error codes, struct
#     size/alignment/offset tables, errno and layout constants) must match
#     `src/user-abi` constants, `syscall_name`/`syscall_stability` and the
#     `size_of`/`align_of`/`offset_of!` assertions.
#   - `cargo test -p snake-logic` / `-p snake-user-abi`: host unit tests for
#     the pure logic crate (path normalization, FAT 8.3 names, HID report map,
#     MBR/GPT parsing, ISO-9660 records, ELF64 validation) and the frozen ABI
#     values (errno, syscall numbers, flags, struct layout, status encoding).
#   - clippy over kernel/logic/user-abi/bios/bios-mbr/user (x86_64-unknown-none)
#     and `rustfmt --check` over kernel + user-abi + logic + boot-abi + font +
#     loader + bios + src/user; see `scripts/lib/check-lint.ps1`.
#   - `tools/mkuser.py --build`: compiles the src/user crates
#     (libc/init/sh/snake/smoke) for x86_64-unknown-none and stages /BIN/*.ELF in
#     build/user (stage 7.0; the FAT32 data-disk fixture uses the placeholder
#     HELLO.ELF from the same tool). Every built image is validated against
#     the C-USER-1 window (ELF64 ET_EXEC, non-W+X PT_LOADs) before staging.
#
# Script layout: `scripts/lib/check-helpers.ps1` (capture/report helpers),
# `check-modes.ps1` (QEMU chain table), `check-runner.ps1` (parallel runner),
# `check-assertions.ps1` (per-chain report assertions) and `check-lint.ps1`.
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
#                      stage 6e runtime filesystem API
#                      persistence on the mounted volume)
#  11. bios-hdd     : BIOS SATA disk, hybrid ISO on AHCI ide.0 (MBR boot code +
#                     512-byte stage 2 path), legacy PIC/PIT
#  12. uefi-hdd     : UEFI SATA disk, hybrid ISO on AHCI ide.0 (GPT ESP +
#                     512-byte BlockIO ISO-9660 path), APIC-only
#  13. bios-usb     : BIOS USB stick, hybrid ISO on xHCI usb-storage (MBR boot
#                     code + 512-byte stage 2 path), legacy PIC/PIT
#  14. uefi-usb     : UEFI USB stick, hybrid ISO on xHCI usb-storage (GPT ESP +
#                     512-byte BlockIO ISO-9660 path), APIC-only
#  15. elf-nvme / elf-sata : external Rust ELF from disposable FAT32 disks
#  16. stress-nvme / stress-sata : Ring 3 lifecycle and resource recovery
#  17. tty-usb / tty-ps2 : interactive Ring 3 console and input events
#  18. shell : FAT32 program, pipeline and Ctrl+C
#  19. acpi-poweroff / acpi-reboot : ACPI shutdown/reset on APIC-only backend
#  20. user-init : FAT32 PID 1 exits and powers off without entering diagnostics
#  21. initrd-uefi / initrd-bios : initramfs / root, resident PID 1 shell verify,
#      orphan reaping, shell respawn and ACPI poweroff (post_action = 5)
#  22. initrd-missing / initrd-corrupt / initrd-no-init : custom ISO with absent,
#      malformed or /init-less initrd recovers into the diagnostic console
#  23. initrd-no-shell / shell-fault / two-media / read-error : bounded recovery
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
# and the QEMU chains run in parallel (`-Parallel N`; default 0 = auto,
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
& (Join-Path $PSScriptRoot "env.ps1")
$cargo = Join-Path $env:CARGO_HOME "bin\cargo.exe"

# The helper scripts only need the Python standard library; any Python 3 works.
. (Join-Path $PSScriptRoot "common.ps1")
. (Join-Path $PSScriptRoot "lib\check-helpers.ps1")
. (Join-Path $PSScriptRoot "lib\check-modes.ps1")
. (Join-Path $PSScriptRoot "lib\check-runner.ps1")
. (Join-Path $PSScriptRoot "lib\check-assertions.ps1")
. (Join-Path $PSScriptRoot "lib\check-lint.ps1")
$py = Find-Python
if (-not $py) {
    Write-Host "[baseline] FAIL: Python 3 not found (set PYTHON or add it to PATH)"
    exit 1
}
$pyExe = $py.Exe
$pyArgs = $py.Args

if (-not (Test-Path $cargo)) {
    Write-Host "[baseline] FAIL: cargo not found: $cargo"
    exit 1
}
if (Test-Path $cargo) { Show-Toolchain -Cargo $cargo -Root $root }

$buildInfo = Join-Path $root "scripts/qemu/build_info.py"
function Test-KernelBuildInfo {
    $targetKernel = Join-Path $root "build\target\x86_64-unknown-none\release\snake-kernel"
    if (-not (Test-Path -LiteralPath $targetKernel)) {
        Write-Host "[baseline] FAIL: kernel binary not found: $targetKernel"
        return $false
    }
    & $pyExe @pyArgs $buildInfo $targetKernel
    if ($LASTEXITCODE -ne 0) {
        Write-Host "[baseline] FAIL: $targetKernel is NOT a selftest+disk-write test kernel"
        Write-Host "[baseline]       (it looks like a production kernel left by make-iso.ps1 / run.ps1)."
        if ($SkipBuild) { Write-Host "[baseline]       -SkipBuild reuses build\target; drop -SkipBuild or rebuild with --features selftest,disk-write." }
        return $false
    }
    return $true
}


$runner = Join-Path $root "scripts\run-qemu.py"
$buildDir = Join-Path $root "build"
$reportPath = Join-Path $buildDir "report.json"
$baseline = Join-Path $buildDir "baseline"
if (Test-Path $baseline) { Remove-Item -Recurse -Force $baseline }
New-Item -ItemType Directory -Force -Path $baseline | Out-Null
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
    # Fail immediately (before static checks or QEMU) when -SkipBuild reuses a
    # production kernel in build\target. Runs after baseline cleanup so a stale
    # PASS summary.txt is never left behind on an early failure.
    if ($SkipBuild -and -not (Test-KernelBuildInfo)) { exit 1 }

    $runnerTests = Invoke-Capture -Exe $pyExe -LogPath (Join-Path $baseline "test-runner.log") -Arguments @(
        (Join-Path $root "scripts/test_qemu.py")
    )
    if ($runnerTests.ExitCode -ne 0) {
        Write-Host $runnerTests.Text
        exit 1
    }
    Write-Host "[baseline] QEMU runner host tests passed"

    # Layering guard: build the real top-level module dependency graph
    # (crate::/$crate:: paths incl. super chains and aliases, macro bodies,
    # global_asm! symbol ownership) and check it against docs/DESIGN.md
    # (C-LAYER-1): allowed edges only (drivers and fs share the neutral
    # `block` layer; no drivers -> fs special case),
    # macros may only expand to $crate::log, and the graph must be acyclic.
    $layerScript = Join-Path $root "scripts\check_layers.py"
    $layerOut = & $pyExe @($layerScript) 2>&1 | ForEach-Object { "$_" }
    $layerCode = $LASTEXITCODE
    $layerOut | ForEach-Object { Write-Host $_ }
    if ($layerCode -ne 0) {
        Write-Host "[baseline] FAIL: source layering violations (see above)"
        exit 1
    }
    # Guard self-test: inject known layering bypasses and assert the guard rejects them.
    $layerSelfOut = & $pyExe @($layerScript, "--selftest") 2>&1 | ForEach-Object { "$_" }
    $layerSelfCode = $LASTEXITCODE
    $layerSelfOut | ForEach-Object { Write-Host $_ }
    if ($layerSelfCode -ne 0) {
        Write-Host "[baseline] FAIL: layer guard self-test failed (see above)"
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
    # Guard self-test: corrupt a temporary copy and assert the guard rejects it.
    $fixSelfOut = & $pyExe @($fixScript, "--selftest") 2>&1 | ForEach-Object { "$_" }
    $fixSelfCode = $LASTEXITCODE
    $fixSelfOut | ForEach-Object { Write-Host $_ }
    if ($fixSelfCode -ne 0) {
        Write-Host "[baseline] FAIL: fixture guard self-test failed (see above)"
        exit 1
    }

    # ABI docs guard: every number in docs/abi/ must match src/user-abi
    # (syscall table, struct layouts, errno/layout/status constants).
    $abiScript = Join-Path $root "scripts\check_abi_docs.py"
    $abiOut = & $pyExe @($abiScript) 2>&1 | ForEach-Object { "$_" }
    $abiCode = $LASTEXITCODE
    $abiOut | ForEach-Object { Write-Host $_ }
    if ($abiCode -ne 0) {
        Write-Host "[baseline] FAIL: ABI docs drift from src/user-abi (see above)"
        exit 1
    }
    # Guard self-test: inject known corruptions and assert the guard rejects them.
    $abiSelfOut = & $pyExe @($abiScript, "--selftest") 2>&1 | ForEach-Object { "$_" }
    $abiSelfCode = $LASTEXITCODE
    $abiSelfOut | ForEach-Object { Write-Host $_ }
    if ($abiSelfCode -ne 0) {
        Write-Host "[baseline] FAIL: ABI docs guard self-test failed (see above)"
        exit 1
    }

    Write-Host "[baseline] running host unit tests (snake-logic, snake-user-abi)..."
    $hostTest = Invoke-Capture -Exe $cargo -LogPath (Join-Path $baseline "test-logic.log") `
        -Arguments @("test", "-p", "snake-logic", "-p", "snake-font")
    ($hostTest.Text -split "`n") | Where-Object { $_ -match '^test result:' } | ForEach-Object { Write-Host "[baseline] $_" }
    if ($hostTest.ExitCode -ne 0) {
        Write-Host "[baseline] FAIL: snake-logic host tests failed (exit $($hostTest.ExitCode))"
        ($hostTest.Text -split "`n" | Select-Object -Last 25) | ForEach-Object { Write-Host ("  " + $_) }
        exit 1
    }
    $abiTest = Invoke-Capture -Exe $cargo -LogPath (Join-Path $baseline "test-user-abi.log") `
        -Arguments @("test", "-p", "snake-user-abi")
    ($abiTest.Text -split "`n") | Where-Object { $_ -match '^test result:' } | ForEach-Object { Write-Host "[baseline] $_" }
    if ($abiTest.ExitCode -ne 0) {
        Write-Host "[baseline] FAIL: snake-user-abi host tests failed (exit $($abiTest.ExitCode))"
        ($abiTest.Text -split "`n" | Select-Object -Last 25) | ForEach-Object { Write-Host ("  " + $_) }
        exit 1
    }

    $userTests = Invoke-Capture -Exe $cargo -LogPath (Join-Path $baseline "test-user-libs.log") -Arguments @(
        "test", "--manifest-path", "src/user/Cargo.toml", "--locked", "--offline", "-p", "snake-user-libgfx", "-p", "snake-game", "-p", "snake-user-libline", "-p", "snake-user-liblocale", "-p", "snake-sh", "-p", "snake-coreutils", "-p", "snake-user-libipc", "--lib"
    )
    if ($userTests.ExitCode -ne 0) {
        Write-Host $userTests.Text
        exit 1
    }
    ($userTests.Text -split "\n") | Where-Object { $_ -match '^test result:' } | ForEach-Object { Write-Host "[baseline] user $_" }

    if (-not (Invoke-Lint -Root $root -Cargo $cargo -Baseline $baseline -PyExe $pyExe -PyArgs $pyArgs)) {
        Write-Host "[baseline] FAIL: lint checks failed (see above)"
        exit 1
    }

    if (-not $SkipBuild) {
        Write-Host "[baseline] building user programs (src/user, x86_64-unknown-none)..."
        $userScript = Join-Path $root "tools\mkuser.py"
        $u = Invoke-Capture -Exe $pyExe -LogPath (Join-Path $baseline "build-user.log") -Arguments @($userScript, "--build")
        if ($u.ExitCode -ne 0) {
            Write-Host "[baseline] FAIL: user program build failed (exit $($u.ExitCode))"
            ($u.Text -split "`n" | Select-Object -Last 15) | ForEach-Object { Write-Host ("  " + $_) }
            exit 1
        }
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

    # Guard: never boot a production or otherwise non-test kernel in this suite.
    # A kernel without selftest skips straight to the resident shell and would
    # otherwise fail dozens of report assertions or stall for 30s per chain.
    if (-not (Test-KernelBuildInfo)) { exit 1 }
    $targetKernel = Join-Path $root "build\target\x86_64-unknown-none\release\snake-kernel"
    Write-Host "[baseline] kernel test build verified (selftest + disk-write metadata present)"

    $modes = Get-CheckModes -TimeoutText $timeoutText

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

    # Verify the staged kernel and packed ISO actually embed the verified test
    # kernel before spending time on parallel QEMU chains.
    $imgProbe = Invoke-Capture -Exe $pyExe -LogPath (Join-Path $baseline "kernel-image-check.log") `
        -Arguments @($buildInfo, $targetKernel, "--images", (Join-Path $root "build"))
    if ($imgProbe.ExitCode -ne 0) {
        Write-Host "[baseline] FAIL: boot images do not match the verified test kernel ($($imgProbe.Text.Trim()))"
        exit 1
    }

    $preRun = Start-ParallelRuns -Modes $modes -Parallel $Parallel -Baseline $baseline -Runner $runner -PyExe $pyExe -PyArgs $pyArgs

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
        Add-ModeChecks -Checks $checks -Mode $mode -Rep $rep -Sum $sum -ExitCode $r.ExitCode -Text $text -Baseline $baseline

        # Summary line values come from the same report fields the assertions read.
        $diffVal = 0
        $mdiffVal = 0
        if ($null -ne $sum -and $null -ne $sum.screen_diff) { $diffVal = [int]$sum.screen_diff }
        if ($null -ne $sum -and $null -ne $sum.mouse_diff) { $mdiffVal = [int]$sum.mouse_diff }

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

    $actionModes = Get-ActionModes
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
        $runArgs = @($runner, "--irq", "apic", "--timeout", $timeoutText)
        if ($am.Init) {
            $runArgs += @("--user-elf", (Join-Path $buildDir "user\INIT.ELF"), "--as-init")
        } else {
            $runArgs += @("--action", $action)
        }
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

        if ($am.Init) {
            Add-Check $checks "PID 1 reaped an adopted process" ($text.Contains("[user] SnakeOS init: orphan reaped"))
            Add-Check $checks "PID 1 shutdown drained remaining child" ((Rep $rep "proc.init_drained") -eq "1")
            Add-Check $checks "PID 1 binding retired and status consumed once" ((Rep $rep "proc.init_reaped") -eq "ok")
            Add-Check $checks "PID 1 exited normally before shutdown" ((Rep $rep "user.init.status") -eq "0" -and $null -eq (Rep $rep "kernel.ready"))
        }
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

    Write-Host "[baseline] checking serial input and COM1/COM2 isolation"
    $serial = Invoke-Capture -Exe $pyExe -LogPath (Join-Path $baseline "serial-tests.log") -Arguments @(
        (Join-Path $root "scripts/check_serial.py")
    )
    if ($serial.ExitCode -ne 0) {
        $failed = $true
        Write-Host $serial.Text
        [void]$summary.Add("serial-stdio  FAIL")
    } else {
        [void]$summary.Add("serial-stdio  PASS  (UEFI TTY + PID 1, BIOS Shell)")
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
