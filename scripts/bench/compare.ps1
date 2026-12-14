# Compares desktop usage trackers on a throwaway Windows machine: it installs and starts them.
# Run it in CI (.github/workflows/compare.yml), never on a computer with real logs: it replaces ~/.claude and ~/.codex.
param([int]$Rotate = 0, [string]$Out = 'bench-out', [int]$Import = 240, [int]$Idle = 120, [int]$Live = 120, [string]$Only = '')
$ErrorActionPreference = 'Stop'
if (-not $env:GITHUB_ACTIONS) { throw 'This replaces the AI tool logs of the current user. It only runs in GitHub Actions.' }
New-Item -ItemType Directory -Force $Out | Out-Null
$Out = (Resolve-Path $Out).Path
$local = $env:LOCALAPPDATA

$apps = @(
  @{ name = 'Tokencup'; file = (Get-ChildItem release -Filter '*setup.exe' | Select-Object -First 1 -ExpandProperty FullName); args = '/S'; exe = @("$local\Tokencup\tokencup.exe"); data = @("$env:APPDATA\dev.tokencup.app", "$local\dev.tokencup.app") }
  @{ name = 'cc-switch'; url = 'https://github.com/farion1231/cc-switch/releases/download/v4.0.54/CC-Switch-v4.0.54-Windows.msi'; sha = 'ad57ef9122cf2de4f70024689a0c1319ebd4b6ee7d38ab3fda52c7b64376d022'; exe = @("$local\Programs\CC Switch\cc-switch.exe", "$env:ProgramFiles\CC Switch\cc-switch.exe"); data = @("$HOME\.cc-switch") }
  @{ name = 'TokenTracker'; url = 'https://github.com/xiufengsun/TokenTracker/releases/download/v1.5.55/TokenTracker-Setup.exe'; sha = 'fd3af28b28825f1765ce1611831b3f93d00a5c052c8a3bd40e81ad218741be11'; args = '/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /LANG=english'; exe = @("$local\Programs\TokenTracker\TokenTracker.exe"); data = @("$HOME\.tokentracker", "$local\TokenTracker") }
  @{ name = 'Token Monitor'; url = 'https://github.com/Javis603/token-monitor/releases/download/v0.109.0/Token-Monitor-Setup-0.109.0.exe'; sha = 'a45f259e0819adaacabc350799458477347d0e315e82fca2e2cd63246adff731'; args = '/S /currentuser'; exe = @("$local\Programs\token-monitor\Token Monitor.exe", "$local\Programs\Token Monitor\Token Monitor.exe"); data = @("$env:APPDATA\Token Monitor") }
  @{ name = 'CodeBurn'; url = 'https://github.com/getagentseal/codeburn/releases/download/desktop-v0.9.28/CodeBurn-Setup-0.9.28.exe'; sha = 'f68f1f23f1acb9abd7556deee7377f2076c4ccea68b6e843721e8fd3939cc405'; args = '/S /currentuser'; exe = @("$local\Programs\CodeBurn\CodeBurn.exe", "$local\Programs\codeburn-desktop\CodeBurn.exe"); data = @("$HOME\.cache\codeburn", "$env:APPDATA\CodeBurn") }
)
$apps = @(0..($apps.Count - 1) | ForEach-Object { $apps[($_ + $Rotate) % $apps.Count] })
if ($Only) { $apps = @($apps | Where-Object { $_.name -eq $Only }) }

