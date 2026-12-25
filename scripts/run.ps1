param(
    [switch]$Gui,
    [switch]$Keys,
    [switch]$Iso,
    [switch]$Bios,
    [string]$UserElf,
    [switch]$AsInit,
    # 0 = auto (generous safety ceiling; exits as soon as the kernel is ready)
    [double]$Timeout = 0
)
$ErrorActionPreference = "Continue"  # cargo prints "Finished ..." on stderr
# Build loader + kernel and boot them under QEMU (OVMF/UEFI by default, SeaBIOS with -Bios).
# Usage: scripts\run.ps1 [-Gui] [-Keys] [-Iso] [-Bios] [-UserElf PATH [-AsInit]] [-Timeout 0]
#   -Timeout 0 (default) uses a generous auto ceiling and exits as soon as the
#   kernel is ready; pass a positive number only to force a hard cap.
$root = Split-Path -Parent $PSScriptRoot
$env:RUSTUP_HOME = Join-Path $root ".tools\toolchain\rustup"
$env:CARGO_HOME = Join-Path $root ".tools\toolchain\cargo"
$cargo = Join-Path $root ".tools\toolchain\cargo\bin\cargo.exe"

# The helper scripts only need the Python standard library; any Python 3 works.
. (Join-Path $PSScriptRoot "common.ps1")
$py = Find-Python
if (-not $py) { Write-Error "Python 3 not found (set PYTHON or add it to PATH)"; exit 1 }
$pyExe = $py.Exe
$pyArgs = $py.Args
if (Test-Path $cargo) { Show-Toolchain -Cargo $cargo -Root $root }

if ($AsInit -and (-not $UserElf -or $Gui -or $Keys)) {
    Write-Error "-AsInit requires -UserElf and powers off before the interactive demo"
    exit 1
}
if ($UserElf) { $UserElf = (Resolve-Path -LiteralPath $UserElf -ErrorAction Stop).Path }
Push-Location $root
try {
    & $cargo build --release -p snake-loader --target x86_64-unknown-uefi
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    & $cargo build --release -p snake-kernel --target x86_64-unknown-none
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    $runArgs = @((Join-Path $root "scripts\run-qemu.py"), "--timeout", $Timeout)
    if ($UserElf) { $runArgs += @("--user-elf", $UserElf) }
    if ($AsInit) { $runArgs += "--as-init" }
    if ($Gui) { $runArgs += @("--gui", "--interactive") }
    if ($Keys) { $runArgs += "--keys" }
    if ($Bios) { $runArgs += @("--bios", "--iso") }
    elseif ($Iso) { $runArgs += "--iso" }
    & $pyExe @pyArgs @runArgs
    exit $LASTEXITCODE
} finally {
    Pop-Location
}
