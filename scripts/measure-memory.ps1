# 采样指定程序路径的进程树内存与 CPU。
# 用法：pwsh -File scripts/measure-memory.ps1 -ExePath src-tauri\target\release\auralis.exe
# 同路径有多个进程时用 -TargetProcessId 指定；-OutputPath 额外保存 JSON 结果。
param(
  [Parameter(Mandatory = $true)][string]$ExePath,
  [int]$TargetProcessId,
  [ValidateRange(0, 300)][int]$Seconds = 25,
  [ValidateRange(1, 60)][int]$CpuSeconds = 10,
  [string]$OutputPath
)

$ErrorActionPreference = 'Stop'
$exe = (Resolve-Path -LiteralPath $ExePath).Path
$candidates = @(Get-CimInstance Win32_Process | Where-Object { $_.ExecutablePath -eq $exe })
if ($TargetProcessId) {
  $candidates = @($candidates | Where-Object { $_.ProcessId -eq $TargetProcessId })
  if ($candidates.Count -ne 1) { throw '指定的进程不存在，或其程序路径不匹配。' }
} elseif ($candidates.Count -gt 1) {
  throw '发现多个相同路径的进程，请指定 -TargetProcessId。'
}
$started = $candidates.Count -eq 0
$proc = if ($started) { Start-Process -FilePath $exe -WindowStyle Hidden -PassThru } else { Get-Process -Id $candidates[0].ProcessId }
try {
  Start-Sleep -Seconds $Seconds
  $all = Get-CimInstance Win32_Process
  $ids = [System.Collections.Generic.HashSet[int]]::new()
  $pending = [System.Collections.Generic.Queue[int]]::new()
  [void]$ids.Add($proc.Id)
  $pending.Enqueue($proc.Id)
  while ($pending.Count -gt 0) {
    $parent = $pending.Dequeue()
    foreach ($child in $all | Where-Object { $_.ParentProcessId -eq $parent }) {
      if ($ids.Add($child.ProcessId)) { $pending.Enqueue($child.ProcessId) }
    }
  }
  $snap = @(foreach ($id in $ids) {
    $p = Get-Process -Id $id -ErrorAction SilentlyContinue
    if ($p) {
      $ci = $all | Where-Object { $_.ProcessId -eq $id }
      $role = if ($ci.CommandLine -match '--type=([a-z-]+)') { $matches[1] } else { 'main' }
      [pscustomobject]@{ Pid=$p.Id; Name=$p.ProcessName; Role=$role
        WS_MB=[math]::Round($p.WorkingSet64 / 1MB, 1)
        Priv_MB=[math]::Round($p.PrivateMemorySize64 / 1MB, 1)
        CpuSeconds=$p.TotalProcessorTime.TotalSeconds }
    }
  })
  $watch = [Diagnostics.Stopwatch]::StartNew()
  Start-Sleep -Seconds $CpuSeconds
  $cpu = 0.0
  foreach ($sample in $snap) {
    $p = Get-Process -Id $sample.Pid -ErrorAction SilentlyContinue
    if ($p) { $cpu += [math]::Max(0, $p.TotalProcessorTime.TotalSeconds - $sample.CpuSeconds) }
  }
  $result = [pscustomobject]@{ CapturedAt=(Get-Date).ToString('o'); ExePath=$exe; RootPid=$proc.Id
    ProcessCount=$snap.Count; WorkingSetMB=[math]::Round(($snap | Measure-Object WS_MB -Sum).Sum, 1)
    PrivateMB=[math]::Round(($snap | Measure-Object Priv_MB -Sum).Sum, 1)
    CpuPercentOfOneCore=[math]::Round($cpu / $watch.Elapsed.TotalSeconds * 100, 2)
    Processes=@($snap | Select-Object Pid,Name,Role,WS_MB,Priv_MB) }
  $snap | Select-Object Pid,Name,Role,WS_MB,Priv_MB | Sort-Object WS_MB -Descending | Format-Table -AutoSize
  $result | Select-Object ProcessCount,WorkingSetMB,PrivateMB,CpuPercentOfOneCore | Format-List
  if ($OutputPath) { $result | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $OutputPath -Encoding utf8 }
} finally {
  if ($started) { Stop-Process -Id $proc.Id -ErrorAction SilentlyContinue }
}
