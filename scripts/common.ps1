# Shared helpers for the PowerShell entry scripts (run.ps1 / check.ps1).
# Dot-source this file: `. (Join-Path $PSScriptRoot "common.ps1")`

# Locate a Python 3 interpreter without assuming any machine-specific path.
# Returns @{ Exe = <path>; Args = @(<prefix args>) } or $null.
function Find-Python {
    if ($env:PYTHON -and (Test-Path $env:PYTHON)) {
        return @{ Exe = $env:PYTHON; Args = @() }
    }
    # WindowsApps aliases can exist without a usable interpreter. Prefer a
    # real executable on PATH, including an activated virtual environment.
    $fallback = $null
    foreach ($cand in "py", "python3", "python") {
        foreach ($cmd in Get-Command $cand -CommandType Application -All -ErrorAction SilentlyContinue) {
            $python = @{ Exe = $cmd.Source; Args = @() }
            if ($cand -eq "py") { $python.Args = @("-3") }
            if ($cmd.Source -notlike "*\Microsoft\WindowsApps\*") { return $python }
            if (!$fallback) { $fallback = $python }
        }
    }
    $patterns = @()
    if ($env:LOCALAPPDATA) {
        $patterns += Join-Path $env:LOCALAPPDATA "Python\pythoncore-*\python.exe"
        $patterns += Join-Path $env:LOCALAPPDATA "Programs\Python\Python3*\python.exe"
    }
    if ($env:ProgramFiles) {
        $patterns += Join-Path $env:ProgramFiles "Python3*\python.exe"
    }
    $patterns += "C:\Python3*\python.exe"
    foreach ($pat in $patterns) {
        $hit = Get-ChildItem -Path $pat -ErrorAction SilentlyContinue |
            Sort-Object FullName -Descending | Select-Object -First 1
        if ($hit) { return @{ Exe = $hit.FullName; Args = @() } }
    }
    return $fallback
}

# Print the active rustc version and warn when it differs from the pinned
# channel in rust-toolchain.toml (reproducibility guard, see docs/REVIEW.md P2-6).
function Show-Toolchain {
    param([string]$Cargo, [string]$Root)
    $rustc = Join-Path (Split-Path -Parent $Cargo) "rustc.exe"
    if (-not (Test-Path $rustc)) { return }
    $line = (& $rustc -Vv 2>$null | Select-Object -First 1)
    if (-not $line) { return }
    Write-Host "[toolchain] $line"
    $pinFile = Join-Path $Root "rust-toolchain.toml"
    if (Test-Path $pinFile) {
        $pin = (Select-String -Path $pinFile -Pattern '^\s*channel\s*=\s*"([^"]+)"' |
            Select-Object -First 1).Matches.Groups[1].Value
        if ($pin -and ($pin -notmatch '^stable|^nightly|^beta')) {
            $want = ($pin -split '-')[0]
            if ($line -notmatch [regex]::Escape($want)) {
                Write-Host "[toolchain] WARNING: rustc does not match pinned channel '$pin'"
            }
        }
    }
}

# Run from the workspace root. Both entry points use the production profile.
function Build-SnakeOS {
    param([string]$Cargo, [switch]$EnableSaves, [switch]$EnableSource, [switch]$PersistentRoot)
    & $Cargo build --release -p snake-loader --target x86_64-unknown-uefi
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    $kernelArgs = @()
    if ($PersistentRoot) { $kernelArgs += @("--features", "persistent-root") }
    if ($EnableSource) { $kernelArgs += @("--features", "source-write") }
    if ($EnableSaves) { $kernelArgs += @("--features", "disk-write") }
    & $Cargo build --release -p snake-kernel --target x86_64-unknown-none @kernelArgs
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}
