#!/usr/bin/env bash
# 6529 Desktop's signed release, end to end: the counterpart of the validator's
# release-signed.sh. Signing changes the files' bytes, so the Windows
# installer is built around programs that are already signed, then signed
# itself. docs/release-checklist.md says who runs this and when.
#
#   1. the unsigned inputs, checked: build-windows.sh --signing-inputs (this
#      machine) and build-macos.sh --signing-inputs (the Mac, copied here), one
#      build-info.json for both (packaging/signing/build_info.py merge), and
#      build-linux.sh --release-inputs (the Linux release run's release-linux/,
#      copied here) checked to be the same build, and its AppImage the bytes
#      that build hashed (build_info.py linux)
#   2. 6529-core's sign-desktop.yml, kind app: the Windows programs that go
#      inside the installer (the app, c6529.exe, client-signer.exe, the web
#      server's native files, and the uninstaller makensis built for this
#      installer, nsis/uninstall.exe; node.exe is checked, not signed) and the macOS
#      app inside-out, its disk image made again, notarized and stapled.
#      The bundle reaches the workflow as a zip in a private transfer bucket
#      (desktop/<version>/) behind a pre-signed link (10 minutes by default); the signed files come
#      back encrypted to a throwaway certificate (6529-core is public)
#   3. here: each signed Windows file checked to be its build plus a signature,
#      Authenticode-valid and timestamped; the NSIS installer made again
#      around them (build-windows.sh --from-signed: tauri bundle
#      --no-binary-patching, no compile); makensis builds the same
#      uninstaller again and the signed copy replaces it before it is stored
#      (installer-hooks.nsh, !uninstfinalize; checked by SHA-256)
#   4. sign-desktop.yml, kind installer: the setup .exe; it checks that the
#      installer holds the signed files byte for byte
#   5. the release in $OUT: the signed setup .exe, the notarized .dmg (a
#      universal one also copied to the _macos-arm64.dmg name), the Linux
#      AppImage (not signed: SHA256SUMS and the signed list carry its
#      SHA-256; the copy is checked again against the SHA-256 its build
#      wrote, as in stage 1), release.json (the build's facts with every
#      signed SHA-256) and SHA256SUMS, checked here: sha256sum -c,
#      Authenticode (and signtool verify /pa /all when the Windows SDK is
#      here), the setup .exe is the build plus a signature
#
# Nothing is published, uploaded anywhere public or announced: publishing
# (and the release list, docs/updates.md) are separate steps for the owner.
#
# Usage: packaging/release-signed.sh [--dry-run] [--allow-dev] [--no-notarize] [--windows-only] [--no-linux] <version>
#   --dry-run       everything but the signing runs: checks the inputs, builds
#                   both zips, prints the dispatch it would make, stands the
#                   unsigned files in for the signed ones (marked DRY-RUN) and
#                   builds the installer around them. No AWS, no GitHub run
#   --allow-dev     accept the dev identity (io.6529.desktop.dev): test builds
#                   for testers, never a release
#   --no-notarize   codesign the macOS files without notarizing (tests only;
#                   the only way to sign while Apple refuses the team)
#   --windows-only  no macOS inputs: the signing runs get platforms=windows,
#                   and the release has no disk image (rehearsals and
#                   Windows-only test builds; never a release). No Linux
#                   AppImage either
#   --no-linux      no Linux inputs: the release has no AppImage, so Linux
#                   builds announce nothing and the 6529.io /desktop page
#                   offers no Linux download
# Environment:
#   WINDOWS_INPUTS  build-windows.sh --signing-inputs output   [$DIST_DIR/signing-windows]
#   MACOS_INPUTS    build-macos.sh --signing-inputs output, copied from the Mac
#                   (required unless --windows-only)
#   LINUX_INPUTS    build-linux.sh --release-inputs output: release-linux/ from
#                   the Linux release run's artifact (Linux workflow, identity
#                   production), copied here (required unless --windows-only
#                   or --no-linux)
#   OUT             where the release goes; must be empty      (required)
#   WORKDIR         scratch space, about 1.5 GB                 [$TMPDIR]
#   SIGNING_AWS_PROFILE     a named AWS profile that may write the transfer
#                   bucket. Never "default": on the build server the default
#                   credentials belong to another project. When the profile
#                   assumes a role (role_arn + source_profile), the link is
#                   made from a fresh session of that role, so it outlives the
#                   profile's cached credentials
#   DESKTOP_SIGNING_BUCKET  the private transfer bucket (not public; objects
#                   expire; never named in a public place)
#   PRESIGN_SECONDS how long the pre-signed link works        [600; 60 to 3600]
#   NO_DISPATCH_AFTER  HHMM (UTC): start no signing run at or after this time
#                   the same day (the run's own window); the driver stops
#                   before the dispatch and can be resumed
#   CORE_REF        the 6529-core ref that holds sign-desktop.yml [main]
#   COORDINATOR_OK  "yes": the validator coordinator agreed to this signing
#                   window (shared macOS runners; no run during a validator
#                   signing). Required unless --dry-run
#   WEB_DIST, ENGINE_OUT, NODE_DIR, DIST_DIR, CARGO_TARGET_DIR, CARGO_WRAPPER
#                   as for build-windows.sh; they must be the ones that made
#                   WINDOWS_INPUTS (checked by SHA-256 in stage 3)
# To resume after a failure, into a new empty OUT:
#   APP_SIGNED=<dir>        an earlier $OUT/signing/app (skips stages 1 and 2)
#   INSTALLER_SIGNED=<dir>  an earlier $OUT/signing/installer (skips 3 and 4)
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
. "$here/lib.sh"

