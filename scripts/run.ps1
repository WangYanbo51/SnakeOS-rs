<#
.SYNOPSIS
    SnakeOS 启动菜单。直接指定模式可跳过菜单。
.DESCRIPTION
    persistent / live / login / source / saves 复用生产 ISO，默认 SeaBIOS 和 QEMU 原生窗口。
    dev 增量构建当前代码，默认 UEFI 磁盘。保留旧的 -Gui、-Iso、-Bios、-Keys 和 -UserElf。
    -Serial 使用终端，Ctrl+] 退出。-Smoke 无窗口验证启动。-Preview 仅显示启动计划。
.EXAMPLE
    .\scripts\run.ps1 persistent
.EXAMPLE
    .\scripts\run.ps1 live -Uefi -Serial
.EXAMPLE
    .\scripts\run.ps1 dev -Display sdl
.EXAMPLE
    .\scripts\run.ps1 -UserElf .\build\user\MYAPP.ELF -AsInit
#>
param(
    [Parameter(Position=0)]
    [ValidateSet('persistent','live','login','source','saves','dev')]
    [string]$Boot,
    [switch]$Menu,
    [switch]$Gui,
    [Alias('SerialStdio')][switch]$Serial,
    [switch]$Smoke,
    [ValidateSet('auto','gtk','sdl')][string]$Display = 'auto',
    [switch]$Uefi,
    [switch]$Bios,
    [switch]$Iso,
    [switch]$Keys,
    [string]$UserElf,
    [switch]$AsInit,
    [ValidateRange(0,2147483647)][double]$Timeout = 0,
    [switch]$Preview,
    [switch]$Help
)
if ($Help) { Get-Help $PSCommandPath -Detailed; return }

if ($Menu -or $PSBoundParameters.Count -eq 0) {
    if ($Boot -or $UserElf) { throw '菜单不能同时指定启动模式或 ELF。' }
    $choices = 'persistent','live','login','source','saves','dev'
    Write-Host @'
  SnakeOS  |  QEMU
  1  持久化根盘   root.img，可读写，首次启动自动创建
  2  Live         只读，直接进入 Shell
  3  登录         只读，需先制作登录 ISO
  4  源码卷       可读写，需已导入源码
  5  存档盘       可读写，使用 nvme.img
  6  开发版       增量构建并启动当前代码
  Q  退出
'@
    do {
        $choice = Read-Host '选择模式 [1]'
        if ($null -eq $choice -or $choice -eq 'q') { return }
        if ($choice -eq '') { $choice = '1' }
    } until ($choice -match '^[1-6]$')
    $Boot = $choices[[int]$choice - 1]
}
# Explicit legacy switches keep their original development build path.
$preferWindow = $Gui -or $Boot -or $PSBoundParameters.ContainsKey('Display')
if (!$Boot) { $Boot = 'dev' }
$Boot = $Boot.ToLowerInvariant()
$production = $Boot -ne 'dev'
if ($Bios -and $Uefi) { throw '-Bios 和 -Uefi 只能选择一个。' }
if ($production -and ($UserElf -or $Iso)) { throw '生产模式使用固定 ISO。-UserElf 和 -Iso 仅用于 dev。' }
if ($AsInit -and (!$UserElf -or $Keys -or $Gui)) { throw '-AsInit 需要 -UserElf，不能与 -Keys 或 -Gui 合用。' }
if ($Keys -and $Boot -eq 'login') { throw '登录界面不能自动注入 Shell 测试按键。' }
if (($Serial -and ($Gui -or $Smoke -or $Keys)) -or ($Gui -and ($Smoke -or $Keys))) {
    throw '窗口、串口和自动测试只能选择一种。'
}
$window = $preferWindow -and !($Serial -or $Smoke -or $Keys -or $AsInit)
if (!$window -and $Display -ne 'auto') { throw '-Display 只适用于窗口模式。' }

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$runArgs = @((Join-Path $PSScriptRoot 'run-qemu.py'))
if ($production) { $runArgs += @('--boot', $Boot) }
elseif ($UserElf) { $runArgs += @('--user-elf', (Resolve-Path -LiteralPath $UserElf -ErrorAction Stop).ProviderPath) }
else { $runArgs += '--resident-shell' }
if ($Bios -or ($production -and !$Uefi)) { $runArgs += '--bios' }
elseif ($Iso) { $runArgs += '--iso' }
if ($window) { $runArgs += @('--gui','--interactive','--display',$Display.ToLowerInvariant()) }
if ($Serial) { $runArgs += '--serial-stdio' }
if ($Keys) { $runArgs += '--keys' }
if ($AsInit) { $runArgs += '--as-init' }
if ($Timeout) { $runArgs += @('--timeout',$Timeout.ToString([cultureinfo]::InvariantCulture)) }
if ($Preview) { Write-Output "[$Boot] python $($runArgs -join ' ')"; return }

. (Join-Path $PSScriptRoot 'common.ps1')
$py = Find-Python
if (!$py) { throw '需要 Python 3，请设置 PYTHON 或 PATH。' }
$pyExe = $py.Exe
$pyArgs = $py.Args
Push-Location $root
try {
    if (!$production) {
        $ErrorActionPreference = 'Continue'  # Windows PowerShell treats cargo stderr as errors
        & (Join-Path $PSScriptRoot 'env.ps1')
        $cargo = Join-Path $env:CARGO_HOME 'bin\cargo.exe'
        Build-SnakeOS -Cargo $cargo
        if (!$UserElf) {
            & $pyExe @pyArgs (Join-Path $root 'tools\mkuser.py') --build | ForEach-Object {
                if ($Serial) { [Console]::Error.WriteLine($_) } else { Write-Output $_ }
            }
            if ($LASTEXITCODE) { exit $LASTEXITCODE }
        }
    }
    $ErrorActionPreference = 'Stop'
    & $pyExe @pyArgs @runArgs
    exit $LASTEXITCODE
} finally {
    Pop-Location
}
