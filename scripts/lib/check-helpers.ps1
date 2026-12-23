# Shared helpers for the baseline regression scripts: process capture,
# JSON/report lookup and check-list bookkeeping.

function Invoke-Capture {
    param(
        [string]$Exe,
        [string[]]$Arguments,
        [string]$LogPath
    )
    $lines = & $Exe @Arguments 2>&1 | ForEach-Object { "$_" }
    $code = $LASTEXITCODE
    $text = ($lines -join "`n")
    if ($LogPath) { Set-Content -Path $LogPath -Value $text -Encoding UTF8 }
    return @{ ExitCode = $code; Text = $text }
}

function Read-Json {
    param([string]$Path)
    if (-not (Test-Path $Path)) { return $null }
    try {
        return (Get-Content -Raw -Path $Path -Encoding UTF8 | ConvertFrom-Json)
    } catch {
        return $null
    }
}

# Structured report lookup: missing key returns $null.
function Rep {
    param($Report, [string]$Key)
    if ($null -eq $Report) { return $null }
    $prop = $Report.PSObject.Properties[$Key]
    if ($null -eq $prop) { return $null }
    if ($null -eq $prop.Value) { return $null }
    return [string]$prop.Value
}

# Decimal number from a report value; accepts 0x-prefixed hex too (the kernel
# reports addresses/ports in hex). Anything else returns $null.
function RepNum {
    param($Report, [string]$Key)
    $v = Rep $Report $Key
    if ($null -eq $v) { return $null }
    $s = $v.Trim()
    if ($s -match '^0[xX][0-9a-fA-F]+$') {
        try {
            return [double][Convert]::ToUInt64($s.Substring(2), 16)
        } catch {
            return $null
        }
    }
    $n = 0.0
    $ok = [double]::TryParse(
        $s,
        [System.Globalization.NumberStyles]::Float,
        [System.Globalization.CultureInfo]::InvariantCulture,
        [ref]$n
    )
    if ($ok) { return $n }
    return $null
}

function Add-Check {
    param($Checks, [string]$Name, [bool]$Pass)
    [void]$Checks.Add(@{ Name = $Name; Pass = $Pass })
}
