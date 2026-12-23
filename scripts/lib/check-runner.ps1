# Optional parallel pre-run: launch up to $Parallel runner processes, each
# isolated by --run-dir and a distinct monitor port. The sequential loop in
# check.ps1 then only reads their logs/artifacts and runs the assertions.

function Start-ParallelRuns {
    param(
        [object[]]$Modes,
        [int]$Parallel,
        [string]$Baseline,
        [string]$Runner,
        [string]$PyExe,
        $PyArgs
    )
    # Optional parallel pre-run: launch up to $Parallel runner processes, each
    # isolated by --run-dir and a distinct monitor port. The sequential loop
    # below then only reads their logs/artifacts and runs the assertions.
    $PreRun = @{}
    if ($Parallel -gt 1) {
        Write-Host "[baseline] launching $($Modes.Count) QEMU chains, up to $Parallel in parallel"
        $workRoot = Join-Path $Baseline "work"
        New-Item -ItemType Directory -Force -Path $workRoot | Out-Null
        $queue = New-Object System.Collections.Queue
        $idx = 0
        foreach ($m in $Modes) {
            $queue.Enqueue(@{ Mode = $m; Index = $idx })
            $idx++
        }
        $active = New-Object System.Collections.ArrayList
        while ($queue.Count -gt 0 -or $active.Count -gt 0) {
            while ($active.Count -lt $Parallel -and $queue.Count -gt 0) {
                $item = $queue.Dequeue()
                $m = $item.Mode
                $mName = $m.Name
                $work = Join-Path $workRoot $mName
                New-Item -ItemType Directory -Force -Path $work | Out-Null
                $outLog = Join-Path $Baseline "$mName.log"
                $errLog = Join-Path $Baseline "$mName.stderr.log"
                $port = 45600 + $item.Index * 2
                $argParts = @()
                if ($PyArgs) { $argParts += @($PyArgs) }
                $argParts += "`"$Runner`""
                foreach ($a in $m.RunArgs) { $argParts += "`"$a`"" }
                $argParts += @("--run-dir", "`"$work`"", "--monitor-port", "$port")
                # Use System.Diagnostics.Process directly: Windows PowerShell
                # 5.1's Start-Process chokes when the environment contains both
                # HTTPS_PROXY and https_proxy (Git Bash sets both).
                $psi = New-Object System.Diagnostics.ProcessStartInfo
                $psi.FileName = $PyExe
                $psi.Arguments = ($argParts -join " ")
                $psi.UseShellExecute = $false
                $psi.CreateNoWindow = $true
                $psi.RedirectStandardOutput = $true
                $psi.RedirectStandardError = $true
                $proc = New-Object System.Diagnostics.Process
                $proc.StartInfo = $psi
                [void]$proc.Start()
                $outTask = $proc.StandardOutput.ReadToEndAsync()
                $errTask = $proc.StandardError.ReadToEndAsync()
                [void]$active.Add(@{
                    Name = $mName
                    Proc = $proc
                    OutTask = $outTask
                    ErrTask = $errTask
                    Out = $outLog
                    Err = $errLog
                })
            }
            Start-Sleep -Milliseconds 100
            for ($i = $active.Count - 1; $i -ge 0; $i--) {
                $entry = $active[$i]
                if ($entry.Proc.HasExited) {
                    $entry.Proc.WaitForExit()
                    $outText = [string]$entry.OutTask.Result
                    $errText = [string]$entry.ErrTask.Result
                    Set-Content -Path $entry.Out -Value $outText -Encoding UTF8
                    if ($errText) { Set-Content -Path $entry.Err -Value $errText -Encoding UTF8 }
                    $PreRun[$entry.Name] = @{
                        ExitCode = $entry.Proc.ExitCode
                        Out = $entry.Out
                        Err = $entry.Err
                    }
                    $active.RemoveAt($i)
                }
            }
        }
    }
    return $PreRun
}
