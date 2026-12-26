# Build loader + kernel, assemble BIOSBOOT.IMG (stage 2 no-emulation image),
# and pack build\SnakeOS.iso (dual-boot ISO-9660: legacy BIOS via El Torito
# no-emulation + UEFI via the EFI section; /KERNEL.ELF is stored once in the
# ISO-9660 tree and read by both boot paths). The ISO is also hybrid: MBR
# boot code (src/bios/mbr/src/lib.rs) + GPT ESP entry point at the same EFIBOOT.IMG
# extent, so the same file can be written to a USB stick or hard disk and
# booted by BIOS or UEFI (512-byte sectors).
# No selftests. Default builds keep disks read-only. -EnableSaves allows
# writes in /mnt/SAVES on the first FAT32 data volume and names the ISO separately.
param([switch]$EnableSaves)
$ErrorActionPreference = "Continue"  # cargo prints "Finished ..." on stderr
$root = Split-Path -Parent $PSScriptRoot
& (Join-Path $PSScriptRoot "env.ps1")
$cargo = Join-Path $env:CARGO_HOME "bin\cargo.exe"

. (Join-Path $PSScriptRoot "common.ps1")
$py = Find-Python
if (-not $py) { Write-Error "Python 3 not found (set PYTHON or add it to PATH)"; exit 1 }
$pyExe = $py.Exe
$pyArgs = $py.Args

Push-Location $root
try {
    Build-SnakeOS -Cargo $cargo -EnableSaves:$EnableSaves
    & $pyExe @pyArgs (Join-Path $root "tools\mkuser.py") "--build"
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

    $stage = Join-Path $root "build\esp"
    $ErrorActionPreference = "Stop"
    & $pyExe @pyArgs (Join-Path $root "tools\mkinitramfs.py") (Join-Path $stage "initrd.img")
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    # mkiso packs the whole directory. Do not include unexpected files.
    $expected = @((Join-Path $stage "EFI\BOOT\BOOTX64.EFI"), (Join-Path $stage "kernel.elf"), (Join-Path $stage "initrd.img"))
    if (Test-Path -LiteralPath $stage) {
        foreach ($file in Get-ChildItem -LiteralPath $stage -Recurse -File -Force) {
            if ($file.FullName -notin $expected) { throw "Unexpected ISO input: $($file.FullName)" }
        }
    }
    New-Item -ItemType Directory -Force -Path (Join-Path $stage "EFI\BOOT") | Out-Null
    Copy-Item (Join-Path $root "build\target\x86_64-unknown-uefi\release\snake-loader.efi") `
        (Join-Path $stage "EFI\BOOT\BOOTX64.EFI")
    Copy-Item (Join-Path $root "build\target\x86_64-unknown-none\release\snake-kernel") `
        (Join-Path $stage "kernel.elf")

    $name = if ($EnableSaves) { "SnakeOS-saves.iso" } else { "SnakeOS.iso" }
    $iso = Join-Path $root "build\$name"
    & $pyExe @pyArgs (Join-Path $root "tools\mkiso.py") $stage $iso
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    Write-Host "ISO ready: $iso"
    exit 0
} finally {
    Pop-Location
}
