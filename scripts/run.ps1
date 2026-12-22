param(
    [switch]$Gui,
    [switch]$Keys,
    [switch]$Iso,
    [switch]$Bios,
    [double]$Timeout = 45
)
$ErrorActionPreference = "Continue"  # cargo prints "Finished ..." on stderr
# Build loader + kernel and boot them under QEMU (OVMF/UEFI by default, SeaBIOS with -Bios).
# Usage: scripts\run.ps1 [-Gui] [-Keys] [-Iso] [-Bios] [-Timeout 45]
$root = Split-Path -Parent $PSScriptRoot
$env:RUSTUP_HOME = Join-Path $root ".tools\toolchain\rustup"
$env:CARGO_HOME = Join-Path $root ".tools\toolchain\cargo"
$cargo = Join-Path $root ".tools\toolchain\cargo\bin\cargo.exe"

# The helper scripts only need the Python standard library; any Python 3 works.
$pyExe = $null
$pyArgs = @()
foreach ($cand in @("py", "python")) {
    $cmd = Get-Command $cand -ErrorAction SilentlyContinue
    if ($cmd) { $pyExe = $cmd.Source; if ($cand -eq "py") { $pyArgs = @("-3.15") }; break }
}
if (-not $pyExe) {
    $fallback = "C:\Users\WYB51\AppData\Local\Python\pythoncore-3.15-64\python.exe"
    if (Test-Path $fallback) { $pyExe = $fallback }
}
if (-not $pyExe) { Write-Error "Python 3 not found in PATH"; exit 1 }

Push-Location $root
try {
    & $cargo build --release -p snake-loader --target x86_64-unknown-uefi
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    & $cargo build --release -p snake-kernel --target x86_64-unknown-none
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    $runArgs = @((Join-Path $root "scripts\run-qemu.py"), "--timeout", $Timeout)
    if ($Gui) { $runArgs += @("--gui", "--interactive") }
    if ($Keys) { $runArgs += "--keys" }
    if ($Bios) { $runArgs += @("--bios", "--iso") }
    elseif ($Iso) { $runArgs += "--iso" }
    & $pyExe @pyArgs @runArgs
    exit $LASTEXITCODE
} finally {
    Pop-Location
}