# A job object counts the CPU time of every process an app starts, also of those that already ended.
Add-Type -TypeDefinition @'
using System; using System.ComponentModel; using System.Runtime.InteropServices;
public sealed class AppJob {
  [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)] struct Startup { public int cb; public string a, b, c; public int x, y, w, h, cx, cy, fill, flags; public short show, r2; public IntPtr r3, i, o, e; }
  [StructLayout(LayoutKind.Sequential)] struct Info { public IntPtr process, thread; public int pid, tid; }
  [StructLayout(LayoutKind.Sequential)] struct Accounting { public long user, kernel, periodUser, periodKernel; public uint faults, total, active, terminated; }
  [DllImport("kernel32", CharSet = CharSet.Unicode, SetLastError = true)] static extern bool CreateProcessW(string app, string cmd, IntPtr pa, IntPtr ta, bool inherit, uint flags, IntPtr env, string dir, ref Startup s, out Info i);
  [DllImport("kernel32", SetLastError = true)] static extern IntPtr CreateJobObjectW(IntPtr a, IntPtr name);
  [DllImport("kernel32", SetLastError = true)] static extern bool AssignProcessToJobObject(IntPtr job, IntPtr process);
  [DllImport("kernel32", SetLastError = true)] static extern uint ResumeThread(IntPtr thread);
  [DllImport("kernel32", SetLastError = true)] static extern bool TerminateJobObject(IntPtr job, uint code);
  [DllImport("kernel32", SetLastError = true)] static extern bool QueryInformationJobObject(IntPtr job, int kind, out Accounting info, int size, IntPtr used);
  [DllImport("kernel32", SetLastError = true)] static extern bool QueryInformationJobObject(IntPtr job, int kind, IntPtr info, int size, IntPtr used);
  readonly IntPtr job; public readonly int Pid;
  public AppJob(string exe, string dir) {
    job = CreateJobObjectW(IntPtr.Zero, IntPtr.Zero);
    var s = new Startup(); s.cb = Marshal.SizeOf(s); Info i;
    if (!CreateProcessW(exe, "\"" + exe + "\"", IntPtr.Zero, IntPtr.Zero, false, 4, IntPtr.Zero, dir, ref s, out i)) throw new Win32Exception();
    if (!AssignProcessToJobObject(job, i.process)) throw new Win32Exception();
    ResumeThread(i.thread); Pid = i.pid;
  }
  Accounting Read() { Accounting a; if (!QueryInformationJobObject(job, 1, out a, Marshal.SizeOf(typeof(Accounting)), IntPtr.Zero)) throw new Win32Exception(); return a; }
  public double CpuSeconds { get { var a = Read(); return (a.user + a.kernel) / 1e7; } }
  public uint Started { get { return Read().total; } }
  public int[] Pids() {
    int size = 8 + IntPtr.Size * 1024; IntPtr p = Marshal.AllocHGlobal(size);
    try {
      if (!QueryInformationJobObject(job, 3, p, size, IntPtr.Zero)) throw new Win32Exception();
      var ids = new int[Marshal.ReadInt32(p, 4)];
      for (int n = 0; n < ids.Length; n++) ids[n] = (int)Marshal.ReadIntPtr(p, 8 + n * IntPtr.Size);
      return ids;
    } finally { Marshal.FreeHGlobal(p); }
  }
  public void Kill() { TerminateJobObject(job, 1); }
}
'@
Add-Type -AssemblyName System.Windows.Forms, System.Drawing

function Save-Screen($file) {
  try {
    $b = [Windows.Forms.SystemInformation]::VirtualScreen
    $image = [Drawing.Bitmap]::new($b.Width, $b.Height)
    $g = [Drawing.Graphics]::FromImage($image)
    $g.CopyFromScreen($b.Location, [Drawing.Point]::Empty, $b.Size)
    $image.Save($file); $g.Dispose(); $image.Dispose()
  } catch { Write-Host "No screenshot: $_" }
}
function Get-PrivateMB($ids) {
  $sum = 0.0
  foreach ($p in Get-CimInstance Win32_PerfRawData_PerfProc_Process -Property IDProcess, WorkingSetPrivate) { if ($ids -contains [int]$p.IDProcess) { $sum += $p.WorkingSetPrivate } }
  $sum / 1MB
}
function Get-FolderMB($path) { [math]::Round((Get-ChildItem $path -Recurse -File -Force -ErrorAction SilentlyContinue | Measure-Object Length -Sum).Sum / 1MB, 1) }
$median = { param($v) $s = @($v | Sort-Object); if ($s.Count) { $s[[int][math]::Floor(($s.Count - 1) / 2)] } else { 0 } }

