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
