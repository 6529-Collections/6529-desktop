<# Private runner build, assembly and verification; never publishes a release.
   Source and web bundle are pinned; the unchanged engine is reused from the
   verified signed rc.2 installer. All context and outputs remain private. #>
param(
  [ValidateSet('Inputs', 'Assemble', 'Verify')][string]$Phase = 'Inputs',
  [string]$SourceCommit = $env:GITHUB_SHA,
  [string]$AssetDirectory
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$Repo = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
# A separate release workflow pins the public source commit explicitly.
if ($SourceCommit -cnotmatch '^[0-9a-f]{40}$' -or (git -C $Repo rev-parse HEAD) -cne $SourceCommit) {
  throw 'The release source does not match the checkout'
}
$Work = Join-Path $Repo 'target/release-work'
$Out = Join-Path $Repo 'target/release-output'
$Downloads = Join-Path $Work 'downloads'
# Read the same reviewed inputs as the other release jobs. Reject missing
# or duplicate keys before using any transferred file.
function Read-Pin([string]$Path, [string]$Name) {
  $lines = @(Get-Content (Join-Path $Repo $Path) | Where-Object { $_.StartsWith("$Name=") })
  if ($lines.Count -ne 1) { throw "Expected one $Name in $Path" }
  return $lines[0].Substring($Name.Length + 1)
}
$Version = (Get-Content (Join-Path $Repo 'src-tauri/tauri.conf.json') -Raw | ConvertFrom-Json).version
if ($Version -isnot [string] -or $Version -cnotmatch '\A[0-9]+\.[0-9]+\.[0-9]+(?:-rc\.[0-9]+)?\z') { throw 'Invalid Desktop version' }
$Source = Get-Content (Join-Path $Repo 'web/SOURCE.json') -Raw | ConvertFrom-Json
$WebsiteCommit = $Source.website_commit
if ($WebsiteCommit -isnot [string] -or $WebsiteCommit -cnotmatch '\A[0-9a-f]{40}\z' -or $Source.website_repository -cne '6529-Collections/6529seize-frontend') { throw 'Invalid website pin' }
$InputsPin = 'packaging/linux/release-inputs.pin'
$WebHash = Read-Pin $InputsPin 'web_zip_sha256'
if ($WebHash -cnotmatch '\A[0-9a-f]{64}\z' -or $WebHash -eq ('0' * 64)) { throw 'Pin the web zip checksum before Windows packaging' }
$EngineCommit = Read-Pin 'engine/ENGINE.pin' 'commit'
$EngineVersion = Read-Pin 'engine/ENGINE.pin' 'version'
# These two signed binaries only attest to this exact engine. Changing
# ENGINE.pin requires a corresponding verified source of Windows binaries.
if ($EngineCommit -cne '4d2198cd53d01354c675010de4610d49d34142b1' -or $EngineVersion -cne '0.1.0' -or (Read-Pin $InputsPin 'engine_commit') -cne $EngineCommit) { throw 'Signed Windows engine baseline does not match the engine pins' }
if ($env:GITHUB_OUTPUT) { "version=$Version" | Add-Content -LiteralPath $env:GITHUB_OUTPUT }
function Assert-ReleaseFacts($Facts, $Web) {
  if ($Facts.node.version -cne ('v' + (Read-Pin 'packaging/node.pin' 'version')) -or
      $Facts.version -cne $Version -or $Facts.desktop_dirty -isnot [bool] -or $Facts.desktop_dirty -or
      $Facts.desktop_commit -cne $SourceCommit -or $Facts.identity -cne 'production' -or $Facts.update_channel -cne 'stable' -or
      $Facts.engine.commit -cne $EngineCommit -or $Facts.engine.version -cne $EngineVersion -or $Web.source.website_commit -cne $WebsiteCommit) {
    throw 'Build provenance differs from the Windows release checkout'
  }
}
$SevenZip = 'C:/Program Files/7-Zip/7z.exe'
$Bash = 'C:/Program Files/Git/bin/bash.exe'
New-Item -ItemType Directory -Force $Downloads, $Out | Out-Null
function Check-Exit([string]$What) { if ($LASTEXITCODE -ne 0) { throw "$What failed ($LASTEXITCODE)" } }
if ([string]::IsNullOrWhiteSpace($env:GITHUB_EVENT_PATH) -or -not (Test-Path $env:GITHUB_EVENT_PATH -PathType Leaf)) { throw 'Run this helper through workflow_dispatch with a transfers input' }
try {
  $dispatch = Get-Content $env:GITHUB_EVENT_PATH -Raw | ConvertFrom-Json
  if ([string]::IsNullOrWhiteSpace($dispatch.inputs.transfers)) { throw 'missing input' }
  $Transfers = ConvertFrom-Json -AsHashtable $dispatch.inputs.transfers
} catch { throw 'The dispatch transfers input must be a nonempty JSON object' }
if ($Transfers -isnot [System.Collections.IDictionary] -or $Transfers.Count -eq 0) { throw 'The dispatch transfers input must be a nonempty JSON object' }
foreach ($entry in $Transfers.Values) {
  if ($AssetDirectory) {
    if ($entry -isnot [System.Collections.IDictionary] -or $entry.sha256 -cnotmatch '^[0-9a-f]{64}$' -or $entry.Contains('url')) {
      throw 'Local artifacts require a SHA-256 and no URL'
    }
    continue
  }
  $uri = $null
  if ($entry -isnot [System.Collections.IDictionary] -or $entry.url -isnot [string] -or $entry.sha256 -cnotmatch '^[0-9a-f]{64}$' -or -not [Uri]::TryCreate($entry.url, [UriKind]::Absolute, [ref]$uri)) { throw 'Each transfer needs an HTTPS URL and SHA-256' }
  if ($uri.Scheme -ne 'https' -or $uri.Host -ne 'release-assets.githubusercontent.com') { throw 'Unexpected transfer host' }
  Write-Output "::add-mask::$($entry.url)"
}
function Get-Asset([string]$Name) {
  if (-not $Transfers.ContainsKey($Name)) { throw "Missing transfer: $Name" }
  $entry = $Transfers[$Name]
  if ($AssetDirectory) {
    # Names come from the pinned inputs and version, never from the dispatch.
    $source = Join-Path $AssetDirectory $Name
    $destination = Join-Path $Downloads $Name
    Copy-Item -LiteralPath $source -Destination $destination
    if ((Get-FileHash -LiteralPath $destination -Algorithm SHA256).Hash.ToLowerInvariant() -cne $entry.sha256) {
      throw "Artifact checksum mismatch: $Name"
    }
    return $destination
  }
  $uri = [Uri]$entry.url
  if ($uri.Scheme -ne 'https' -or $uri.Host -ne 'release-assets.githubusercontent.com' -or $entry.sha256 -cnotmatch '^[0-9a-f]{64}$') { throw 'Invalid input transfer' }
  $destination = Join-Path $Downloads $Name
  Invoke-WebRequest $uri -MaximumRedirection 0 -OutFile $destination
  if ((Get-FileHash $destination -Algorithm SHA256).Hash.ToLowerInvariant() -ne $entry.sha256) { throw "Transfer checksum mismatch: $Name" }
  return $destination
}
function Expand-Zip([string]$Archive, [string]$Destination) {
  & $SevenZip x $Archive "-o$Destination" -y -bso0
  Check-Exit 'extract archive'
}
function Make-Zip([string]$Directory, [string]$Archive) {
  Push-Location $Directory
  try { & $SevenZip a -tzip -mx=1 $Archive '.' -bso0; Check-Exit 'create archive' }
  finally { Pop-Location }
}
. "$PSScriptRoot/release-publisher.ps1"
function Valid-Signature([string]$File, [string]$Role = 'Desktop') {
  $signature = Get-AuthenticodeSignature -LiteralPath $File
  if ($signature.Status -ne 'Valid') { throw "Invalid Authenticode signature: $File" }
  if (-not (Test-ReleasePublisher $signature.SignerCertificate $Role)) {
    throw "Unexpected $Role publisher for $File"
  }
}
function Run-Bash([string]$Script) {
  & $Bash -lc $Script
  Check-Exit 'packaging command'
}
function Package-Environment([string]$Context) {
  # Git Bash checksum tools escape backslashes in filenames; use forward slashes.
  $env:WEB_DIST = (Join-Path $Context 'web').Replace('\', '/')
  $env:WEB_LAYOUT = 'website'
  $env:ENGINE_OUT = (Join-Path $Context 'engine').Replace('\', '/')
  $env:NODE_DIR = (Join-Path $Context 'node').Replace('\', '/')
  $env:CARGO_TARGET_DIR = (Join-Path $Repo 'target').Replace('\', '/')
  $env:DESKTOP_UPDATE_CHANNEL = 'stable'
}
if ($Phase -eq 'Verify') {
  $setup = Get-Asset "6529-Desktop_${Version}_windows-x64-setup.exe"
  Valid-Signature $setup
  $unpacked = Join-Path $Work 'verified-setup'
  Expand-Zip $setup $unpacked
  $runtime = @(Get-ChildItem -LiteralPath $unpacked -Recurse -File -Filter 'node.exe')
  if ($runtime.Count -ne 1) { throw 'Expected a single Node.js runtime in the installer' }
  Valid-Signature $runtime[0].FullName -Role Node
  $actual = & $runtime[0].FullName --version
  Check-Exit 'bundled Node.js version'
  if ($actual -cne ('v' + (Read-Pin 'packaging/node.pin' 'version'))) { throw 'Installer Node.js version differs from pin' }
  Write-Output "Verified installer Node.js $actual"
  & $Bash -lc 'node --test tests/parity/classify.test.mjs web/server.test.mjs'
  Check-Exit 'static parity and server tests'
  & "$PSScriptRoot/test-install.ps1" -Installer $setup -InstallDir 'C:/DesktopReleaseTest/app' -Product '6529 Desktop' -Identifier 'io.6529.desktop' -Scheme 'core6529' -ExpectedVersion $Version
  @{ result = 'passed'; version = $Version; checks = @('Authenticode', 'signed uninstaller', 'cold/warm render and engine', 'update state', 'uninstall', 'update staging removed', 'process cleanup') } | ConvertTo-Json | Set-Content (Join-Path $Out 'WINDOWS-VERIFY.json')
  exit 0
}
$Context = Join-Path $Work 'context'
if ($Phase -eq 'Inputs') {
  $webZip = Get-Asset "web-$($WebsiteCommit.Substring(0, 10)).zip"
  if ((Get-FileHash $webZip -Algorithm SHA256).Hash.ToLowerInvariant() -cne $WebHash) { throw 'Web transfer checksum mismatch' }
  Expand-Zip $webZip $Context
  & node (Join-Path $Repo 'web/build-source.cjs') original (Join-Path $Context 'web')
  Check-Exit 'original web bundle digest'
  $build = Get-Content (Join-Path $Context 'web/BUILD.json') -Raw | ConvertFrom-Json
  if ($build.website_commit -cne $WebsiteCommit -or -not $build.desktop_ipc_csp -or $build.api_endpoint -ne 'https://api.6529.io') { throw 'Unexpected web provenance' }
  # The identity/waves move schedule and the 6529 Network chain settings, read
  # from the website's production workflow by build-web-main.sh: without them
  # the website stays in move phase "none" and calls 6529.io's closed routes.
  # Read with node, not ConvertFrom-Json: PowerShell 7 turns ISO date strings
  # into DateTime values, so the UTC-instant check below would never see the
  # text the website parses.
  if (-not (Get-Command node -CommandType Application -ErrorAction SilentlyContinue)) { throw 'node is not on PATH: it reads network_move_env from web/BUILD.json' }
  # One KEY=VALUE line per entry; a value that is not a single-line string is
  # reported on a "!" line (exit 4) instead of being dropped.
  $moveLines = @(& node -e "const m=JSON.parse(require('fs').readFileSync(process.argv[1],'utf8')).network_move_env;if(!m||typeof m!=='object'||Array.isArray(m))process.exit(3);let bad=0;for(const[k,v]of Object.entries(m)){if(typeof v!=='string'){console.log('!'+k+' is not a string');bad=1}else if(/[\r\n\0]/.test(v)){console.log('!'+k+' contains a line break or NUL');bad=1}else console.log(k+'='+v)}process.exit(bad?4:0)" (Join-Path $Context 'web/BUILD.json'))
  if ($LASTEXITCODE -eq 3) { throw 'Web bundle lacks network_move_env (rebuild it with web/build-web-main.sh)' }
  if ($LASTEXITCODE -eq 4) { throw "Web bundle network_move_env is malformed: $((@($moveLines | Where-Object { $_.StartsWith('!') }) | ForEach-Object { $_.Substring(1) }) -join '; ')" }
  Check-Exit 'read network_move_env'
  $move = @{}
  foreach ($line in $moveLines) {
    $at = $line.IndexOf('=')
    if ($at -lt 1) { throw "Unexpected line from the network_move_env reader: '$line'" }
    $move[$line.Substring(0, $at)] = $line.Substring($at + 1)
  }
  foreach ($key in 'NEXT_PUBLIC_IDENTITY_FREEZE_AT', 'NEXT_PUBLIC_IDENTITY_SWITCH_ON_AT', 'NEXT_PUBLIC_WAVES_FREEZE_AT', 'NEXT_PUBLIC_WAVES_SWITCH_ON_AT') {
    if ([string]$move.$key -cnotmatch '^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(:\d{2}(\.\d{1,3})?)?Z$') { throw "Web bundle lacks a UTC instant for $key" }
  }
  foreach ($key in 'NEXT_PUBLIC_FEATURE_CHAIN_IDENTITY', 'NEXT_PUBLIC_FEATURE_CHAIN_WAVES') {
    if ([string]$move.$key -cne 'true') { throw "Web bundle has $key off" }
  }
  if ([string]$move.NEXT_PUBLIC_CHAIN_GATEWAY_URL -cne 'https://gateway.6529.io' -or [string]$move.NEXT_PUBLIC_CHAIN_NETWORK_ID -cnotmatch '^0x[0-9a-f]{64}$') { throw 'Unexpected 6529 Network chain settings' }
  # The host forwards 6529 Network signatures only for the network compiled
  # into it (src-tauri/src/bridge/wallet/network.rs NETWORK_ID); the bundled
  # website must be built for that same network.
  $hostNetwork = [regex]::Match((Get-Content (Join-Path $Repo 'src-tauri/src/bridge/wallet/network.rs') -Raw), 'pub const NETWORK_ID: &str = "(0x[0-9a-f]{64})";')
  if (-not $hostNetwork.Success) { throw 'network.rs lacks NETWORK_ID' }
  if ([string]$move.NEXT_PUBLIC_CHAIN_NETWORK_ID -cne $hostNetwork.Groups[1].Value) { throw 'Web bundle is built for another 6529 Network than the host forwards signatures for' }
  # And with the same 6529 Network table: otherwise the bundled website sees
  # another networkSignatures hash and shows "Continue in your browser" for
  # every 6529 Network change (web/wallet-tables.cjs).
  & node (Join-Path $Repo 'web/wallet-tables.cjs') check (Join-Path $Context 'web/BUILD.json') $Repo
  Check-Exit 'compare the bundled website 6529 Network table with the host copy'
  # The release job supplies the signed RC2 installer. Verify the complete
  # package and both pinned Core programs before reusing them.
  $baseline = Get-Asset '6529-Desktop_0.1.0-rc.2_windows-x64-setup.exe'
  if ((Get-FileHash $baseline -Algorithm SHA256).Hash.ToLowerInvariant() -ne '6ca8ee99fb899c7a62c94bc56bca0c66293cd452dae9ae2368790ae021171a09') { throw 'Baseline installer checksum mismatch' }
  Valid-Signature $baseline
  $extract = Join-Path $Work 'baseline'
  Expand-Zip $baseline $extract
  $engineDir = Join-Path $Context 'engine'
  New-Item -ItemType Directory -Force $engineDir | Out-Null
  $engineHashes = @{
    'c6529.exe' = '74991124fdfbc7c4409b9135e3ec825d1733bf8bb22d24cd2dc4999b0c1b930d'
    'client-signer.exe' = '1919b15037dbc6dd0e839a5ab20e3e92e1ce74e650207de60061c6c795adb68f'
  }
  foreach ($name in $engineHashes.Keys) {
    $found = @(Get-ChildItem $extract -Recurse -File -Filter $name)
    if ($found.Count -ne 1) { throw "Expected exactly one $name" }
    if ((Get-FileHash $found[0].FullName -Algorithm SHA256).Hash.ToLowerInvariant() -ne $engineHashes[$name]) { throw "Engine hash mismatch: $name" }
    Valid-Signature $found[0].FullName
    Copy-Item $found[0].FullName (Join-Path $engineDir $name)
  }
  if ((& (Join-Path $engineDir 'c6529.exe') --version) -ne "c6529 ${EngineVersion}+g$($EngineCommit.Substring(0, 12))") { throw 'Engine version mismatch' }
  if ((& (Join-Path $engineDir 'client-signer.exe') --version) -ne "client-signer $EngineVersion") { throw 'Signer version mismatch' }
  $engineStamp = @(
    "commit=$EngineCommit"
    "version=$EngineVersion"
    "sha256.c6529.exe=$($engineHashes['c6529.exe'])"
    "sha256.client-signer.exe=$($engineHashes['client-signer.exe'])"
  )
  [IO.File]::WriteAllText((Join-Path $engineDir 'ENGINE.built'), ($engineStamp -join "`n") + "`n", [Text.Encoding]::ASCII)
  $env:RELEASE_CONTEXT = $Context
  Package-Environment $Context
  Run-Bash @'
set -euo pipefail
. packaging/lib.sh
check_updater_source
context="$(cygpath -u "$RELEASE_CONTEXT")"
node_exe="$(fetch_node win-x64 "$context/cache")"
mkdir -p "$context/node"
cp "$node_exe" "$context/node/node.exe"
export PATH="$(dirname "$node_exe"):$PATH"
bash packaging/sharp-platform.sh "$context/web" win32-x64 "$node_exe" "$context/cache"
(
  cd src-tauri
  cargo fmt --check
  cargo clippy --all-targets -- -D warnings
  cargo test --all-targets
  # The production build compiles auto-install (with update-feed); rehearsal
  # builds add rehearsal. Check and test what ships, not only the default.
  for features in update-feed auto-install; do
    cargo clippy --all-targets --features "$features" -- -D warnings
    cargo test --all-targets --features "$features"
  done
  cargo clippy --all-targets --features rehearsal -- -D warnings
)
# The release-list tool (publishing, rehearsal lists): offline, TEST key only.
bash packaging/test-releases-feed.sh
'@
  Run-Bash 'bash packaging/build-windows.sh --production --channel stable --signing-inputs'
  $facts = Get-Content (Join-Path $Repo 'target/dist/signing-windows/build-info.windows.json') -Raw | ConvertFrom-Json
  Assert-ReleaseFacts $facts $facts.web_bundle
  $bareDir = Join-Path $Context 'cargo/release'
  New-Item -ItemType Directory -Force $bareDir | Out-Null
  Copy-Item (Join-Path $Repo 'target/release/desktop-6529.exe') $bareDir
  Make-Zip (Join-Path $Repo 'target/dist/signing-windows') (Join-Path $Out 'windows-inputs.zip')
  Make-Zip $Context (Join-Path $Out 'windows-context.zip')
  $receipt = @{ version = $Version; desktop_commit = $facts.desktop_commit; frontend_commit = $build.website_commit; native_checks = 'fmt; clippy and test (default, update-feed, auto-install); clippy rehearsal; release-list tool tests: passed'; context_sha256 = (Get-FileHash (Join-Path $Out 'windows-context.zip') -Algorithm SHA256).Hash.ToLowerInvariant() }
  $receipt | ConvertTo-Json | Set-Content (Join-Path $Out 'WINDOWS-BUILD-RECEIPT.json')
  exit 0
}
Expand-Zip (Get-Asset 'windows-context.zip') $Context
$appSigned = Join-Path $Work 'app-signed'
Expand-Zip (Get-Asset 'windows-app-signed.zip') $appSigned
$factsPath = Join-Path $appSigned 'build-info.json'
$facts = Get-Content $factsPath -Raw | ConvertFrom-Json
Assert-ReleaseFacts $facts $facts.web_bundle.windows
$actualTree = & python -I (Join-Path $Repo 'packaging/signing/build_info.py') tree-hash (Join-Path $Context 'web')
Check-Exit 'context tree verification'
if (($actualTree -split '\s+')[0] -ne $facts.web_bundle.windows.tree_sha256) { throw 'Restored web tree differs from the signed build provenance' }
$binaryDir = Join-Path $Repo 'target/release'
New-Item -ItemType Directory -Force $binaryDir | Out-Null
Copy-Item (Join-Path $Context 'cargo/release/desktop-6529.exe') $binaryDir
Package-Environment $Context
$env:DIST_DIR = (Join-Path $Repo 'target/dist-assemble').Replace('\', '/')
$env:RELEASE_SIGNED_APP = $appSigned
Run-Bash 'bash packaging/build-windows.sh --production --channel stable --from-signed "$(cygpath -u "$RELEASE_SIGNED_APP")"'
$installerInputs = Join-Path $Work 'installer-inputs'
$installerWindows = Join-Path $installerInputs 'windows'
New-Item -ItemType Directory -Force $installerWindows | Out-Null
Copy-Item (Join-Path $env:DIST_DIR "6529-Desktop_${Version}_windows-x64-setup.exe") $installerWindows
& python -I (Join-Path $Repo 'packaging/signing/build_info.py') signed-facts $factsPath $appSigned (Join-Path $installerInputs 'build-info.json')
Check-Exit 'signed installer manifest'
Make-Zip $installerInputs (Join-Path $Out 'installer-inputs.zip')
@{ result = 'assembled'; version = $Version; desktop_commit = $facts.desktop_commit } | ConvertTo-Json | Set-Content (Join-Path $Out 'WINDOWS-ASSEMBLY.json')
