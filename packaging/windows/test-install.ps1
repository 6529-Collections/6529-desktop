<#
Installs a 6529 Desktop test build into a scratch folder, starts it twice (cold, warm)
with no DESKTOP_* variables, checks over the WebView2 DevTools port that the real home
page renders and window.api.getEngineStatus() reports the engine, closes it, uninstalls
it and checks that nothing is left (files, uninstall entry, shortcut, HKCU link scheme,
credential entries, processes, the automatic update's staging folder). Data folders and
the scheme key that existed before the test are reported, never deleted.

With -ExpectedVersion (release verification of a signed installer) it also checks that
the installed app and its uninstaller are Authenticode-signed by 6529 Collection LLC,
and that the app reports the expected version, production identity, in-app updates and
an update state for that version (wait-content.mjs).

  powershell -ExecutionPolicy Bypass -File packaging\windows\test-install.ps1 `
    -Installer <setup.exe> -InstallDir <scratch folder> [-Port 9355]

Dev identity only (io.6529.desktop.dev, localcore6529, "6529 Desktop Dev").
#>
param(
  [Parameter(Mandatory = $true)][string]$Installer,
  [Parameter(Mandatory = $true)][string]$InstallDir,
  [int]$Port = 9355,
  [string]$Product = "6529 Desktop Dev",
  [string]$Identifier = "io.6529.desktop.dev",
  [string]$Scheme = "localcore6529",
  [string]$ExpectedVersion = ""
)
$ErrorActionPreference = "Stop"
# Long form of the folder (no 8.3 names such as ADMINI~1): the uninstaller only removes
# shortcuts and the scheme key that point at exactly $INSTDIR, and the app registers the
# scheme with its long path.
$parent = Split-Path -Parent $InstallDir
New-Item -ItemType Directory -Force $parent | Out-Null
$sb = New-Object System.Text.StringBuilder 1024
Add-Type -Namespace Native -Name Path -MemberDefinition '[DllImport("kernel32.dll", CharSet = CharSet.Unicode)] public static extern uint GetLongPathName(string s, System.Text.StringBuilder l, uint n);'
[void][Native.Path]::GetLongPathName($parent, $sb, 1024)
$InstallDir = Join-Path $sb.ToString() (Split-Path -Leaf $InstallDir)
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$waiter = Join-Path $here "wait-content.mjs"
$exe = Join-Path $InstallDir "desktop-6529.exe"   # the bundler keeps the Cargo binary name
$uninstallKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$Product"
$schemeKey = "HKCU:\Software\Classes\$Scheme"
$roaming = Join-Path $env:APPDATA $Identifier
$local = Join-Path $env:LOCALAPPDATA $Identifier
# The automatic update's downloads (the update and the way back); the uninstaller
# removes it (installer-hooks.nsh NSIS_HOOK_POSTUNINSTALL), app data or not.
$staging = Join-Path $local "update"
$shortcut = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\$Product.lnk"
$desktopLink = Join-Path ([Environment]::GetFolderPath("Desktop")) "$Product.lnk"

Add-Type @"
using System; using System.Runtime.InteropServices; using System.Text;
public static class Win {
  delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc f, IntPtr l);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassName(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
  [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
  // WM_CLOSE to the visible app windows of a process (not the single-instance helper).
  public static int CloseApp(uint pid) {
    int n = 0;
    EnumWindows((h, l) => {
      uint p; GetWindowThreadProcessId(h, out p);
      if (p != pid || !IsWindowVisible(h)) return true;
      var sb = new StringBuilder(256); GetClassName(h, sb, 256);
      if (sb.ToString() == "Tauri Window") { PostMessage(h, 0x0010, IntPtr.Zero, IntPtr.Zero); n++; }
      return true;
    }, IntPtr.Zero);
    return n;
  }
}
"@

function Our-Processes {
  Get-CimInstance Win32_Process | Where-Object {
    ($_.ExecutablePath -and $_.ExecutablePath.StartsWith($InstallDir, [StringComparison]::OrdinalIgnoreCase)) -or
    # an update installer started from the staging folder (install at quit)
    ($_.ExecutablePath -and $_.ExecutablePath.StartsWith($staging, [StringComparison]::OrdinalIgnoreCase)) -or
    ($_.CommandLine -and $_.CommandLine.Contains($Identifier) -and $_.Name -eq "msedgewebview2.exe")
  }
}
function Cred-Entries {
  (cmdkey /list) | Where-Object { $_ -match "io\.6529\.desktop" } | ForEach-Object { $_.Trim() }
}
function State {
  [ordered]@{
    installDir   = Test-Path $InstallDir
    uninstallKey = Test-Path $uninstallKey
    startMenu    = Test-Path $shortcut
    desktopLink  = Test-Path $desktopLink
    schemeKey    = Test-Path $schemeKey
    roamingData  = Test-Path $roaming
    localData    = Test-Path $local
    credentials  = @(Cred-Entries).Count
    processes    = @(Our-Processes).Count
  }
}

# Another dev build of the same identifier would take our launch over (single instance).
# Another dev build of the same identifier would take our launch over (single
# instance), so wait until none runs outside our folder (never stop it).
function Wait-NoOtherInstance {
  $deadline = (Get-Date).AddMinutes(15)
  while ($true) {
    $others = Get-CimInstance Win32_Process | Where-Object {
      $_.Name -eq "desktop-6529.exe" -and -not ($_.ExecutablePath -and $_.ExecutablePath.StartsWith($InstallDir, [StringComparison]::OrdinalIgnoreCase))
    }
    if (-not $others) { return }
    if ((Get-Date) -gt $deadline) { throw "another 6529 Desktop dev build keeps running (pid $($others.ProcessId -join ','))" }
    Start-Sleep -Seconds 2
  }
}
Wait-NoOtherInstance
if (Test-Path $InstallDir) { throw "$InstallDir already exists" }
foreach ($name in [Environment]::GetEnvironmentVariables().Keys) {
  if ($name -like "DESKTOP_*") { [Environment]::SetEnvironmentVariable($name, $null, "Process") }
}
$before = State
if ($ExpectedVersion -and ($before.installDir -or $before.uninstallKey -or $before.startMenu -or $before.desktopLink -or $before.roamingData -or $before.localData -or $before.schemeKey -or $before.credentials)) {
  throw 'Release verification requires a clean app profile; existing state was left intact'
}
"before:     " + ($before | ConvertTo-Json -Compress)

$installerMb = [math]::Round((Get-Item $Installer).Length / 1MB, 1)
$t = [Diagnostics.Stopwatch]::StartNew()
Start-Process -FilePath $Installer -ArgumentList "/S /D=$InstallDir" -Wait
$installS = [math]::Round($t.Elapsed.TotalSeconds, 1)
if (-not (Test-Path $exe)) { throw "install failed: $exe missing" }
$files = Get-ChildItem $InstallDir -Recurse -File -Force
$installedMb = [math]::Round(($files | Measure-Object Length -Sum).Sum / 1MB, 1)
$longest = ($files | ForEach-Object { $_.FullName.Length } | Measure-Object -Maximum).Maximum
"installed:  installer $installerMb MB, $installS s, $installedMb MB in $($files.Count) files, longest path $longest chars"
"after install: " + ((State) | ConvertTo-Json -Compress)
if ($ExpectedVersion) {
  # The signed uninstaller flow (docs/release-checklist.md, section 3): the
  # installer must have stored the signed copy, not makensis' unsigned one.
  foreach ($file in @($exe, (Join-Path $InstallDir "uninstall.exe"))) {
    $signature = Get-AuthenticodeSignature $file
    if ($signature.Status -ne "Valid" -or $signature.SignerCertificate.Subject -notmatch '(^|, )O="?6529 Collection LLC"?(,|$)') {
      throw "Not signed by 6529 Collection LLC: $file ($($signature.Status), $($signature.SignerCertificate.Subject))"
    }
  }
  "signatures: app and uninstaller Valid, 6529 Collection LLC"
}

$env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = "--remote-debugging-port=$Port"
$runs = @()
foreach ($run in @("cold", "warm")) {
  Wait-NoOtherInstance
  $start = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
  $p = Start-Process -FilePath $exe -PassThru
  $json = & node $waiter $Port $start 180 $ExpectedVersion
  if ($LASTEXITCODE -ne 0) { throw "${run}: renderer or engine readiness check failed: $json" }
  "${run}:       $json"
  $runs += $json
  Start-Sleep -Seconds 2
  "processes while running: " + ((Our-Processes | ForEach-Object { $_.Name }) -join ", ")
  [void][Win]::CloseApp([uint32]$p.Id)
  $deadline = (Get-Date).AddSeconds(20)
  while ((Get-Date) -lt $deadline -and @(Our-Processes).Count -gt 0) { Start-Sleep -Milliseconds 250 }
  "after close: " + (@(Our-Processes).Count) + " processes left"
  if (@(Our-Processes).Count -gt 0) { throw "${run}: app processes remained after close" }
}
Remove-Item Env:\WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS
# Stand in for downloaded update installers, so the uninstall check below proves
# the uninstaller removes the staging folder. Only in a data folder this test made.
if (-not $before.localData) {
  New-Item -ItemType Directory -Force (Join-Path $staging "download") | Out-Null
  Set-Content (Join-Path $staging "download\smoke-test.part") "test-install.ps1"
}
"scheme key after run: " + $(if (Test-Path $schemeKey) { (Get-ItemProperty "$schemeKey\shell\open\command").'(default)' } else { "absent" })

$t = [Diagnostics.Stopwatch]::StartNew()
Start-Process -FilePath (Join-Path $InstallDir "uninstall.exe") -ArgumentList "/S" -Wait
# The NSIS uninstaller re-launches itself from %TEMP%; wait for it to finish.
$deadline = (Get-Date).AddSeconds(180)
while ((Get-Date) -lt $deadline -and ((Test-Path $exe) -or (Test-Path $uninstallKey))) { Start-Sleep -Milliseconds 250 }
$uninstallS = [math]::Round($t.Elapsed.TotalSeconds, 1)
"uninstalled in $uninstallS s"
$after = State
"after uninstall: " + ($after | ConvertTo-Json -Compress)
$stagingLeft = Test-Path $staging
"update staging after uninstall: " + $(if ($stagingLeft) { "present" } else { "absent" })

# Clean what this test created and the uninstaller keeps by design (app data is only
# removed when the user ticks "delete app data"); never touch what existed before.
if (-not $before.roamingData -and (Test-Path $roaming)) { Remove-Item -Recurse -Force $roaming; "removed $roaming (created by this test)" }
if (-not $before.localData -and (Test-Path $local)) { Remove-Item -Recurse -Force $local; "removed $local (created by this test)" }
if (-not $before.schemeKey -and (Test-Path $schemeKey)) { Remove-Item -Recurse -Force $schemeKey; "removed $schemeKey (created by this test)" }
if ((Test-Path $InstallDir) -and @(Get-ChildItem $InstallDir -Recurse -Force).Count -eq 0) { Remove-Item -Force $InstallDir }
$final = State
"final:      " + ($final | ConvertTo-Json -Compress)
foreach ($field in @('installDir', 'uninstallKey', 'startMenu', 'desktopLink', 'processes')) {
  if ($final[$field]) { throw "Uninstall left $field behind" }
}
foreach ($field in @('roamingData', 'localData', 'schemeKey')) {
  if (-not $before[$field] -and $final[$field]) { throw "Test cleanup left $field behind" }
}
if ($final.credentials -ne $before.credentials) { throw 'Test changed the credential entry count' }
if ($stagingLeft) { throw "Uninstall left the update staging folder behind: $staging" }
