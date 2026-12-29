# Run on a disposable GitHub Windows VM only. These unsigned debug packages
# exercise the real NSIS hooks, bridge and WebView with a synthetic profile.
# The harness runs the installers. Desktop's Authenticode checks stay intact.
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
if (!$IsWindows -or $env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') {
  throw 'Use a disposable GitHub Windows runner'
}
Set-Location (Resolve-Path "$PSScriptRoot/../..")
$lab = (New-Item -ItemType Directory -Path (Join-Path $env:RUNNER_TEMP 'desktop-nsis')).FullName
$product = '6529 Desktop Qualification'
$id = 'io.6529.desktop.qualification'
$dest = Join-Path $lab 'Desktop Ω'
$exe = Join-Path $dest 'desktop-6529.exe'
$profileDir = Join-Path $env:APPDATA $id
$localDir = Join-Path $env:LOCALAPPDATA $id
$uninstallKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$product"
foreach ($path in $dest,$profileDir,$localDir,$uninstallKey) {
  if (Test-Path -LiteralPath $path) { throw 'Runner has a previous installation' }
}
$site = (New-Item -ItemType Directory -Path (Join-Path $lab 'site')).FullName
# Reuse the sample site that exercises the native bridge on macOS. Its
# Node process reports the browser's result by atomic file replacement.
python -I -X utf8 -c "from pathlib import Path; import runpy, sys; runpy.run_path('tests/macos/packaged.py')['sample_site'](Path(sys.argv[1]))" $site
if ($LASTEXITCODE) { throw 'Cannot prepare the sample site' }
node --check "$site/server.js"
if ($LASTEXITCODE) { throw 'Invalid sample site' }
$env:DESKTOP_AUTH_STORE = 'memory'
$env:DESKTOP_BACKEND_TARGET = 'test'
$env:DESKTOP_PACKAGING_WEB_DIR = $site
$env:DESKTOP_PACKAGING_MAX_REL_PATH = '64'
$env:DESKTOP_UPDATE_CHANNEL = 'test'
$env:DESKTOP_UPDATE_FEED_URL = 'http://127.0.0.1:1/releases.json'
# The toolchain can put Node and the checkout on different drives. Tauri
# resolves resource names relative to src-tauri and drops drive prefixes.
$node = 'target/qualification/node.exe'
$nodeHash = (Get-FileHash -LiteralPath "src-tauri/$node").Hash
$hashes = @{}
$buildDifferences = @()
$extractor = Join-Path $env:ProgramFiles '7-Zip/7z.exe'
if (!(Test-Path $extractor)) { throw '7-Zip is required to inspect each NSIS package' }
$target = (Resolve-Path 'src-tauri/target/debug').Path
foreach ($n in 1..4) {
  $version = "0.0.900-rehearsal.$n"
  $config = @{
    version = $version
    productName = $product
    identifier = $id
    bundle = @{
      active = $true
      resources = @{ $node = 'node/node.exe' }
      windows = @{
        webviewInstallMode = @{ type = 'downloadBootstrapper'; silent = $true }
        nsis = @{ installerHooks = (Resolve-Path "$PSScriptRoot/installer-hooks.nsh").Path.Replace('\','/') }
      }
    }
  }
  # Exercise the first installation without a Client, then upgrade to the reviewed pair.
  if ($n -gt 1) {
    foreach ($file in 'c6529.exe','client-signer.exe') {
      $config.bundle.resources["target/qualification/$file"] = "engine/$file"
    }
  }
  $json = Join-Path $lab 'tauri.qualification.json'
  $config | ConvertTo-Json -Depth 8 | Set-Content -Encoding utf8 $json
  node node_modules/@tauri-apps/cli/tauri.js build --debug --ci --bundles nsis --features rehearsal --config $json
  if ($LASTEXITCODE) { throw "Build $n failed" }
  $setup = @(Get-ChildItem "$target/bundle/nsis" -Filter "*_$($version)_*-setup.exe")
  if ($setup.Count -ne 1) { throw "Expected a single $version installer" }
  Copy-Item -LiteralPath $setup[0].FullName -Destination "$lab/$n.exe"
  # Compare the installation with the exact payload bundled by makensis.
  # Also record the executable Tauri left on the build machine.
  $built = (Get-FileHash -LiteralPath "$target/desktop-6529.exe").Hash
  $unpack = Join-Path $lab "payload-$n"
  & $extractor e "$lab/$n.exe" -r 'desktop-6529.exe' "-o$unpack" -aou -bd
  if ($LASTEXITCODE) { throw "Could not read installer $n" }
  if (@(Get-ChildItem $unpack -File).Count -ne 1) { throw 'Expected a single application in the installer' }
  $hashes[$n] = (Get-FileHash -LiteralPath "$unpack/desktop-6529.exe").Hash
  if (@($hashes.Values | Sort-Object -Unique).Count -ne $n) { throw 'A build reused a previous program' }
  Write-Host "Version $version build SHA256 $built, packaged SHA256 $($hashes[$n])"
  if ($built -ne $hashes[$n]) {
    # Allow only Tauri's documented NSIS marker. Every other byte must
    # still match, including the parts outside an Authenticode signature.
    $compare = @'
import pathlib, sys
a, b = (pathlib.Path(f).read_bytes() for f in sys.argv[1:])
before = b'__TAURI_BUNDLE_TYPE_VAR_UNK'
after = b'__TAURI_BUNDLE_TYPE_VAR_NSS'
if a.count(before) == 1 and a.replace(before, after) == b:
    print("Only Tauri's bundle marker changed from UNK to NSS")
else:
    diff = [i for i, (x, y) in enumerate(zip(a, b)) if x != y]
    print("Build and package lengths", len(a), len(b), "byte differences", len(diff), "offsets", diff[:8])
    sys.exit(1)
'@
    $compare | python -I - "$target/desktop-6529.exe" "$unpack/desktop-6529.exe"
    if ($LASTEXITCODE) { $buildDifferences += $version }
  }
}

function Invoke-Package([int]$n) {
  $arguments = if ($n -eq 1) { "/S /D=$dest" } else { '/S /UPDATE' }
  $setup = Start-Process -FilePath "$lab/$n.exe" -ArgumentList $arguments -WindowStyle Hidden -PassThru
  if (!$setup.WaitForExit(180000) -or $setup.ExitCode -ne 0) { throw "Installer $n failed" }
  $installed = (Get-FileHash -LiteralPath $exe).Hash
  Write-Host "Installed $n SHA256 $installed"
  if ($installed -ne $hashes[$n]) { throw "Program $n differs from its installer" }
  if (!(Test-Path $uninstallKey)) { throw 'Missing installed product record' }
  if ((Get-FileHash -LiteralPath "$dest/node/node.exe").Hash -ne $nodeHash) {
    throw 'Installer changed the Node runtime'
  }
  if ((Get-FileHash -LiteralPath "$dest/web/server.js").Hash -ne (Get-FileHash "$site/server.js").Hash) {
    throw 'The sample site did not survive installation'
  }
  if ($n -eq 1) {
    python -IB "$PSScriptRoot/probe.py" $dest
    if ($LASTEXITCODE) { throw 'Installed Node preflight failed' }
  } else {
    foreach ($file in 'c6529.exe','client-signer.exe') {
      $expected = (Get-FileHash -LiteralPath "src-tauri/target/qualification/$file").Hash
      if ((Get-FileHash -LiteralPath "$dest/engine/$file").Hash -cne $expected) {
        throw "Installed $file differs from the reviewed build"
      }
    }
    python -IB packaging/test_client_pair.py "$dest/engine"
    if ($LASTEXITCODE) { throw 'Installed Client check failed' }
  }
}
function Test-Launch([int]$n, [bool]$before, [bool]$after) {
  $version = "0.0.900-rehearsal.$n"
  $result = Join-Path $site 'result.json'
  foreach ($file in $result,"$result.steps") {
    if (Test-Path -LiteralPath $file) { Remove-Item -LiteralPath $file }
  }
  $start = [Diagnostics.Stopwatch]::StartNew()
  $log = Join-Path $localDir 'logs/web-server.log'
  $err = Join-Path $lab ([guid]::NewGuid().ToString() + '.stderr')
  $app = Start-Process -FilePath $exe -PassThru -RedirectStandardError $err -RedirectStandardOutput "$lab/out"
  while (!(Test-Path -LiteralPath $result)) {
    if ($app.HasExited -or $start.Elapsed.TotalSeconds -gt 90) {
      $trace = @($err,"$lab/out",$log,"$profileDir/logs/web-server.log")
      $patterns = 'startup: [a-z ]+\+\d+ ms|web server failed|web server exited before it was ready \(exit code: [0-9a-fx-]+\)|WebView2|bundled Node|panicked at|the main window did not open|fake web|READY4|MODULE_NOT_FOUND|EADDRINUSE|ENOENT|EACCES|EPERM|SyntaxError|ReferenceError|TypeError|ERR_[A-Z_]+|Cannot find module|Node\.js v[0-9.]+|server\.js:\d+'
      Get-Content $trace -ErrorAction SilentlyContinue | Select-String -Pattern $patterns -AllMatches |
        ForEach-Object { $_.Matches.Value } | Select-Object -Last 24
      if (Test-Path "$result.steps") { Write-Host "Browser progress $(Get-Content "$result.steps" -Raw)" }
      throw "$version did not render the sample site. Desktop exited: $($app.HasExited)"
    }
    Start-Sleep -Milliseconds 200
  }
  $report = Get-Content $result -Raw | ConvertFrom-Json -NoEnumerate
  $marker = if ($n -eq 1) { $null } else { 'synthetic' }
  $expected = @($version,'tauri','local','win32','x64','localcore6529',$true,$version,$marker,$before,$before,$after,$after)
  if ((ConvertTo-Json -InputObject $report[1] -Compress) -cne (ConvertTo-Json -InputObject $expected -Compress)) {
    if (Test-Path "$result.steps") { Write-Host "Browser progress $(Get-Content "$result.steps" -Raw)" }
    throw "Wrong profile, version or settings for $version"
  }
  $ready = 'startup: main page ready +'
  while (!(Test-Path $log) -or !(Select-String -Quiet -LiteralPath $log -SimpleMatch $ready)) {
    if ($app.HasExited -or $start.Elapsed.TotalSeconds -gt 90) {
      throw "Desktop did not confirm a healthy main page for $version"
    }
    Start-Sleep -Milliseconds 200
  }
  $child = Get-Process -Id $report[0]
  if ($child.Path -ne "$dest\node\node.exe") { throw 'Unexpected Node executable' }
  Write-Host "Rendered $version in $($start.ElapsedMilliseconds) ms. Automatic install changed from $before to $after"
  $app.Refresh()
  if (!$app.CloseMainWindow() -or !$app.WaitForExit(30000) -or $app.ExitCode -ne 0) {
    throw 'Desktop failed to exit normally'
  }
  # Confirm this process reported readiness even on a repeat launch.
  $app.WaitForExit()
  if (!(Select-String -Quiet -LiteralPath $err -SimpleMatch $ready)) {
    throw 'This launch did not report main page readiness'
  }
  $deadline = (Get-Date).AddSeconds(15)
  do {
    $left = @(Get-CimInstance Win32_Process | Where-Object {
      $_.ExecutablePath -like "$dest\*" -or $_.CommandLine -like "*$localDir*"
    })
    if (!$left.Count) { return }
    Start-Sleep -Milliseconds 250
  } while ((Get-Date) -lt $deadline)
  throw 'Application processes survived exit'
}

Invoke-Package 1
$env:DESKTOP_REHEARSAL_SETTINGS = '0.0.900-rehearsal.1'
try { Test-Launch 1 $true $false }
finally { Remove-Item Env:\DESKTOP_REHEARSAL_SETTINGS }
Invoke-Package 2
Test-Launch 2 $false $false
Invoke-Package 3
$env:DESKTOP_REHEARSAL_FAIL_START = '0.0.900-rehearsal.3'
$failed = Start-Process -FilePath $exe -WindowStyle Hidden -PassThru
if (!$failed.WaitForExit(30000) -or $failed.ExitCode -ne 3) { throw 'Expected the broken release to exit with code 3' }
Remove-Item Env:\DESKTOP_REHEARSAL_FAIL_START
Invoke-Package 2
Test-Launch 2 $false $false
Invoke-Package 4
Test-Launch 4 $false $true
Test-Launch 4 $true $true
$stage = Join-Path $localDir 'update/download'
New-Item -ItemType Directory -Force $stage | Out-Null
Set-Content (Join-Path $stage 'partial.part') 'synthetic'
$remove = Start-Process -FilePath "$dest/uninstall.exe" -ArgumentList '/S' -WindowStyle Hidden -PassThru
if (!$remove.WaitForExit(180000) -or $remove.ExitCode -ne 0) { throw 'Uninstaller failed' }
$deadline = (Get-Date).AddSeconds(90)
while ((Get-Date) -lt $deadline -and ((Test-Path $exe) -or (Test-Path $uninstallKey) -or (Test-Path $stage))) {
  Start-Sleep -Milliseconds 250
}
if ((Test-Path $exe) -or (Test-Path $uninstallKey) -or (Test-Path $stage)) { throw 'Uninstall left staging or the application' }
if ($buildDifferences.Count) { throw "Unexpected difference between build and package for $buildDifferences" }
Write-Host 'Manual NSIS replacement and recovery passed with the reviewed Client. The installers were unsigned.'
