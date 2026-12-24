# Build loader + kernel, assemble BIOSBOOT.IMG (stage 2 no-emulation image),
# and pack build\SnakeOS.iso (dual-boot ISO-9660: legacy BIOS via El Torito
# no-emulation + UEFI via the EFI section; /KERNEL.ELF is stored once in the
# ISO-9660 tree and read by both boot paths). The ISO is also hybrid: MBR
# boot code (src/bios/mbr/src/lib.rs) + GPT ESP entry point at the same EFIBOOT.IMG
# extent, so the same file can be written to a USB stick or hard disk and
# booted by BIOS or UEFI (512-byte sectors).
# This is the real-hardware build: no `selftest` or `disk-write` feature, so
# no self-tests or driver write/flush tests run and the runtime filesystem is
# strictly read-only (mounts FAT32 and reads files, never writes to disks).
# Usage: scripts\make-iso.ps1
$ErrorActionPreference = "Continue"  # cargo prints "Finished ..." on stderr
$root = Split-Path -Parent $PSScriptRoot
$env:RUSTUP_HOME = Join-Path $root ".tools\toolchain\rustup"
$env:CARGO_HOME = Join-Path $root ".tools\toolchain\cargo"
$cargo = Join-Path $root ".tools\toolchain\cargo\bin\cargo.exe"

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

    $stage = Join-Path $root "build\esp"
    if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
    New-Item -ItemType Directory -Force -Path (Join-Path $stage "EFI\BOOT") | Out-Null
    Copy-Item (Join-Path $root "build\target\x86_64-unknown-uefi\release\snake-loader.efi") `
        (Join-Path $stage "EFI\BOOT\BOOTX64.EFI")
    Copy-Item (Join-Path $root "build\target\x86_64-unknown-none\release\snake-kernel") `
        (Join-Path $stage "kernel.elf")

    $iso = Join-Path $root "build\SnakeOS.iso"
    & $pyExe @pyArgs (Join-Path $root "tools\mkiso.py") $stage $iso
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    Write-Host "ISO ready: $iso"
    exit 0
} finally {
    Pop-Location
}
