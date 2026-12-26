param(
    [switch]$Gui,
    [switch]$Keys,
    [switch]$Iso,
    [switch]$Bios,
    [switch]$SerialStdio,
    [string]$UserElf,
    [switch]$AsInit,
    # 0 = auto (generous safety ceiling; exits as soon as the kernel is ready)
    [double]$Timeout = 0
)
$ErrorActionPreference = "Continue"  # cargo prints "Finished ..." on stderr
# Build loader + kernel and boot them under QEMU (OVMF/UEFI by default, SeaBIOS with -Bios).
# Usage: scripts\run.ps1 [-Gui] [-Keys] [-Iso] [-Bios] [-SerialStdio] [-UserElf PATH [-AsInit]] [-Timeout 0]
#   -SerialStdio streams COM1 to this terminal and forwards typed keys to the
#   guest shell (Ctrl-] quits); no window is needed.
#   -Timeout 0 (default) uses a generous auto ceiling and exits as soon as the
#   kernel is ready; pass a positive number only to force a hard cap.
$root = Split-Path -Parent $PSScriptRoot
& (Join-Path $PSScriptRoot "env.ps1")
$cargo = Join-Path $env:CARGO_HOME "bin\cargo.exe"

# The helper scripts only need the Python standard library; any Python 3 works.
. (Join-Path $PSScriptRoot "common.ps1")
$py = Find-Python
if (-not $py) { Write-Error "Python 3 not found (set PYTHON or add it to PATH)"; exit 1 }
$pyExe = $py.Exe
$pyArgs = $py.Args
if (Test-Path $cargo) { Show-Toolchain -Cargo $cargo -Root $root }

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
        & $pyExe @pyArgs (Join-Path $root "tools\mkuser.py") "--build"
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
