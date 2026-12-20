# PowerShell twin of build-web.sh. 6529-core's own `6529` wrapper is a bash
# script, so this runs build-web.sh through Git Bash with the same arguments.
#
# Usage: pwsh web/build-web.ps1 [--core-src DIR] [--out DIR] [--skip-install]

$ErrorActionPreference = "Stop"

$bash = $env:GIT_BASH
if (-not $bash) {
  foreach ($candidate in @(
      "C:\Program Files\Git\bin\bash.exe",
      "C:\Program Files\Git\usr\bin\bash.exe")) {
    if (Test-Path $candidate) { $bash = $candidate; break }
  }
}
if (-not $bash) {
  throw "Git Bash was not found. Set GIT_BASH to bash.exe."
}

$script = Join-Path $PSScriptRoot "build-web.sh"
& $bash $script @args
exit $LASTEXITCODE
