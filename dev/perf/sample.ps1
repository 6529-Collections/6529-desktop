# JSON snapshot of a process tree: every descendant of -RootPid (by parent id),
# plus any live process whose image path starts with -PathPrefix.
param([Parameter(Mandatory = $true)][int]$RootPid, [string]$PathPrefix = "")
$all = Get-CimInstance Win32_Process -Property ProcessId, ParentProcessId, Name, ExecutablePath, HandleCount, CreationDate
$byParent = @{}
foreach ($p in $all) { $k = [int]$p.ParentProcessId; if (-not $byParent.ContainsKey($k)) { $byParent[$k] = @() }; $byParent[$k] += $p }
$tree = @{}
$queue = New-Object System.Collections.Queue
$root = $all | Where-Object { $_.ProcessId -eq $RootPid }
if ($root) { $tree[[int]$root.ProcessId] = $root; $queue.Enqueue([int]$root.ProcessId) }
while ($queue.Count -gt 0) {
  $id = $queue.Dequeue()
  foreach ($c in @($byParent[$id])) { if ($c -and -not $tree.ContainsKey([int]$c.ProcessId) -and $c.CreationDate -ge $root.CreationDate) { $tree[[int]$c.ProcessId] = $c; $queue.Enqueue([int]$c.ProcessId) } }
}
if ($PathPrefix) { foreach ($p in $all) { if ($p.ExecutablePath -and $p.ExecutablePath.StartsWith($PathPrefix, [StringComparison]::OrdinalIgnoreCase) -and -not $tree.ContainsKey([int]$p.ProcessId)) { $tree[[int]$p.ProcessId] = $p } } }
$perf = @{}
Get-CimInstance Win32_PerfRawData_PerfProc_Process -Property IDProcess, WorkingSetPrivate, WorkingSet, PrivateBytes | ForEach-Object { $perf[[int]$_.IDProcess] = $_ }
$out = foreach ($id in $tree.Keys) {
  $p = $tree[$id]; $pr = $perf[$id]
  $gp = Get-Process -Id $id -ErrorAction SilentlyContinue
  [pscustomobject]@{
    pid = $id; ppid = [int]$p.ParentProcessId; name = $p.Name
    cmd = ""
    wsPrivate = if ($pr) { [int64]$pr.WorkingSetPrivate } else { 0 }
    ws = if ($pr) { [int64]$pr.WorkingSet } else { 0 }
    privateBytes = if ($pr) { [int64]$pr.PrivateBytes } else { 0 }
    handles = [int]$p.HandleCount
    cpuMs = if ($gp) { [math]::Round($gp.TotalProcessorTime.TotalMilliseconds) } else { 0 }
  }
}
@{ t = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds(); procs = @($out) } | ConvertTo-Json -Depth 4 -Compress