dry=0
allow_dev=0
windows_only=0
no_linux=0
notarize=true
while [ $# -gt 0 ]; do
  case "$1" in
    --dry-run) dry=1; shift ;;
    --allow-dev) allow_dev=1; shift ;;
    --windows-only) windows_only=1; shift ;;
    --no-linux) no_linux=1; shift ;;
    --no-notarize) notarize=false; shift ;;
    -h | --help) sed -n '2,/^set -euo pipefail/{/^set -euo/!p;}' "$0"; exit 0 ;;
    -*) die "unknown option $1" ;;
    *) break ;;
  esac
done
VER=${1:?version, for example 0.1.0 (src-tauri/tauri.conf.json)}
[[ "$VER" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || die "bad version $VER"
CORE=6529-Collections/6529-core
WORKFLOW=sign-desktop.yml
CORE_REF=${CORE_REF:-main}
case "$(uname -s)" in MINGW* | MSYS* | CYGWIN*) ;; *) die "run this in Git Bash on Windows (it builds the Windows installer)" ;; esac
py="$(find_python)"
[ -n "$py" ] || die "python is needed"
bi() { "$py" -I "$(native_path "$here/signing/build_info.py")" "$@"; }
win_inputs="${WINDOWS_INPUTS:-${DIST_DIR:-$repo_root/target/dist}/signing-windows}"
if [ $windows_only -eq 1 ]; then
  [ -z "${MACOS_INPUTS:-}" ] || die "--windows-only and MACOS_INPUTS do not go together"
  mac_inputs=""
else
  mac_inputs="${MACOS_INPUTS:?MACOS_INPUTS: build-macos.sh --signing-inputs output, copied from the Mac (or --windows-only)}"
fi
if [ $windows_only -eq 1 ] || [ $no_linux -eq 1 ]; then
  [ -z "${LINUX_INPUTS:-}" ] || die "--windows-only or --no-linux and LINUX_INPUTS do not go together"
  linux_inputs=""
else
  linux_inputs="${LINUX_INPUTS:?LINUX_INPUTS: build-linux.sh --release-inputs output (release-linux/ of the Linux release run), or --no-linux}"
fi
# The signing workflow's platforms input; sent only for a Windows-only run, so
# a run of both platforms works with any version of the workflow.
platform_args=()
[ $windows_only -eq 1 ] && platform_args=(-f platforms=windows)
OUT="${OUT:?OUT: an empty folder for the release}"
if [ -e "$OUT" ] && [ -n "$(ls -A "$OUT")" ]; then die "refusing: $OUT is not empty"; fi
mkdir -p "$OUT"
OUT="$(cd "$OUT" && pwd)"
mkdir -p "${WORKDIR:-${TMPDIR:-/tmp}}"
WORK="$(mktemp -d "${WORKDIR:-${TMPDIR:-/tmp}}/desktop-signed.XXXXXX")"
UPLOADED=()
cleanup() {
  local k
  for k in "${UPLOADED[@]}"; do
    [ -n "$k" ] || continue
    if aws --profile "$SIGNING_AWS_PROFILE" s3 rm "s3://$DESKTOP_SIGNING_BUCKET/$k" > /dev/null; then log "$k removed from the bucket"; fi
  done
  rm -rf "$WORK"
}
trap cleanup EXIT
utc_hm() { date -u +%H%M; }

# The signing runners are shared with the Validator and 6529 AI: wait (never
# cancel) while any signing run of 6529-core is queued or running, up to
# RUNNER_WAIT_MINUTES (default 120).
wait_for_runners() {
  local waited=0 busy limit=${RUNNER_WAIT_MINUTES:-120}
  while :; do
    busy=0
    for wf in sign-validator.yml sign-desktop.yml sign-6529-ai.yml; do
      for st in queued in_progress waiting requested pending; do
        busy=$((busy + $(gh run list -R "$CORE" --workflow "$wf" --status "$st" --limit 20 --json databaseId --jq length 2>/dev/null || echo 0)))
      done
    done
    [ "$busy" -eq 0 ] && return 0
    [ "$waited" -lt "$limit" ] || die "the signing runners have been busy for $limit minutes: nothing started; try again later"
    log "  $(date -u +%H:%M:%S) $busy signing run(s) of 6529-core queued or running: waiting"
    sleep 60
    waited=$((waited + 1))
  done
}

# PowerShell from Git Bash, the script passed encoded (no quoting trouble).
ps() { powershell.exe -NoProfile -NonInteractive -EncodedCommand "$(printf '%s' "$1" | iconv -t UTF-16LE | base64 -w0)"; }

