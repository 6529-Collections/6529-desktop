# Called by makensis through !uninstfinalize (packaging/windows/installer-hooks.nsh)
# with the path of the uninstaller it has just built, before it stores that
# uninstaller in the installer. Windows PowerShell 5.1; no network, no prompts.
#
#   capture <uninstaller>  copy it to $env:DESKTOP_UNINSTALLER_DIR\uninstall.exe
#                          (build-windows.sh --signing-inputs: it goes to the
#                          signing run with the app's programs)
#   swap <uninstaller>     the uninstaller must be byte for byte the one that
#                          was captured and signed ($env:DESKTOP_UNINSTALLER_UNSIGNED_SHA256);
#                          then the signed copy ($env:DESKTOP_UNINSTALLER_SIGNED)
#                          takes its place, and makensis stores the signed one
#                          (build-windows.sh --from-signed)
#
# Exit code 0 or 1; makensis stops the build on anything but 0.
#
# .NET only, no cmdlets from modules: on a GitHub runner the release workflow
# runs in PowerShell 7, and Windows PowerShell started from it inherits
# PowerShell 7's PSModulePath, so module cmdlets such as Get-FileHash are
# not found (seen in release-windows.yml run 44971800826).
param(
  [Parameter(Mandatory = $true, Position = 0)][ValidateSet("capture", "swap")][string]$Mode,
  [Parameter(Mandatory = $true, Position = 1)][string]$Uninstaller
)
$ErrorActionPreference = "Stop"
function Sha256([string]$Path) {
  $h = [System.Security.Cryptography.SHA256]::Create()
  $f = [System.IO.File]::OpenRead($Path)
  try { return ([System.BitConverter]::ToString($h.ComputeHash($f)) -replace "-", "").ToLowerInvariant() }
  finally { $f.Dispose(); $h.Dispose() }
}
try {
  if (-not [System.IO.File]::Exists($Uninstaller)) { throw "no uninstaller at $Uninstaller" }
  $sha = Sha256 $Uninstaller
  if ($Mode -eq "capture") {
    $dir = $env:DESKTOP_UNINSTALLER_DIR
    if ([string]::IsNullOrEmpty($dir)) { throw "DESKTOP_UNINSTALLER_DIR is not set" }
    [void][System.IO.Directory]::CreateDirectory($dir)
    [System.IO.File]::Copy($Uninstaller, [System.IO.Path]::Combine($dir, "uninstall.exe"), $true)
    [Console]::Out.WriteLine("uninstaller captured for signing: SHA-256 $sha")
  } else {
    $want = "$env:DESKTOP_UNINSTALLER_UNSIGNED_SHA256".ToLowerInvariant()
    $signed = $env:DESKTOP_UNINSTALLER_SIGNED
    if ($want -notmatch '^[0-9a-f]{64}$') { throw "DESKTOP_UNINSTALLER_UNSIGNED_SHA256 is not a SHA-256" }
    if ([string]::IsNullOrEmpty($signed) -or -not [System.IO.File]::Exists($signed)) { throw "DESKTOP_UNINSTALLER_SIGNED is not a file" }
    if ($sha -ne $want) { throw "this build's uninstaller (SHA-256 $sha) is not the one that was signed ($want): the installer script changed since the signing inputs were made" }
    [System.IO.File]::Copy($signed, $Uninstaller, $true)
    $now = Sha256 $Uninstaller
    [Console]::Out.WriteLine("uninstaller replaced by its signed copy: SHA-256 $now")
  }
  exit 0
} catch {
  [Console]::Error.WriteLine("uninstaller-finalize: $($_.Exception.Message)")
  exit 1
}
