<#
.SYNOPSIS
    Run the serial TTY / COM1-COM2 isolation suite separately from the baseline.

.DESCRIPTION
    Standalone entry point for scripts/check_serial.py, split out of
    scripts/check.ps1 so the full baseline stays fast. Boots QEMU with
    --serial-stdio and drives the guest keyboard through the QEMU monitor:
      - TTY.ELF raw input, line editing and Ctrl+D EOF
      - TTY.ELF as PID 1 (init)
      - resident Shell over serial: jobs, pipes, locale, dmesg, editor, files
    Each session takes ~15-20s (SH ~80s), so the whole suite runs ~2 minutes.

    Prerequisites: build artifacts from check.ps1 or run.ps1 dev must exist
    (build\user\*.ELF, build\SnakeOS.iso, build\esp.img). This script does not
    build; run scripts\check.ps1 (or scripts\run.ps1 dev) first.

.PARAMETER Resident
    Test the production resident shell (--resident).

.PARAMETER Source
    Test a disposable copy of a source volume image (--source <path>).

.PARAMETER Port
    Base monitor port for the QEMU sessions (default 46128).

.PARAMETER Help
    Show this help and exit.

.EXAMPLE
    .\scripts\check-serial.ps1
    Run the default serial suite (UEFI TTY + PID 1, BIOS Shell).

.EXAMPLE
    .\scripts\check-serial.ps1 -Source build\rust-source.img
    Verify source-volume write, reboot replay and tar export.

.NOTES
    Results are printed to the console only; nothing is added to
    build\baseline\summary.txt.
#>
param(
    [switch]$Resident,
    [string]$Source,
    [int]$Port = 46128,
    [switch]$Help
)
if ($Help) {
    Get-Help $PSCommandPath -Detailed
    return
}
$ErrorActionPreference = "Continue"
$root = Split-Path -Parent $PSScriptRoot
& (Join-Path $PSScriptRoot "env.ps1")
. (Join-Path $PSScriptRoot "common.ps1")
$py = Find-Python
if (-not $py) { Write-Error "Python 3 not found (set PYTHON or add it to PATH)"; exit 1 }
$pyExe = $py.Exe
$pyArgs = $py.Args
$cargo = Join-Path $env:CARGO_HOME "bin\cargo.exe"
if (Test-Path $cargo) { Show-Toolchain -Cargo $cargo -Root $root }

$runArgs = @((Join-Path $root "scripts\check_serial.py"))
if ($Resident) { $runArgs += "--resident" }
if ($Source) { $runArgs += @("--source", (Resolve-Path -LiteralPath $Source -ErrorAction Stop).Path) }
$runArgs += @("--port", $Port)

Push-Location $root
try {
    & $pyExe @pyArgs @runArgs
    exit $LASTEXITCODE
} finally {
    Pop-Location
}
