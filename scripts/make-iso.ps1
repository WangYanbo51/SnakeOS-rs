<#
.SYNOPSIS
    Build the production dual-boot ISO (build\SnakeOS.iso) for QEMU or real hardware.

.DESCRIPTION
    Builds loader + kernel with the production release profile (NO selftests),
    assembles BIOSBOOT.IMG (stage 2 no-emulation image), builds user programs
    and initramfs (including the CJK bitmap font), and packs a hybrid ISO-9660
    image: legacy BIOS El Torito no-emulation + UEFI EFI boot image, plus
    hybrid MBR boot code and a GPT ESP entry so the same file can be written to
    a USB stick/hard disk and booted via either BIOS or UEFI (512-byte sectors).
    /KERNEL.ELF is stored once in the ISO-9660 tree and read by both boot paths.

    Default builds write build\SnakeOS.iso and access disks read-only.
    Select at most one writable variant with a separate output name.

.PARAMETER PersistentRoot
    Use exactly one valid SNAKERO1 root volume, otherwise start Live. Produces SnakeOS-root.iso.

.PARAMETER EnableSource
    Enable writes only to a dedicated SNAKESRC disk. Produces SnakeOS-source.iso.

.PARAMETER EnableSaves
    Build the kernel with the `disk-write` feature so /mnt/SAVES on the first
    FAT32 data volume is writable (used for Snake score saves). Writes the
    image to build\SnakeOS-saves.iso instead of build\SnakeOS.iso.

.PARAMETER Accounts
    Use a mkaccounts.py database for the read-only Live image SnakeOS-login.iso.

.PARAMETER Help
    Show this help and exit. Equivalent to `-?` or `Get-Help .\scripts\make-iso.ps1 -Detailed`.

.EXAMPLE
    .\scripts\make-iso.ps1
    Produce the read-only production image build\SnakeOS.iso.

.EXAMPLE
    .\scripts\make-iso.ps1 -EnableSaves
    Produce build\SnakeOS-saves.iso with /mnt/SAVES write support.

.NOTES
    Writing to a USB stick overwrites the target medium. For raw/DD tools (Rufus
    DD image mode, dd), write build\SnakeOS.iso directly to the whole device.

    check.ps1 and run.ps1 -Iso can overwrite build\SnakeOS.iso with a test build.
    Re-run make-iso.ps1 right before copying or writing an image for real hardware.
#>
param(
    [switch]$EnableSaves,
    [switch]$EnableSource,
    [switch]$PersistentRoot,
    [ValidateNotNullOrEmpty()][string]$Accounts,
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

. (Join-Path $PSScriptRoot "common.ps1")
$py = Find-Python
if (-not $py) { Write-Error "Python 3 not found (set PYTHON or add it to PATH)"; exit 1 }
$pyExe = $py.Exe
$pyArgs = $py.Args

$login = $PSBoundParameters.ContainsKey("Accounts")
$initOptions = @()
if ($login) {
    if ($PersistentRoot -or $EnableSource -or $EnableSaves) { throw "Login requires read-only Live" }
    $initOptions = @("--accounts", (Resolve-Path -LiteralPath $Accounts -ErrorAction Stop).ProviderPath)
}
Push-Location $root
try {
    if (($EnableSource -and $EnableSaves) -or ($PersistentRoot -and ($EnableSource -or $EnableSaves))) { throw "Choose only one writable image type" }
    Build-SnakeOS -Cargo $cargo -EnableSaves:$EnableSaves -EnableSource:$EnableSource -PersistentRoot:$PersistentRoot
    & $pyExe @pyArgs (Join-Path $root "tools\mkuser.py") "--build"
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

    $stage = if ($login) { Join-Path $root "build\esp-login" } else { Join-Path $root "build\esp" }
    $ErrorActionPreference = "Stop"
    & $pyExe @pyArgs (Join-Path $root "tools\mkinitramfs.py") (Join-Path $stage "initrd.img") @initOptions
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

    $name = if ($login) { "SnakeOS-login.iso" } elseif ($PersistentRoot) { "SnakeOS-root.iso" } elseif ($EnableSource) { "SnakeOS-source.iso" } elseif ($EnableSaves) { "SnakeOS-saves.iso" } else { "SnakeOS.iso" }
    $iso = Join-Path $root "build\$name"
    & $pyExe @pyArgs (Join-Path $root "tools\mkiso.py") $stage $iso
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    # This ISO is packed outside run-qemu.py's pack_image cache; drop any stale
    # cache stamp so run-qemu.py never mistakes this image for its own output.
    Remove-Item -LiteralPath ($iso + ".sha256") -Force -ErrorAction SilentlyContinue
    Write-Host "ISO ready: $iso"
    exit 0
} finally {
    Pop-Location
}
