<#
.SYNOPSIS
    Build the production kernel and boot SnakeOS under QEMU.

.DESCRIPTION
    Builds snake-loader (x86_64-unknown-uefi) and snake-kernel (x86_64-unknown-none,
    release profile, NO selftest/disk-write features; FAT32 stays read-only) plus
    the user programs and initramfs, then launches QEMU via scripts/run-qemu.py.
    By default it boots via UEFI from a disk image (build\esp.img) into the
    initramfs resident shell (`snakeos:/$`) and exits once the shell is verified.

    Toolchain: sets RUSTUP_HOME / CARGO_HOME to .tools\toolchain for this process
    only (see scripts\env.ps1). Requires Python 3 (set PYTHON or put it on PATH).

.PARAMETER Gui
    Open a QEMU SDL display window and keep it running until the window is closed
    (or Ctrl+C is pressed in PowerShell). Keys go to the QEMU window. Cannot be
    combined with -AsInit or -Keys.

.PARAMETER SerialStdio
    Stream COM2 user output live to this terminal and forward typed keys to the
    guest keyboard (injected via QEMU monitor sendkey; US ASCII layout only).
    Stays running at the `snakeos:/$` prompt; Ctrl+C is forwarded to the guest (interrupt
    foreground commands or cancel the current line); press Ctrl-] to close QEMU.
    Script diagnostics go to stderr so stdout stays a clean serial stream.

.PARAMETER Iso
    Boot from a CD-ROM ISO (build\SnakeOS.iso) instead of the default disk image.
    Note: the runner repacks build\SnakeOS.iso with this build if needed.

.PARAMETER Bios
    Boot with SeaBIOS (legacy BIOS) from the hybrid ISO instead of OVMF/UEFI.
    Implies -Iso.

.PARAMETER Keys
    Inject a preset keyboard test sequence after boot and verify screen pixel
    changes. Automated input test only; cannot be combined with -AsInit or -Gui.

.PARAMETER UserElf
    Path to a custom x86-64 Ring-3 ELF executable to run from a disposable FAT32
    disk instead of booting into the default resident shell.

.PARAMETER AsInit
    Run -UserElf as PID 1 (/init); QEMU powers off when it exits.
    Requires -UserElf; incompatible with -Gui and -Keys.

.PARAMETER Timeout
    Safety ceiling in seconds. 0 (default) = auto: exit as soon as the kernel or
    shell is ready (generous ceiling only for hangs); a positive value forces a
    hard time cap.

.PARAMETER Help
    Show this help and exit. Equivalent to `-?` or `Get-Help .\scripts\run.ps1 -Detailed`.

.EXAMPLE
    .\scripts\run.ps1
    Build production kernel and verify boot into the resident shell headlessly.

.EXAMPLE
    .\scripts\run.ps1 -SerialStdio
    Boot to `snakeos:/$` with live serial output in the terminal; type commands directly,
    press Ctrl-] to quit.

.EXAMPLE
    .\scripts\run.ps1 -Gui
    Open the QEMU window for interactive keyboard/mouse testing; close window to exit.

.EXAMPLE
    .\scripts\run.ps1 -Bios -Gui
    Boot via legacy BIOS (SeaBIOS) from the hybrid ISO in a QEMU window.

.EXAMPLE
    .\scripts\run.ps1 -UserElf .\build\user\MYAPP.ELF -AsInit
    Run a custom ELF as PID 1 from a disposable disk and power off on exit.

.NOTES
    To rebuild the production USB/real-hardware ISO after running check.ps1 or
    run.ps1 -Iso, run scripts\make-iso.ps1 again (they can replace build\SnakeOS.iso).
#>
param(
    [switch]$Gui,
    [switch]$Keys,
    [switch]$Iso,
    [switch]$Bios,
    [switch]$SerialStdio,
    [string]$UserElf,
    [switch]$AsInit,
    # 0 = auto (generous safety ceiling; exits as soon as the kernel is ready)
    [double]$Timeout = 0,
    [switch]$Help
)
if ($Help) {
    Get-Help $PSCommandPath -Detailed
    return
}
$ErrorActionPreference = "Continue"  # cargo prints "Finished ..." on stderr
$root = Split-Path -Parent $PSScriptRoot
& (Join-Path $PSScriptRoot "env.ps1")
$cargo = Join-Path $env:CARGO_HOME "bin\cargo.exe"

# The helper scripts only need the Python standard library; any Python 3 works.
. (Join-Path $PSScriptRoot "common.ps1")
$py = Find-Python
if (-not $py) { Write-Error "Python 3 not found (set PYTHON or add it to PATH)"; exit 1 }
$pyExe = $py.Exe
$pyArgs = $py.Args
if (Test-Path $cargo) {
    if ($SerialStdio) {
        Show-Toolchain -Cargo $cargo -Root $root 6>&1 | ForEach-Object { [Console]::Error.WriteLine($_.ToString()) }
    } else {
        Show-Toolchain -Cargo $cargo -Root $root
    }
}

if ($AsInit -and (-not $UserElf -or $Gui -or $Keys)) {
    Write-Error "-AsInit requires -UserElf and powers off after init exits"
    exit 1
}
if ($UserElf) { $UserElf = (Resolve-Path -LiteralPath $UserElf -ErrorAction Stop).Path }
Push-Location $root
try {
    Build-SnakeOS -Cargo $cargo
    if (-not $UserElf) {
        # Stage the current init and shell, even when a previous build exists.
        & $pyExe @pyArgs (Join-Path $root "tools\mkuser.py") "--build" | ForEach-Object {
            if ($SerialStdio) { [Console]::Error.WriteLine($_) } else { Write-Output $_ }
        }
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    }
    $runArgs = @((Join-Path $root "scripts\run-qemu.py"), "--timeout", $Timeout)
    if ($UserElf) { $runArgs += @("--user-elf", $UserElf) }
    else { $runArgs += "--resident-shell" }  # production kernel boots initramfs PID 1 + Shell
    if ($AsInit) { $runArgs += "--as-init" }
    if ($Gui) { $runArgs += @("--gui", "--interactive") }
    if ($SerialStdio) { $runArgs += "--serial-stdio" }
    if ($Keys) { $runArgs += "--keys" }
    if ($Bios) { $runArgs += @("--bios", "--iso") }
    elseif ($Iso) { $runArgs += "--iso" }
    & $pyExe @pyArgs @runArgs
    exit $LASTEXITCODE
} finally {
    Pop-Location
}
