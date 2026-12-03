# 采样当前应用进程树的内存与空闲 CPU。
# 用法：pwsh -File scripts/measure-memory.ps1 -ExePath src-tauri\target\debug\amp-tauri.exe [-Seconds 25]
param(
  [Parameter(Mandatory = $true)][string]$ExePath,
  [int]$Seconds = 25
)

$ErrorActionPreference = 'Stop'
$exe = (Resolve-Path $ExePath).Path
$started = $false
$existing = Get-Process -Name amp-tauri -ErrorAction SilentlyContinue
if ($existing) {
  $proc = $existing | Select-Object -First 1
  Write-Host "复用已在运行的进程 PID=$($proc.Id)（不会在结束时关闭）"
} else {
  $proc = Start-Process -FilePath $exe -PassThru
  $started = $true
}

Start-Sleep -Seconds $Seconds

$all = Get-CimInstance Win32_Process
$ids = [System.Collections.Generic.List[int]]::new()
$ids.Add($proc.Id)
$queue = [System.Collections.Generic.Queue[int]]::new()
$queue.Enqueue($proc.Id)
while ($queue.Count -gt 0) {
  $cur = $queue.Dequeue()
  foreach ($child in $all | Where-Object { $_.ParentProcessId -eq $cur }) {
    $ids.Add($child.ProcessId)
    $queue.Enqueue($child.ProcessId)
  }
}

$snap = foreach ($id in $ids) {
  $p = Get-Process -Id $id -ErrorAction SilentlyContinue
  if ($p) {
    $ci = $all | Where-Object { $_.ProcessId -eq $id }
    $role = if ($ci.CommandLine -match '--type=([a-z-]+)') { $matches[1] } else { 'main' }
    [pscustomobject]@{
      Pid     = $p.Id
      Name    = $p.ProcessName
      Role    = $role
      WS_MB   = [math]::Round($p.WorkingSet64 / 1MB, 1)
      Priv_MB = [math]::Round($p.PrivateMemorySize64 / 1MB, 1)
    }
  }
}

$snap | Sort-Object WS_MB -Descending | Format-Table -AutoSize | Out-String -Width 100 | Write-Host

$t0 = ($snap | ForEach-Object { (Get-Process -Id $_.Pid).TotalProcessorTime.TotalSeconds } | Measure-Object -Sum).Sum
Start-Sleep -Seconds 10
$snap2 = foreach ($id in $ids) { Get-Process -Id $id -ErrorAction SilentlyContinue }
$t1 = ($snap2 | ForEach-Object { $_.TotalProcessorTime.TotalSeconds } | Measure-Object -Sum).Sum

"procs={0}  WS={1} MB  Private={2} MB  idleCPU={3:N2}%" -f `
  $snap.Count, `
  [math]::Round(($snap | Measure-Object WS_MB -Sum).Sum, 1), `
  [math]::Round(($snap | Measure-Object Priv_MB -Sum).Sum, 1), `
  (($t1 - $t0) / 10 * 100)

if ($started) {
  Stop-Process -Id $proc.Id -Force
  Write-Host '已关闭本次启动的进程'
}