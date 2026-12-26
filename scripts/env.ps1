<#
.SYNOPSIS
    Point this PowerShell session at the project-local Rust toolchain in .tools.

.DESCRIPTION
    Sets RUSTUP_HOME and CARGO_HOME to .tools\toolchain\{rustup,cargo} and prepends
    .tools\toolchain\cargo\bin to PATH (removing any duplicate entry). Only affects
    this PowerShell process and its child processes; it does NOT modify user or
    machine environment variables and does not change the global PATH on disk.

    Dot-source it to use cargo/rustc interactively in your current terminal:
        . .\scripts\env.ps1
    Entry scripts (run.ps1, check.ps1, make-iso.ps1) invoke it automatically for
    their own process and child processes.

.PARAMETER Help
    Show this help and exit. Equivalent to `Get-Help .\scripts\env.ps1 -Detailed`.

.EXAMPLE
    . .\scripts\env.ps1
    cargo build --release -p snake-kernel --target x86_64-unknown-none

.NOTES
    Dot-sourcing is required for the environment changes to persist in your
    current shell. Running `.\scripts\env.ps1` (without `.`) only changes a child
    scope, which is exactly how run.ps1 / check.ps1 / make-iso.ps1 use it.
#>
param([switch]$Help)
if ($Help) {
    Get-Help $PSCommandPath -Detailed
    return
}
# Only changes this PowerShell process and its children.
$toolchain = Join-Path (Split-Path -Parent $PSScriptRoot) ".tools\toolchain"
$bin = Join-Path $toolchain "cargo\bin"
foreach ($tool in "cargo.exe", "rustc.exe") {
    if (-not (Test-Path -LiteralPath (Join-Path $bin $tool))) {
        throw "Missing $tool in $bin"
    }
}
$env:RUSTUP_HOME = Join-Path $toolchain "rustup"
$env:CARGO_HOME = Join-Path $toolchain "cargo"
$env:Path = (@($bin) + @($env:Path -split ";" | Where-Object { $_ -ne $bin })) -join ";"
