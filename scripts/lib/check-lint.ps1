# Static checks for the baseline regression: clippy over the crates that
# build for x86_64-unknown-none and rustfmt --check over the crates that are
# kept rustfmt-clean (the new `snake-logic` crate plus the small support
# crates; the legacy kernel tree is not bulk-reformatted).

function Find-ToolchainTool {
    param([string]$Root, [string]$Name)
    $tools = Join-Path $Root ".tools\toolchain\rustup\toolchains"
    if (-not (Test-Path $tools)) { return $null }
    $found = @()
    foreach ($d in Get-ChildItem -Path $tools -Directory) {
        $p = Join-Path $d.FullName "bin\$Name"
        if (Test-Path $p) { $found += $p }
    }
    if ($found.Count -eq 0) { return $null }
    # Prefer the pinned GNU toolchain, then any other installed toolchain.
    $pinned = $found | Where-Object { $_ -match 'x86_64-pc-windows-gnu' } | Select-Object -First 1
    if ($pinned) { return $pinned }
    return $found[0]
}

function Invoke-Lint {
    param(
        [string]$Root,
        [string]$Cargo,
        [string]$Baseline,
        $PyExe,
        $PyArgs
    )
    $ok = $true
    Push-Location $Root
    try {
    # Clippy is driven through `RUSTC_WORKSPACE_WRAPPER`: the pinned GNU
    # toolchain does not ship a cargo-clippy binary, but a clippy-driver of
    # the same rustc version can wrap workspace crates directly.
    $clippy = Find-ToolchainTool -Root $Root -Name "clippy-driver.exe"
    if ($clippy) {
        Write-Host "[baseline] clippy: kernel/demo/logic/user-abi/bios/user (selftest,disk-write; x86_64-unknown-none)"
        # The pinned GNU toolchain has no clippy-driver, so clippy comes from
        # the MSVC toolchain; wrap it through scripts/lib/clippy-wrapper.cmd so
        # workspace build scripts (e.g. src/kernel/build.rs) still compile with
        # the real host rustc instead of the MSVC clippy-driver.
        $wrapperCmd = Join-Path $Root "scripts\lib\clippy-wrapper.cmd"
        $wrapperPy = Join-Path $Root "scripts\lib\clippy-wrapper.py"
        $env:RUSTC_WORKSPACE_WRAPPER = $wrapperCmd
        $env:SNAKE_CLIPPY_PY = $PyExe
        $env:SNAKE_CLIPPY_WRAPPER = $wrapperPy
        $env:SNAKE_CLIPPY_DRIVER = $clippy
        try {
            $r = Invoke-Capture -Exe $Cargo -LogPath (Join-Path $Baseline "lint-clippy.log") -Arguments @(
                "check", "-p", "snake-kernel", "-p", "snake-demo", "-p", "snake-font", "-p", "snake-logic",
                "-p", "snake-user-abi", "-p", "snake-bios", "-p", "snake-bios-mbr",
                "--target", "x86_64-unknown-none", "--release",
                "--features", "snake-kernel/selftest,snake-kernel/disk-write"
            )
            if ($r.ExitCode -eq 0 -and $r.Text -notmatch '(?m)^warning: ') {
                $r = Invoke-Capture -Exe $Cargo -LogPath (Join-Path $Baseline "lint-clippy-user.log") -Arguments @(
                    "check", "--manifest-path", "src/user/Cargo.toml", "--workspace", "--locked", "--offline",
                    "--target", "x86_64-unknown-none", "--release"
                )
            }
        } finally {
            Remove-Item Env:RUSTC_WORKSPACE_WRAPPER -ErrorAction SilentlyContinue
            Remove-Item Env:SNAKE_CLIPPY_PY -ErrorAction SilentlyContinue
            Remove-Item Env:SNAKE_CLIPPY_WRAPPER -ErrorAction SilentlyContinue
            Remove-Item Env:SNAKE_CLIPPY_DRIVER -ErrorAction SilentlyContinue
        }
        if ($r.ExitCode -ne 0 -or $r.Text -match '(?m)^warning: ') {
            Write-Host "[baseline] FAIL: clippy reported warnings/errors (see lint-clippy*.log)"
            ($r.Text -split "`n" | Select-Object -Last 25) | ForEach-Object { Write-Host ("  " + $_) }
            $ok = $false
        } else {
            Write-Host "[baseline] clippy: ok (0 warnings)"
        }
    } else {
        Write-Host "[baseline] clippy: skipped (clippy-driver.exe not found in .tools toolchain)"
    }

    $rustfmt = Find-ToolchainTool -Root $Root -Name "rustfmt.exe"
    if ($rustfmt) {
        $files = @()
        foreach ($dir in @("src\font\src", "src\logic\src", "src\user-abi\src", "src\user", "src\boot-abi\src", "src\demo\src", "src\loader\src", "src\bios", "src\kernel\src")) {
            $full = Join-Path $Root $dir
            if (Test-Path $full) {
                $files += Get-ChildItem -Path $full -Recurse -Filter "*.rs" | ForEach-Object { $_.FullName }
            }
        }
        $r = Invoke-Capture -Exe $rustfmt -LogPath (Join-Path $Baseline "lint-fmt.log") -Arguments (@("--edition", "2021", "--check") + $files)
        if ($r.ExitCode -ne 0) {
            Write-Host "[baseline] FAIL: rustfmt --check reported formatting differences (see lint-fmt.log)"
            ($r.Text -split "`n" | Select-Object -Last 25) | ForEach-Object { Write-Host ("  " + $_) }
            $ok = $false
        } else {
            Write-Host "[baseline] rustfmt: ok ($($files.Count) files)"
        }
    } else {
        Write-Host "[baseline] rustfmt: skipped (rustfmt.exe not found in .tools toolchain)"
    }

    } finally {
        Pop-Location
    }
    return $ok
}
