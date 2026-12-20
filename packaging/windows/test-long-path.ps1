<#
Checks the installer's install-folder length limit (installer-hooks.nsh) with silent
installs into a scratch folder:

1. A folder one character over the limit: the installer must exit with code 2, copy
   nothing, create no uninstall entry and leave no install folder behind.
2. A folder exactly at the limit: the install must succeed, and the longest installed path
   must be at most 240 characters. It is then uninstalled silently and must be gone.

  powershell -ExecutionPolicy Bypass -File packaging\windows\test-long-path.ps1 `
    -Installer <setup.exe> -ScratchRoot <empty scratch folder> -MaxInstallDir <n>

<n> is the limit the build printed ("longest installed path: <rel> characters"):
239 - <rel>. The scratch root must be short enough to build both folders under it.
Dev identity only. An existing dev install elsewhere is left alone (its uninstall entry is
compared before and after).
#>
param(
  [Parameter(Mandatory = $true)][string]$Installer,
  [Parameter(Mandatory = $true)][string]$ScratchRoot,
  [Parameter(Mandatory = $true)][int]$MaxInstallDir,
  [string]$Product = "6529 Desktop Dev"
)
$ErrorActionPreference = "Stop"
$failures = 0
function Check([bool]$ok, [string]$what) {
  if ($ok) { Write-Output "PASS $what" } else { Write-Output "FAIL $what"; $script:failures++ }
}
$uninstallKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$Product"
function UninstallEntry { (Get-ItemProperty -Path $uninstallKey -ErrorAction SilentlyContinue).InstallLocation }

New-Item -ItemType Directory -Force $ScratchRoot | Out-Null
$root = (Resolve-Path $ScratchRoot).Path.TrimEnd('\')
# A folder path of exactly $len characters under the scratch root.
function DeepFolder([int]$len, [string]$tag) {
  $p = Join-Path $root $tag
  $i = 0
  while ($p.Length + 2 -le $len) { $i++; $p = Join-Path $p ("d{0}" -f ($i % 10)) }
  if ($p.Length -lt $len) { $p = $p + ("x" * ($len - $p.Length)) }
  if ($p.Length -ne $len) { throw "could not build a $len-character path (got $($p.Length))" }
  $p
}
$entryBefore = UninstallEntry

# 1. Too long.
$tooLong = DeepFolder ($MaxInstallDir + 1) "over"
New-Item -ItemType Directory -Force (Split-Path -Parent $tooLong) | Out-Null
Write-Output "install into $($tooLong.Length) characters (limit $MaxInstallDir)"
$p = Start-Process -FilePath $Installer -ArgumentList "/S", "/D=$tooLong" -Wait -PassThru
Check ($p.ExitCode -eq 2) "over the limit: exit code 2 (got $($p.ExitCode))"
Check (-not (Test-Path -LiteralPath $tooLong)) "over the limit: no install folder left"
Check ((UninstallEntry) -eq $entryBefore) "over the limit: uninstall entry unchanged"

# 2. Exactly at the limit.
$atLimit = DeepFolder $MaxInstallDir "at"
New-Item -ItemType Directory -Force (Split-Path -Parent $atLimit) | Out-Null
Write-Output "install into $($atLimit.Length) characters"
$p = Start-Process -FilePath $Installer -ArgumentList "/S", "/D=$atLimit" -Wait -PassThru
Check ($p.ExitCode -eq 0) "at the limit: exit code 0 (got $($p.ExitCode))"
Check (Test-Path -LiteralPath (Join-Path $atLimit "desktop-6529.exe")) "at the limit: app installed"
Check (Test-Path -LiteralPath (Join-Path $atLimit "web\server.js")) "at the limit: web bundle installed"
$longest = (cmd /c dir /s /b "$atLimit" | Measure-Object -Property Length -Maximum).Maximum
$count = (cmd /c dir /s /b /a-d "$atLimit" | Measure-Object).Count
Write-Output "installed: $count files, longest path $longest characters"
Check ($longest -le 240) "at the limit: longest installed path <= 240"
$uninstaller = Join-Path $atLimit "uninstall.exe"
if (Test-Path -LiteralPath $uninstaller) {
  $p = Start-Process -FilePath $uninstaller -ArgumentList "/S" -Wait -PassThru
  # The NSIS uninstaller copies itself to %TEMP% and returns at once; wait for the folder.
  for ($i = 0; $i -lt 120 -and (Test-Path -LiteralPath $atLimit); $i++) { Start-Sleep -Milliseconds 500 }
  Check (-not (Test-Path -LiteralPath $atLimit)) "at the limit: uninstall removed the folder"
}
if ($null -eq $entryBefore) {
  Check ($null -eq (UninstallEntry)) "no uninstall entry left"
}

Write-Output ("{0}" -f $(if ($failures -eq 0) { "ALL PASS" } else { "$failures FAILED" }))
exit $failures