# Authenticode of every .exe/.dll/.node under DIR: Valid, timestamped, one
# certificate (plus node.exe by the OpenJS Foundation); signtool verify /pa
# /all as well when the Windows SDK is installed here.
check_authenticode() { # DIR
  # shellcheck disable=SC2016 # PowerShell code, expanded by PowerShell
  PUBLISHER_CHECK="$(cygpath -w "$here/windows/release-publisher.ps1")" \
  SIGDIR="$(cygpath -w "$1")" ps '$ErrorActionPreference = "Stop"; $ProgressPreference = "SilentlyContinue"; $bad = 0; $thumbs = @{}
. $env:PUBLISHER_CHECK
$st = Get-ChildItem -Path "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe" -ErrorAction SilentlyContinue | Where-Object { $_.Directory.Parent.Name -match "^[0-9]+([.][0-9]+)+$" } | Sort-Object { [version]($_.Directory.Parent.Name) } | Select-Object -Last 1
if ($null -eq $st) { "    (signtool.exe is not installed here: Get-AuthenticodeSignature only)" }
foreach ($f in Get-ChildItem -LiteralPath $env:SIGDIR -Recurse -File | Where-Object { $_.Extension -in ".exe", ".dll", ".node" } | Sort-Object FullName) {
  $rel = $f.FullName.Substring($env:SIGDIR.Length + 1)
  $s = Get-AuthenticodeSignature -LiteralPath $f.FullName
  "    {0}: {1}, signer {2}, timestamp {3}" -f $rel, $s.Status, $s.SignerCertificate.Subject, $s.TimeStamperCertificate.Subject
  if ($s.Status -ne "Valid" -or $null -eq $s.TimeStamperCertificate) { $bad = 1; continue }
  if ($null -ne $st) { & $st.FullName verify /pa /all /q $f.FullName | Out-Null; if ($LASTEXITCODE -ne 0) { "      signtool verify /pa /all failed"; $bad = 1 } }
  $role = if ($rel -eq "node\node.exe") { "Node" } else { "Desktop" }
  if (-not (Test-ReleasePublisher $s.SignerCertificate $role)) { "      unexpected $role publisher"; $bad = 1; continue }
  if ($role -eq "Desktop") { $thumbs[$s.SignerCertificate.Thumbprint] = $true }
}
if ($thumbs.Count -ne 1) { "    the files carry $($thumbs.Count) certificates, not one"; $bad = 1 }
exit $bad'
}

# A pre-signed link to KEY. A profile that assumes a role gets a fresh session
# of that role first (at least as long as the link), so the link does not stop
# working when the profile's cached credentials expire.
presign() { # KEY
  local secs=${PRESIGN_SECONDS:-600} role src ak sk st
  { [[ "$secs" =~ ^[0-9]+$ ]] && [ "$secs" -ge 60 ] && [ "$secs" -le 3600 ]; } || die "PRESIGN_SECONDS must be 60 to 3600"
  role=$(aws --profile "$SIGNING_AWS_PROFILE" configure get role_arn | tr -d '\r' || true)
  src=$(aws --profile "$SIGNING_AWS_PROFILE" configure get source_profile | tr -d '\r' || true)
  if [ -z "$role" ] || [ -z "$src" ]; then
    aws --profile "$SIGNING_AWS_PROFILE" s3 presign "s3://$DESKTOP_SIGNING_BUCKET/$1" --expires-in "$secs"
    return
  fi
  read -r ak sk st < <(aws --profile "$src" sts assume-role --role-arn "$role" \
    --role-session-name desktop-release-presign --duration-seconds "$(( secs < 900 ? 900 : secs ))" \
    --query 'Credentials.[AccessKeyId,SecretAccessKey,SessionToken]' --output text | tr -d '\r')
  [ -n "${st:-}" ] || die "could not assume the profile's role for the pre-signed link"
  (
    unset AWS_PROFILE
    AWS_ACCESS_KEY_ID="$ak" AWS_SECRET_ACCESS_KEY="$sk" AWS_SESSION_TOKEN="$st" \
      aws s3 presign "s3://$DESKTOP_SIGNING_BUCKET/$1" --expires-in "$secs"
  )
}

# Follow a run to its end; fail with the failed steps' log.
follow() { # RUN
  local st last="" misses=0
  log "  https://github.com/$CORE/actions/runs/$1"
  while :; do
    if ! st=$(gh run view "$1" -R "$CORE" --json status,conclusion,jobs \
      --jq '"\(.status) \(.conclusion // "") | " + ([.jobs[] | "\(.name): \(if .status == "completed" then .conclusion else .status end)"] | join("; "))' 2>&1); then
      misses=$((misses + 1)); log "  $(date -u +%H:%M:%S) gh run view failed ($misses of 10)"
      [ "$misses" -lt 10 ] || die "the run could not be read: https://github.com/$CORE/actions/runs/$1"
      sleep 15; continue
    fi
    misses=0
    if [ "$st" != "$last" ]; then log "  $(date -u +%H:%M:%S) $st"; last=$st; fi
    case "$st" in completed*) break ;; esac
    sleep 30
  done
  case "$st" in
    "completed success "*) ;;
    *) gh run view "$1" -R "$CORE" --log-failed | tail -n 80 || true
       die "the signing run did not succeed: https://github.com/$CORE/actions/runs/$1" ;;
  esac
}