# One sample every 5 s. CPU is a share of one core.
function Measure-Phase($job, [int]$seconds, $name, $rows) {
  $first = $job.CpuSeconds; $watch = [Diagnostics.Stopwatch]::StartNew(); $cpu = $first; $at = 0.0
  while ($watch.Elapsed.TotalSeconds -lt $seconds) {
    Start-Sleep -Milliseconds 5000
    $now = $watch.Elapsed.TotalSeconds; $used = $job.CpuSeconds; $ids = $job.Pids()
    $rows.Add([pscustomobject]@{ phase = $name; second = [math]::Round($now); cpu = [math]::Round(($used - $cpu) / ($now - $at) * 100, 2); mb = [math]::Round((Get-PrivateMB $ids), 1); processes = $ids.Count })
    $cpu = $used; $at = $now
  }
  [pscustomobject]@{ seconds = $used - $first; percent = ($used - $first) / $now * 100 }
}

# CPU seconds so far by process kind. Only processes that still run, so it explains the total but doesn't replace it.
function Get-Split($job) {
  $ids = $job.Pids(); $split = @{}
  foreach ($p in Get-CimInstance Win32_Process -Property ProcessId, Name, CommandLine, UserModeTime, KernelModeTime) {
    if ($ids -notcontains [int]$p.ProcessId) { continue }
    $kind = $p.Name; if ($p.CommandLine -match '--type=([\w-]+)') { $kind += ' ' + $Matches[1] }
    $split[$kind] += ($p.UserModeTime + $p.KernelModeTime) / 1e7
  }
  $split
}

