#requires -Version 5.1
param(
  [string]$Exe = (Join-Path $PSScriptRoot "..\pc\target\release\lanlink.exe"),
  [int]$WarmupSeconds = 5,
  [int]$Samples = 5,
  [int]$IntervalSeconds = 1,
  [switch]$KeepRunning
)

$ErrorActionPreference = "Stop"
$exePath = [System.IO.Path]::GetFullPath($Exe)
if (-not (Test-Path $exePath)) {
  throw "Release binary not found: $exePath"
}

$process = Get-Process -Name "lanlink" -ErrorAction SilentlyContinue | Select-Object -First 1
$startedHere = $false
if (-not $process) {
  $process = Start-Process -FilePath $exePath -PassThru
  $startedHere = $true
  Write-Host "started $exePath (pid $($process.Id))"
} else {
  Write-Host "measuring existing lanlink.exe (pid $($process.Id))"
}

try {
  Start-Sleep -Seconds $WarmupSeconds
  $process.Refresh()
  if ($process.HasExited) {
    throw "lanlink.exe exited before measurement"
  }

  $cpuStart = $process.TotalProcessorTime
  $wallStart = Get-Date
  $values = @()
  for ($i = 1; $i -le $Samples; $i++) {
    $counter = Get-CimInstance Win32_PerfFormattedData_PerfProc_Process -Filter "IDProcess=$($process.Id)"
    if (-not $counter) {
      throw "Private Working Set counter unavailable for pid $($process.Id)"
    }
    $bytes = [double]$counter.WorkingSetPrivate
    $values += $bytes
    Write-Host ("sample {0}: {1:N2} MB private working set" -f $i, ($bytes / 1MB))
    if ($i -lt $Samples) {
      Start-Sleep -Seconds $IntervalSeconds
    }
  }
  $wallSeconds = ((Get-Date) - $wallStart).TotalSeconds
  $process.Refresh()
  $cpuMs = (($process.TotalProcessorTime - $cpuStart).TotalMilliseconds)

  $average = ($values | Measure-Object -Average).Average
  $minimum = ($values | Measure-Object -Minimum).Minimum
  $maximum = ($values | Measure-Object -Maximum).Maximum
  $cpuPercent = if ($wallSeconds -gt 0) { ($cpuMs / ($wallSeconds * 1000)) * 100 } else { 0 }

  Write-Host ""
  Write-Host ("Private Working Set: avg {0:N2} MB, min {1:N2} MB, max {2:N2} MB" -f ($average / 1MB), ($minimum / 1MB), ($maximum / 1MB))
  Write-Host ("Idle CPU: {0:N0} ms over {1:N1} s ({2:N2}% of one core)" -f $cpuMs, $wallSeconds, $cpuPercent)
  Write-Host ("PID: {0}; samples: {1}; warmup: {2} s" -f $process.Id, $Samples, $WarmupSeconds)
}
finally {
  if ($startedHere -and -not $KeepRunning) {
    if (-not $process.HasExited) {
      Stop-Process -Id $process.Id -Force
    }
    Write-Host "stopped pid $($process.Id)"
  }
}
