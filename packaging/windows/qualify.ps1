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
# Show the result only after both native calls succeed. The existing waiter
# also independently reads the native version from the running WebView.
$probe = @'
(async () => {
  const app = await window.api.getInfo();
  const before = await window.updater.getState();
  const marker = await window.store.get('upgrade-fixture');
  if (app.app_version === '0.0.900-rehearsal.1') {
    await window.store.set('upgrade-fixture', 'synthetic');
    await window.updater.setSettings({check: false, auto: false});
  } else if (app.app_version === '0.0.900-rehearsal.4') {
    await window.updater.setSettings({check: true, auto: true});
  }
  const after = await window.updater.getState();
  document.title = JSON.stringify([before.running, before.check, before.auto,
    marker ?? null, after.check, after.auto]);
})().catch(() => { document.title = 'Native probe failed'; });
'@
$fixture = Get-Content -Raw dev/fake-web/server.js
if (!$fixture.Contains('<title>Fake web</title>') -or !$fixture.Contains('</script>')) {
  throw 'The sample site changed'
}
$fixture.Replace('<title>Fake web</title>','<title></title>').Replace('</script>', "$probe</script>") |
  Set-Content -Encoding utf8 (Join-Path $site 'server.js')
$env:DESKTOP_PACKAGING_WEB_DIR = $site
$env:DESKTOP_PACKAGING_MAX_REL_PATH = '64'
$env:DESKTOP_UPDATE_CHANNEL = 'test'
$env:DESKTOP_UPDATE_FEED_URL = 'http://127.0.0.1:1/releases.json'
# The toolchain can put Node and the checkout on different drives. Tauri
# resolves resource names relative to src-tauri and drops drive prefixes.
$node = 'target/qualification/node.exe'
New-Item -ItemType Directory -Path 'src-tauri/target/qualification' | Out-Null
Copy-Item -LiteralPath (Get-Command node.exe).Source -Destination "src-tauri/$node"
$env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = '--remote-debugging-port=9355'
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
        webviewInstallMode = @{ type = 'skip' }
        nsis = @{ installerHooks = (Resolve-Path "$PSScriptRoot/installer-hooks.nsh").Path.Replace('\','/') }
      }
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
  if ($built -ne $hashes[$n]) { $buildDifferences += $version }
}

function Invoke-Package([int]$n) {
  $arguments = if ($n -eq 1) { "/S /D=$dest" } else { '/S /UPDATE' }
  $setup = Start-Process -FilePath "$lab/$n.exe" -ArgumentList $arguments -WindowStyle Hidden -PassThru
  if (!$setup.WaitForExit(180000) -or $setup.ExitCode -ne 0) { throw "Installer $n failed" }
  $installed = (Get-FileHash -LiteralPath $exe).Hash
  Write-Host "Installed $n SHA256 $installed"
  if ($installed -ne $hashes[$n]) { throw "Program $n differs from its installer" }
  if (!(Test-Path $uninstallKey)) { throw 'Missing installed product record' }
  if ((Get-FileHash -LiteralPath "$dest/web/server.js").Hash -ne (Get-FileHash "$site/server.js").Hash) {
    throw 'The sample site did not survive installation'
  }
}
function Test-Launch([int]$n, [bool]$before, [bool]$after) {
  $version = "0.0.900-rehearsal.$n"
  $start = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
  $app = Start-Process -FilePath $exe -PassThru
  $line = & node "$PSScriptRoot/wait-content.mjs" 9355 $start 120
  if ($LASTEXITCODE) { throw "$version did not render the sample site. Last state $line" }
  $state = $line | ConvertFrom-Json
  $marker = if ($n -eq 1) { $null } else { 'synthetic' }
  $expected = ConvertTo-Json -InputObject @($version,$before,$before,$marker,$after,$after) -Compress
  if ($state.app.app_version -cne $version -or $state.app.environment -cne 'local' -or
      $state.app.supportsInAppUpdates -ne $true -or $state.app.scheme -cne 'localcore6529' -or
      $state.title -cne $expected) { throw "Wrong profile, switches or version: $line" }
  Write-Host "Rendered $version in $($state.contentMs) ms. State $($state.title)"
  $app.Refresh()
  if (!$app.CloseMainWindow() -or !$app.WaitForExit(30000) -or $app.ExitCode -ne 0) {
    throw 'Desktop failed to exit normally'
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
Test-Launch 1 $true $false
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
Write-Host 'Manual NSIS replacement and recovery passed. Automatic signed installation and Core were not exercised.'