# One signing pass: zip BUNDLE_DIR, put it in the bucket, start sign-desktop.yml
# with KIND, bring the signed files back into OUTDIR, decrypted and checked
# against SHA256SUMS. In a dry run the unsigned files stand in for the signed.
sign_pass() { # KIND BUNDLE_DIR OUTDIR
  local kind=$1 bundle=$2 outdir=$3 zip sha key url before started crun p listed found
  zip="$WORK/bundle-$kind.zip"
  # A macOS tar copy of the inputs can carry AppleDouble files (._name).
  if find "$bundle" -name '._*' | grep -q .; then die "$bundle holds AppleDouble files (._*): copy the macOS inputs with COPYFILE_DISABLE=1"; fi
  "$py" -I - "$(native_path "$bundle")" "$(native_path "$zip")" <<'PY'
import os, sys, zipfile
root, out = sys.argv[1], sys.argv[2]
names = []
for d, ds, fs in os.walk(root):
    ds.sort()
    names += [os.path.relpath(os.path.join(d, f), root).replace(os.sep, "/") for f in fs]
with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED, compresslevel=6) as z:
    for n in sorted(names):
        z.write(os.path.join(root, *n.split("/")), n)
        print(f"    {n}")
PY
  sha=$(sha256_of "$zip")
  log "  bundle-$kind.zip: $(stat -c %s "$zip") bytes, sha256 $sha"
  mkdir -p "$outdir"
  if [ $dry -eq 1 ]; then
    log "  DRY RUN: would upload it to s3://<DESKTOP_SIGNING_BUCKET>/desktop/$VER/$sha.zip with profile <SIGNING_AWS_PROFILE>, presign it for ${PRESIGN_SECONDS:-600} s, and run:"
    log "    gh workflow run $WORKFLOW -R $CORE --ref $CORE_REF -f version=$VER -f kind=$kind -f notarize=$notarize ${platform_args[*]} \\"
    log "      -f bundle_sha256=$sha -f bundle_url=<pre-signed link> -f recipient_cert=<throwaway certificate>"
    log "  DRY RUN: the unsigned files stand in for the signed ones"
    (cd "$bundle" && find . -type f ! -name 'build-info*.json' | sed 's|^\./||' | LC_ALL=C sort | while IFS= read -r p; do
      [ "$kind" = app ] && [ "${p#windows/node/}" != "$p" ] && continue   # vendor files do not come back
      mkdir -p "$outdir/$(dirname "$p")"; cp "$p" "$outdir/$p"; sha256sum "$p"
    done) > "$outdir/SHA256SUMS"
    echo "DRY RUN: these files are NOT signed" > "$outdir/DRY-RUN"
    return 0
  fi
  wait_for_runners
  if [ -n "${NO_DISPATCH_AFTER:-}" ] && [ "$(utc_hm)" -ge "$NO_DISPATCH_AFTER" ]; then
    die "it is past $NO_DISPATCH_AFTER UTC (NO_DISPATCH_AFTER): no $kind run started; resume later (APP_SIGNED=...)"
  fi
  # Never 23:00 to 01:30 UTC (the validators' vote window).
  if [ "$(utc_hm)" -ge 2300 ] || [ "$(utc_hm)" -lt 0130 ]; then
    die "no signing run between 23:00 and 01:30 UTC: no $kind run started; resume later (APP_SIGNED=...)"
  fi
  key="desktop/$VER/$sha.zip"
  # The throwaway certificate the results are encrypted to. MSYS2_ARG_CONV_EXCL:
  # Git Bash would otherwise turn "/CN=..." into a Windows path.
  MSYS2_ARG_CONV_EXCL='/CN=' openssl req -x509 -newkey rsa:3072 -nodes -keyout "$WORK/transfer.key" -out "$WORK/transfer.pem" \
    -days 2 -subj "/CN=6529 Desktop signing transfer" > /dev/null 2>&1 || die "could not make the throwaway certificate"
  aws --profile "$SIGNING_AWS_PROFILE" s3api put-object --bucket "$DESKTOP_SIGNING_BUCKET" --key "$key" \
    --body "$(native_path "$zip")" --checksum-algorithm SHA256 --metadata "sha256=$sha,version=$VER" > /dev/null
  UPLOADED+=("$key")
  # The link travels as an input of a public repository's run (masked there):
  # short-lived, never printed.
  # --- transfer request ---
  set +x
  url=$(presign "$key") || die "could not make the pre-signed link"
  url=${url%$'\r'}
  [[ -n "$url" && "$url" != *[[:cntrl:]]* && "$url" != *'"'* && "$url" != *'\'* ]] ||
    die "could not make the pre-signed link"
  builtin printf 'url = "%s"\n' "$url" |
    curl -q -fsS -r 0-0 --config - > /dev/null 2>&1 || die "the pre-signed link does not work"
  before=$(date -u +%Y-%m-%dT%H:%M:%SZ)
  started=$(builtin printf '%s' "$url" |
    "$py" -I -c 'import json, sys
version, kind, notarize, sha, windows_only, cert = sys.argv[1:]
with open(cert, encoding="ascii") as f:
    recipient = f.read().rstrip("\n")
inputs = dict(version=version, kind=kind, notarize=notarize, bundle_sha256=sha,
              recipient_cert=recipient, bundle_url=sys.stdin.read())
if windows_only == "1":
    inputs["platforms"] = "windows"
json.dump(inputs, sys.stdout)' "$VER" "$kind" "$notarize" "$sha" "$windows_only" "$(native_path "$WORK/transfer.pem")" |
    gh workflow run "$WORKFLOW" -R "$CORE" --ref "$CORE_REF" --json 2>&1) ||
    die "could not request the signing run"
  unset url
  # --- end of transfer request ---
  crun=$(grep -oE 'actions/runs/[0-9]+' <<< "$started" | grep -oE '[0-9]+$' || true)
  for _ in 1 2 3 4 5 6; do
    [ -n "$crun" ] && break
    sleep 5
    crun=$(gh run list -R "$CORE" --workflow "$WORKFLOW" --event workflow_dispatch --limit 5 \
      --json databaseId,createdAt --jq "[.[] | select(.createdAt >= \"$before\")] | last | .databaseId // empty")
  done
  [ -n "$crun" ] || die "the run did not appear"
  echo "$crun" > "$outdir.run"
  follow "$crun"
  gh run download "$crun" -R "$CORE" -D "$WORK/signed-$kind"
  for p in "$WORK/signed-$kind"/*/*.tar.p7m; do
    openssl smime -decrypt -binary -inform DER -in "$p" -inkey "$WORK/transfer.key" -out "$WORK/signed.tar"
    "$py" -I "$(native_path "$here/signing/returned_files.py")" \
      "$(native_path "$bundle")" "$(native_path "$outdir")" "$(native_path "$WORK/signed.tar")"
  done
  rm -f "$WORK/transfer.key" "$WORK/signed.tar"
  cp "$WORK/signed-$kind/desktop-$VER-SHA256SUMS/SHA256SUMS" "$outdir/SHA256SUMS"
  (cd "$outdir" && sha256sum -c SHA256SUMS | sed 's/^/    /')
  listed=$(cut -c67- "$outdir/SHA256SUMS" | LC_ALL=C sort)
  found=$(cd "$outdir" && find . -type f ! -name SHA256SUMS | sed 's|^\./||' | LC_ALL=C sort)
  [ "$listed" = "$found" ] || die "$outdir holds files SHA256SUMS does not list, or the reverse"
  # This bundle's zip is no longer needed.
  aws --profile "$SIGNING_AWS_PROFILE" s3 rm "s3://$DESKTOP_SIGNING_BUCKET/$key" > /dev/null && UPLOADED=("${UPLOADED[@]/$key/}")
}

log "== 1. the inputs"
[ -f "$win_inputs/build-info.windows.json" ] || die "no $win_inputs/build-info.windows.json (packaging/build-windows.sh --signing-inputs)"
if [ $windows_only -eq 1 ]; then
  cp "$win_inputs/build-info.windows.json" "$WORK/build-info.json"
  # merge checks this for a build of both platforms.
  if grep -q '"desktop_dirty": true' "$WORK/build-info.json"; then
    [ $dry -eq 1 ] || die "the Windows inputs were built from a checkout with uncommitted changes"
    log "  warning: the Windows inputs were built from a checkout with uncommitted changes"
  fi
else
  [ -f "$mac_inputs/build-info.macos.json" ] || die "no $mac_inputs/build-info.macos.json (packaging/build-macos.sh --signing-inputs)"
  mismatch=()
  [ $dry -eq 1 ] && mismatch=(--allow-mismatch)
  bi merge "$(native_path "$win_inputs/build-info.windows.json")" "$(native_path "$mac_inputs/build-info.macos.json")" \
    "$(native_path "$WORK/build-info.json")" "${mismatch[@]}"
fi
fact() { "$py" -I -c 'import json, sys
v = json.load(open(sys.argv[1], encoding="utf-8"))
for k in sys.argv[2].split("."): v = v[k]
print(v)' "$(native_path "$WORK/build-info.json")" "$1" | tr -d '\r'; }
[ "$(fact version)" = "$VER" ] || die "the inputs are version $(fact version), not $VER"
identity=$(fact identity)
if [ "$identity" != production ]; then
  [ $allow_dev -eq 1 ] || die "the inputs have the $identity identity: build them with --production (or pass --allow-dev for a test build)"
  log "  WARNING: $identity identity: a test build for testers, never a release"
fi
[ "$notarize" = true ] || log "  WARNING: --no-notarize: the macOS files will be codesigned only, for tests"
[ $windows_only -eq 0 ] || log "  WARNING: --windows-only: no macOS files; a rehearsal or test build, never a release"
channel=$("$py" -I -c 'import json, sys
print(json.load(open(sys.argv[1], encoding="utf-8")).get("update_channel") or "")' "$(native_path "$WORK/build-info.json")" | tr -d '\r')
if [ "$identity" = production ]; then
  case "$channel" in stable | test) ;; *) die "the inputs record no update channel: build them with DESKTOP_UPDATE_CHANNEL=stable or test (docs/release-checklist.md 1.2a)" ;; esac
  if [ "$dry" -eq 0 ]; then
    case "$VER" in
      0.0.900-rehearsal | 0.0.900-rehearsal.*) ;;
      *) check_client_review --public --facts "$(native_path "$WORK/build-info.json")" ;;
    esac
  fi
fi
grep -q '"nsis/uninstall.exe"' "$WORK/build-info.json" || die "the Windows inputs have no uninstaller (nsis/uninstall.exe): build them again with this checkout's build-windows.sh --signing-inputs"
log "  version $VER, $identity ($(fact identifier)), update channel ${channel:-none}, desktop $(fact desktop_commit), engine $(fact engine.commit), node $(fact node.version)"
# The Linux AppImage: the same build (a mismatch of facts only warns in a dry
# run), and the bytes that build hashed (<AppImage>.sha256; always refused
# otherwise). Its SHA-256 is checked again in stage 5. It is not signed and
# does not go to the signing workflow.
appimage=""
appimage_sha=""
if [ -n "$linux_inputs" ]; then
  linux_allow=()
  [ $dry -eq 1 ] && linux_allow=(--allow-mismatch)
  linux_checked=$(bi linux "$(native_path "$WORK/build-info.json")" "$(native_path "$linux_inputs")" "${linux_allow[@]}" | tr -d '\r')
  read -r appimage appimage_sha <<< "$linux_checked"
  [[ "${appimage_sha:-}" =~ ^[0-9a-f]{64}$ ]] || die "the Linux inputs were not checked"
  log "  Linux: $appimage, $(stat -c %s "$linux_inputs/linux/$appimage") bytes, sha256 $appimage_sha as built (not signed; it goes into SHA256SUMS and release.json)"
elif [ $windows_only -eq 0 ]; then
  log "  WARNING: --no-linux: no AppImage; Linux builds announce nothing and the /desktop page offers no Linux download"
fi
if [ $dry -eq 0 ]; then
  [ "${COORDINATOR_OK:-}" = yes ] || die "COORDINATOR_OK=yes is needed: ask the validator coordinator first (no Desktop signing while a validator signing is pending or running)"
  : "${SIGNING_AWS_PROFILE:?SIGNING_AWS_PROFILE: a named AWS profile for the transfer bucket}"
  [ "$SIGNING_AWS_PROFILE" != default ] || die "refusing the default AWS profile: on this server it belongs to another project"
  aws configure list-profiles | tr -d '\r' | grep -qxF "$SIGNING_AWS_PROFILE" || die "no AWS profile named $SIGNING_AWS_PROFILE"
  : "${DESKTOP_SIGNING_BUCKET:?DESKTOP_SIGNING_BUCKET: the private transfer bucket}"
  gh auth status > /dev/null 2>&1 || die "gh is not signed in"
  gh api "repos/$CORE/contents/.github/workflows/$WORKFLOW?ref=$CORE_REF" --jq .sha > /dev/null 2>&1 \
    || die "$CORE has no .github/workflows/$WORKFLOW on $CORE_REF"
  hm=$(utc_hm)
  if [ "$hm" -ge 2300 ] || [ "$hm" -lt 130 ]; then log "  note: 23:00-01:30 UTC is the quiet window: sign if agreed, but publish nothing now"; fi
fi

log "== 2. sign-desktop.yml, kind app (the programs inside the installer; the macOS app and disk image)"
app_signed="$OUT/signing/app"
if [ -n "${APP_SIGNED:-}" ]; then
  log "  from $APP_SIGNED (APP_SIGNED)"
  mkdir -p "$app_signed" && cp -R "$APP_SIGNED/." "$app_signed/"
else
  bundle_a="$WORK/bundle-app"
  mkdir -p "$bundle_a"
  cp -R "$win_inputs/windows" "$bundle_a/"
  [ $windows_only -eq 1 ] || cp -R "$mac_inputs/macos" "$bundle_a/"
  cp "$WORK/build-info.json" "$bundle_a/build-info.json"
  sign_pass app "$bundle_a" "$app_signed"
  rm -rf "$bundle_a"
fi
cp "$WORK/build-info.json" "$app_signed/build-info.json"

log "== 3. the signed Windows files, checked; the installer made around them"
files_of() { "$py" -I -c 'import json, sys
for f in json.load(open(sys.argv[1], encoding="utf-8"))["windows"]["files"]:
    if f["role"] == sys.argv[2]: print(f["path"])' "$(native_path "$WORK/build-info.json")" "$1" | tr -d '\r'; }
while IFS= read -r p; do
  [ -n "$p" ] || continue
  [ -f "$app_signed/windows/$p" ] || die "windows/$p did not come back signed"
  [ $dry -eq 1 ] || bi check-signed "$(native_path "$win_inputs/windows/$p")" "$(native_path "$app_signed/windows/$p")"
done <<< "$(files_of sign)"
dmg_name=""
if [ $windows_only -eq 0 ]; then
  dmg_name=$(fact macos.dmg.name)
  [ -f "$app_signed/macos/$dmg_name" ] || die "macos/$dmg_name did not come back"
fi
if [ $dry -eq 0 ]; then
  log "  Authenticode, checked here:"
  mkdir -p "$WORK/auth/node"
  cp -R "$app_signed/windows/." "$WORK/auth/"
  cp "$win_inputs/windows/node/node.exe" "$WORK/auth/node/node.exe"
  check_authenticode "$WORK/auth" || die "a signed Windows file failed the check above"
  rm -rf "$WORK/auth"
  [ $windows_only -eq 1 ] || log "  the macOS run's own checks (spctl, stapler validate, codesign --verify --deep --strict) are in its log: $(cat "$app_signed.run" 2>/dev/null || echo '?')"
fi
installer_signed="$OUT/signing/installer"
if [ -n "${INSTALLER_SIGNED:-}" ]; then
  log "  from $INSTALLER_SIGNED (INSTALLER_SIGNED)"
  mkdir -p "$installer_signed" && cp -R "$INSTALLER_SIGNED/." "$installer_signed/"
  setup_name=$(cd "$installer_signed/windows" && find . -maxdepth 1 -name "*-setup.exe" | sed "s|^./||" | head -n 1)
else
  asm="$WORK/assemble"
  # One channel source: the one the signed inputs record (checked above for a
  # production build); build-windows.sh --from-signed refuses any other.
  flags=()
  [ -n "$channel" ] && flags+=(--channel "$channel")
  [ "$identity" = production ] && flags+=(--production)
  # A rehearsal version was built --rehearsal (docs/release-checklist.md
  # 5a): the installer is made from the same build, with the same features
  # and DESKTOP_UPDATE_FEED_URL (still in this environment), or the program
  # check below would fail.
  case "$VER" in
    0.0.900-rehearsal | 0.0.900-rehearsal.*)
      [ -n "${DESKTOP_UPDATE_FEED_URL:-}" ] || die "$VER is a rehearsal version: set DESKTOP_UPDATE_FEED_URL as for its build"
      flags+=(--rehearsal) ;;
  esac
  DIST_DIR="$asm" DESKTOP_UPDATE_CHANNEL="$channel" bash "$here/build-windows.sh" "${flags[@]}" --from-signed "$app_signed"
  built_setup=$(cd "$asm" && find . -maxdepth 1 -name "*_windows-x64-setup.exe" | sed "s|^./||" | head -n 1)
  [ -n "$built_setup" ] || die "build-windows.sh --from-signed made no installer"
  setup_name="$built_setup"

  log "== 4. sign-desktop.yml, kind installer (the setup .exe)"
  bundle_b="$WORK/bundle-installer"
  mkdir -p "$bundle_b/windows"
  cp "$asm/$built_setup" "$bundle_b/windows/$setup_name"
  cp "$asm/$built_setup" "$WORK/unsigned-setup.exe"
  # What the installer must hold: the signed files, byte for byte.
  bi signed-facts "$(native_path "$WORK/build-info.json")" "$(native_path "$app_signed")" "$(native_path "$bundle_b/build-info.json")"
  sign_pass installer "$bundle_b" "$installer_signed"
  [ $dry -eq 1 ] || bi check-signed "$(native_path "$WORK/unsigned-setup.exe")" "$(native_path "$installer_signed/windows/$setup_name")"
  rm -rf "$bundle_b" "$asm"
fi
[ -f "$installer_signed/windows/$setup_name" ] || die "windows/$setup_name did not come back"

# --- release assembly: packaging/test-release-assembly.sh runs the lines up
# to "end of release assembly" on their own ---
log "== 5. the release in $OUT"
cp "$installer_signed/windows/$setup_name" "$OUT/$setup_name"
[ -z "$dmg_name" ] || cp "$app_signed/macos/$dmg_name" "$OUT/$dmg_name"
if [ -n "$appimage" ]; then
  cp "$linux_inputs/linux/$appimage" "$OUT/$appimage"
  # The copy that is listed must still be the bytes the Linux build hashed
  # (checked in stage 1): nothing else signs the AppImage.
  [ "$(sha256_of "$OUT/$appimage")" = "$appimage_sha" ] \
    || die "$appimage in $OUT is not the AppImage the Linux build made (sha256 $appimage_sha): changed since stage 1"
fi
# The universal image (0.1.0-rc.6 on) is also listed as <...>_macos-arm64.dmg,
# the same bytes: Apple silicon builds up to 0.1.0-rc.5 install only that name
# (src-tauri/src/updates/auto/policy.rs). The signature and the stapled ticket
# are inside the file, so the copy is as signed and notarized as the original.
arm64_dmg=""
case "$dmg_name" in
  *_macos-universal.dmg)
    arm64_dmg="${dmg_name%_macos-universal.dmg}_macos-arm64.dmg"
    cp "$OUT/$dmg_name" "$OUT/$arm64_dmg"
    log "  $arm64_dmg: a copy of $dmg_name (for Apple silicon builds up to 0.1.0-rc.5)" ;;
esac
"$py" -I - "$(native_path "$WORK/build-info.json")" "$(native_path "$app_signed")" "$(native_path "$OUT")" \
  "$setup_name" "$dmg_name" "$dry" "$(cat "$app_signed.run" 2>/dev/null || true)" "$(cat "$installer_signed.run" 2>/dev/null || true)" \
  "$arm64_dmg" "$appimage" "$(native_path "${linux_inputs:-.}")" <<'PY'
import hashlib, json, os, sys
facts_path, app_signed, out, setup, dmg, dry, run_app, run_inst, arm64_dmg, appimage, linux_inputs = sys.argv[1:12]
def sha(p):
    h = hashlib.sha256()
    with open(p, "rb") as fh:
        for c in iter(lambda: fh.read(1 << 20), b""): h.update(c)
    return h.hexdigest()
facts = json.load(open(facts_path, encoding="utf-8"))
# "commit" first: the validator's releases_feed.py add reads it (and the
# software ID is keccak-256 of this file's bytes).
facts = {"commit": facts["desktop_commit"], **facts}
for f in facts["windows"]["files"]:
    if f["role"] == "sign":
        p = os.path.join(app_signed, "windows", *f["path"].split("/"))
        f["unsigned_sha256"], f["sha256"], f["size"] = f["sha256"], sha(p), os.path.getsize(p)
if dmg:
    facts["macos"]["dmg"]["unsigned_sha256"] = facts["macos"]["dmg"]["sha256"]
if arm64_dmg:
    facts["macos"]["dmg"]["also_listed_as"] = arm64_dmg
if appimage:
    # Checked in stage 1 to be this build (build_info.py linux).
    with open(os.path.join(linux_inputs, "build-info.linux.json"), encoding="utf-8") as fh:
        lin = json.load(fh)
    with open(os.path.join(linux_inputs, "bundle-facts.linux.txt"), encoding="utf-8") as fh:
        bundled = fh.read().splitlines()
    p = os.path.join(out, appimage)
    facts["linux"] = {
        "appimage": {"name": appimage, "size": os.path.getsize(p), "sha256": sha(p)},
        "signed": False,
        "web_bundle": lin.get("web_bundle"),
        "built_at": lin.get("built_at"),
        "bundle_facts": bundled,
    }
facts["release"] = {
    "files": [{"name": n, "size": os.path.getsize(os.path.join(out, n)), "sha256": sha(os.path.join(out, n))} for n in sorted(x for x in (setup, dmg, arm64_dmg, appimage) if x)],
    "signing_runs": {"app": run_app or None, "installer": run_inst or None},
}
web = facts["web_bundle"]
source = web.get("windows", web)["source"]
facts["source_url"] = "https://github.com/6529-Collections/6529-desktop/tree/" + facts["desktop_commit"]
facts["components_by_installer"] = {
    file["name"]: {
        "sha256": file["sha256"],
        "desktop": facts["desktop_commit"],
        "website": source["website_commit"],
        "website_tree_sha256": source["website_tree_sha256"],
        "next": source["next_version"],
        "node": facts["node"]["version"],
        "core": facts["engine"],
    } for file in facts["release"]["files"]
}
if dry == "1":
    facts["dry_run"] = "NOT SIGNED: a rehearsal of packaging/release-signed.sh"
with open(os.path.join(out, "release.json"), "w", encoding="utf-8", newline="\n") as fh:
    json.dump(facts, fh, indent=2); fh.write("\n")
PY
(cd "$OUT" && sha256sum "$setup_name" ${dmg_name:+"$dmg_name"} ${arm64_dmg:+"$arm64_dmg"} ${appimage:+"$appimage"} release.json | sed 's/ \*/  /' > SHA256SUMS && sha256sum -c SHA256SUMS | sed 's/^/  /')
# --- end of release assembly ---
if [ $dry -eq 1 ]; then
  echo "DRY RUN: nothing in this folder is signed. Never publish it." > "$OUT/DRY-RUN"
  log "DRY RUN done: $OUT (unsigned stand-ins; the dispatches above were printed, not made)"
else
  log "  Authenticode of the setup .exe:"
  mkdir -p "$WORK/final" && cp "$OUT/$setup_name" "$WORK/final/"
  check_authenticode "$WORK/final" || die "the signed setup .exe failed the check above"
  log "done: $OUT. Install it once (packaging/windows/test-install.ps1) and check the installed uninstall.exe is signed (docs/release-checklist.md 4.2)."
  if [ -n "$arm64_dmg" ] && [ "$identity" = production ] && [ "$notarize" = true ]; then
    manifest_sha=$(sha256_of "$OUT/release.json")
    log "  macOS verification pending. Copy release.json and both final disk images to the Mac."
    log "  Before publication run python3 -I packaging/macos/verify_release.py RELEASE_DIR $manifest_sha"
    log "  Keep the result and test first launch on Intel and Apple silicon (docs/release-checklist.md)."
  elif [ -n "$dmg_name" ]; then
    log "  macOS test build only. Do not publish this disk image."
    log "  On a Mac check spctl -a -vv -t open --context context:primary-signature <dmg>."
    log "  Check xcrun stapler validate <dmg> and spctl -a -vv -t exec on the mounted app."
    [ -z "$arm64_dmg" ] || log "  Check lipo -archs on the app's programs and test first launch on Intel."
  fi
  [ -z "$appimage" ] || log "  Linux: $appimage is not signed; start it once on a Linux desktop before publishing (docs/release-checklist.md 4.3a)."
fi
(cd "$OUT" && cat SHA256SUMS)