$results = @()
foreach ($app in $apps) {
  Write-Host "::group::$($app.name)"
  try {
    $installer = $app.file
    if ($app.url) {
      $installer = Join-Path $env:RUNNER_TEMP ([IO.Path]::GetFileName($app.url))
      curl.exe -sSLf --retry 3 -o $installer $app.url
      if ((Get-FileHash $installer).Hash -ne $app.sha) { throw 'The installer has a different hash' }
    }
    $before = @(Get-Process | Select-Object -ExpandProperty Id)
    if ($installer.EndsWith('.msi')) { $p = Start-Process msiexec "/i `"$installer`" /qn /norestart" -PassThru } else { $p = Start-Process $installer $app.args -PassThru }
    if (-not $p.WaitForExit(300000)) { throw 'The installer did not finish' }
    Start-Sleep 5
    $exe = $app.exe | Where-Object { Test-Path $_ } | Select-Object -First 1
    if (-not $exe) {
      Get-ChildItem $local, "$local\Programs", $env:ProgramFiles -Directory | Select-Object -ExpandProperty FullName | Out-Host
      throw 'The program was not found after installing'
    }
    Get-Process | Where-Object { $before -notcontains $_.Id -and $_.Path -and $_.Path.StartsWith((Split-Path $exe)) } | Stop-Process -Force
    node "$PSScriptRoot/logs.mjs" seed $HOME
    Start-Sleep 5
    $known = @(Get-Process | Select-Object -ExpandProperty Id)
    $rows = [Collections.Generic.List[object]]::new()
    $job = [AppJob]::new($exe, (Split-Path $exe))
    $imported = Measure-Phase $job $Import 'import' $rows
    Save-Screen (Join-Path $Out "$($app.name)-imported.png")
    $rested = Measure-Phase $job $Idle 'idle' $rows
    $from = Get-Split $job
    $writer = Start-Process node "$PSScriptRoot/logs.mjs live $HOME $Live" -PassThru -WindowStyle Hidden
    $worked = Measure-Phase $job $Live 'live' $rows
    $to = Get-Split $job
    Write-Host "While writing, % of one core: $(($to.Keys | Sort-Object | ForEach-Object { '{0} {1:N2}' -f $_, (($to[$_] - $from[$_]) / $Live * 100) }) -join ', ')"
    $writer.WaitForExit(20000) | Out-Null
    Save-Screen (Join-Path $Out "$($app.name)-live.png")
    $ids = $job.Pids()
    Write-Host "In the job: $((Get-Process -Id $ids -ErrorAction SilentlyContinue | Group-Object Name | ForEach-Object { "$($_.Name) x$($_.Count)" }) -join ', ')"
    Write-Host "Outside it: $((Get-Process | Where-Object { $known -notcontains $_.Id -and $ids -notcontains $_.Id } | Group-Object Name | ForEach-Object { "$($_.Name) x$($_.Count)" }) -join ', ')"
    $quiet = $rows | Where-Object { $_.phase -eq 'import' -and $_.cpu -gt 10 } | Select-Object -Last 1
    $results += [pscustomobject]@{
      app = $app.name; installerMB = [math]::Round((Get-Item $installer).Length / 1MB, 1); installedMB = Get-FolderMB (Split-Path $exe)
      importCpuSeconds = [math]::Round($imported.seconds, 1); busyUntilSecond = $quiet.second
      idleCpu = [math]::Round($rested.percent, 2); liveCpu = [math]::Round($worked.percent, 2)
      idleMB = & $median ($rows | Where-Object phase -eq 'idle' | ForEach-Object mb); liveMB = & $median ($rows | Where-Object phase -eq 'live' | ForEach-Object mb)
      peakMB = ($rows | Measure-Object mb -Maximum).Maximum; processes = $ids.Count; started = $job.Started
    }
    $results[-1] | Format-List | Out-Host
    $rows | Export-Csv (Join-Path $Out "$($app.name).csv") -NoTypeInformation
    $job.Kill(); Start-Sleep 3
    Get-Process | Where-Object { $_.Path -and $_.Path.StartsWith((Split-Path $exe)) } | Stop-Process -Force -ErrorAction SilentlyContinue
    if ($env:SHOW_CPU_LOG) {
      foreach ($d in $app.data | Where-Object { Test-Path $_ }) { Get-ChildItem $d -Recurse -Filter '*.log' -File | Select-String 'CPU \d+s total' | ForEach-Object { $_.Line } | Out-Host }
    }
    # Together with the screenshots, its own files show that the app read the logs.
    foreach ($d in $app.data | Where-Object { Test-Path $_ }) {
      Get-ChildItem $d -Recurse -File -Force -ErrorAction SilentlyContinue | Where-Object { $_.FullName -notmatch 'EBWebView|Cache|GPUCache|Local Storage' } | Sort-Object Length -Descending | Select-Object -First 12 | ForEach-Object { "{0,10:N0}  {1}" -f $_.Length, $_.FullName.Replace($HOME, '~') } | Out-Host
    }
    # Some apps import what other trackers stored, so the next one must not find it.
    $app.data | Where-Object { Test-Path $_ } | ForEach-Object { Remove-Item $_ -Recurse -Force -ErrorAction SilentlyContinue }
  } catch {
    Write-Host "::error::$($app.name): $_"
    if ($job) { $job.Kill() }
  }
  $job = $null
  Write-Host '::endgroup::'
}
$results | ConvertTo-Json -AsArray | Set-Content (Join-Path $Out 'results.json')
$cpuName = (Get-CimInstance Win32_Processor | Select-Object -First 1).Name
$table = @("$((Get-CimInstance Win32_OperatingSystem).Caption), $cpuName, $env:NUMBER_OF_PROCESSORS threads", '', '| App | Installer MB | Installed MB | First import, CPU s | Busy until s | Idle CPU % | Live CPU % | Idle MB | Live MB | Peak MB |', '|---|--:|--:|--:|--:|--:|--:|--:|--:|--:|')
$table += $results | ForEach-Object { "| $($_.app) | $($_.installerMB) | $($_.installedMB) | $($_.importCpuSeconds) | $($_.busyUntilSecond) | $($_.idleCpu) | $($_.liveCpu) | $($_.idleMB) | $($_.liveMB) | $($_.peakMB) |" }
$table | Out-Host
$table | Add-Content $env:GITHUB_STEP_SUMMARY
if ($results.Count -ne $apps.Count) { exit 1 }
