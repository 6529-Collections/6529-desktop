#!/usr/bin/env bash
# Builds an unsigned 6529 Desktop NSIS installer for Windows x64 (per-user, no
# admin) from this checkout, a web bundle and a 6529 Core build. Git Bash.
#
#   packaging/build-windows.sh [--production --channel test|stable] [--no-selftest] [--signing-inputs]
#   packaging/build-windows.sh [--production --channel test|stable] [--no-selftest] --from-signed <dir>
#
# Inputs (environment; defaults in brackets):
#   WEB_DIST      web bundle from web/build-web.sh            [<repo>/web-dist]
#   WEB_LAYOUT    fork (build-web.sh, default), website (build-web-main.sh,
#                 e.g. WEB_DIST=<repo>/web-dist-main) or auto
#   ENGINE_OUT    engine/build-engine.sh output (c6529.exe, client-signer.exe,
#                 ENGINE.built at the commit in engine/ENGINE.pin) [<repo>/target/engine]
#   NODE_DIR      optional: an extracted official node-v<ver>-win-x64 folder to
#                 take node.exe from. Default: download the zip from nodejs.org
#                 into $DIST_DIR/cache and verify it against packaging/node.pin.
#   DIST_DIR      where artifacts go                           [<repo>/target/dist]
#   CARGO_TARGET_DIR  Cargo target dir                         [<repo>/target]
#   CARGO_WRAPPER optional command prefix for the build, e.g. a build lock
#                 helper ("<lock> --lane x --").
#
# Identity: by default the DEV identity (io.6529.desktop.dev, product
# "6529 Desktop Dev", link scheme localcore6529), so a test install never
# collides with a production install. --production uses tauri.production.conf.json
# (io.6529.desktop, core6529). Dev builds include the `selftest` feature
# (inert unless DESKTOP_ENGINE_SELFTEST is set); --no-selftest leaves it out.
# Production builds include the `auto-install` feature (with `update-feed`):
# the app checks 6529.io's signed release list and downloads, checks and
# installs newer releases itself (docs/updates.md, section 9), acting only
# when the build itself is signed by 6529. Dev builds leave both out.
# Production builds need the update channel (--channel, or
# DESKTOP_UPDATE_CHANNEL; stable or test): it is compiled in and recorded in
# the build's facts (docs/updates.md, section 2; docs/release-checklist.md,
# 1.2a). There is no default: a release must say which channel it follows.
#
# Output: $DIST_DIR/6529-Desktop[-Dev]_<version>_windows-x64-setup.exe, its
# .sha256 and a .build.json. Nothing is signed or uploaded.
#
# Signing (docs/release-checklist.md; packaging/release-signed.sh runs both):
#   --signing-inputs  after the build, also writes $DIST_DIR/signing-windows/:
#                     windows/<app>.exe (with Tauri's NSIS bundle type already
#                     written into it), windows/engine/*.exe, windows/node/node.exe,
#                     windows/web/<sharp's .node and .dll>,
#                     windows/nsis/uninstall.exe (the uninstaller makensis
#                     built for this installer, taken out through
#                     !uninstfinalize; installer-hooks.nsh), and
#                     build-info.windows.json (packaging/signing/build_info.py):
#                     the files 6529-core's sign-desktop.yml signs (kind app).
#   --from-signed <dir>  no compile: the installer is made again, with
#                     `tauri bundle --no-binary-patching`, around the signed
#                     files in <dir> (the same layout, from a kind app run,
#                     with the build-info.json that went to it). The build in
#                     CARGO_TARGET_DIR must be the one that made the signing
#                     inputs (checked by SHA-256), as must WEB_DIST, ENGINE_OUT,
#                     the installer script (makensis must build the same
#                     uninstaller again; the signed copy replaces it)
#                     and node.exe. The result is what kind installer signs.
set -euo pipefail
. "$(dirname "$0")/lib.sh"

production=0
selftest=1
signing_inputs=0
from_signed=""
channel=""
rehearsal=0
while [ $# -gt 0 ]; do
  case "$1" in
    --production) production=1; selftest=0; shift ;;
    --channel) [ $# -ge 2 ] || die "--channel needs test or stable"; channel="$2"; shift 2 ;;
    --rehearsal) rehearsal=1; shift ;;
    --no-selftest) selftest=0; shift ;;
    --signing-inputs) signing_inputs=1; shift ;;
    --from-signed) [ $# -ge 2 ] || die "--from-signed needs a directory"; from_signed="$2"; shift 2 ;;
    -h | --help) sed -n '2,46p' "$0"; exit 0 ;;
    *) die "unknown argument: $1" ;;
  esac
done
# The update channel the build follows (docs/updates.md, section 2, and
# release checklist 1.2a): required for production builds, never implied.
case "$channel" in
  test | stable) ;;
  "") ;; # DESKTOP_UPDATE_CHANNEL from the environment, checked below
  *) die "--channel must be test or stable (got '$channel')" ;;
esac
if [ -n "$channel" ]; then
  DESKTOP_UPDATE_CHANNEL="$channel"
  export DESKTOP_UPDATE_CHANNEL
fi
# The list address is compiled in (src-tauri/src/updates.rs feed_url). A
# production build always reads 6529.io's list: a stray
# DESKTOP_UPDATE_FEED_URL in the builder's shell is refused. Only a rehearsal
# build (--rehearsal, docs/release-checklist.md 5a) reads another list, and
# it must be a rehearsal version (0.0.900-rehearsal.N).
if [ $rehearsal -eq 1 ]; then
  [ $production -eq 1 ] || die "--rehearsal needs --production (a signed build)"
  [ -n "${DESKTOP_UPDATE_FEED_URL:-}" ] || die "--rehearsal needs DESKTOP_UPDATE_FEED_URL (the rehearsal list)"
  rver="$(sed -n 's/^  "version": "\(.*\)",$/\1/p' "$repo_root/src-tauri/tauri.conf.json" | head -n 1)"
  case "$rver" in
    0.0.900-rehearsal | 0.0.900-rehearsal.*) ;;
    *) die "--rehearsal builds a rehearsal version only (0.0.900-rehearsal.N), not $rver" ;;
  esac
elif [ $production -eq 1 ] && [ -n "${DESKTOP_UPDATE_FEED_URL:-}" ]; then
  die "DESKTOP_UPDATE_FEED_URL is set: production builds read 6529.io's list (unset it, or build --rehearsal)"
fi

clean_path
if [ $production -eq 1 ]; then
  case "${DESKTOP_UPDATE_CHANNEL:-}" in
    stable | test) export DESKTOP_UPDATE_CHANNEL ;;
    *) die "production builds need DESKTOP_UPDATE_CHANNEL=stable or test (the update channel the app follows; docs/release-checklist.md 1.2a)" ;;
  esac
else
  # Dev builds have no update check (no update-feed feature).
  unset DESKTOP_UPDATE_CHANNEL
fi
web="${WEB_DIST:-$repo_root/web-dist}"
engine="${ENGINE_OUT:-$repo_root/target/engine}"
dist="${DIST_DIR:-$repo_root/target/dist}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$repo_root/target}"
CARGO_TARGET_DIR="$(native_path "$CARGO_TARGET_DIR")"

started="$(now)"
check_web "$web"
check_sharp_version "$web"
[ -d "$(web_runtime_dir "$web")/node_modules/@img/sharp-win32-x64" ] \
  || die "web bundle has no @img/sharp-win32-x64 (it must be built on Windows x64)"
# The 6529 Network id and table the host forwards signatures with must be the
# bundled website's (lib.sh check_network_pin), as for macOS and
# packaging/windows/release-build.ps1.
[ $production -eq 0 ] || check_network_pin "$web" "$repo_root"
[ $production -eq 0 ] || check_release_source "$web" check
log "web bundle layout: $(web_layout "$web")"
check_engine "$engine" .exe
if [ -n "${NODE_DIR:-}" ]; then
  node_exe="$NODE_DIR/node.exe"
  log "node: $node_exe (from NODE_DIR; archive checksum not re-checked)"
else
  node_exe="$(fetch_node win-x64 "$dist/cache")"
fi
check_node "$node_exe"

mkdir -p "$dist"
python_cmd="$(find_python)"
build_info() { "$python_cmd" -I "$(native_path "$pkg_dir/signing/build_info.py")" "$@"; }
# The app's program in the target dir (the Cargo binary name).
app_exe_name=desktop-6529.exe
built_exe="$CARGO_TARGET_DIR/release/$app_exe_name"
res_c6529="$engine/c6529.exe"
res_signer="$engine/client-signer.exe"
if [ -n "$from_signed" ]; then
  [ $signing_inputs -eq 0 ] || die "--signing-inputs and --from-signed do not go together"
  [ -n "$python_cmd" ] || die "python is needed for --from-signed"
  facts="$from_signed/build-info.json"
  [ -f "$facts" ] || die "$facts is missing (the build-info.json that went to the signing run)"
  # Each signed file must replace the very file that was sent.
  unsigned_of() {
    "$python_cmd" -I -c 'import json, sys
f = {x["path"]: x for x in json.load(open(sys.argv[1], encoding="utf-8"))["windows"]["files"]}
print(f[sys.argv[2]]["sha256"])' "$(native_path "$facts")" "$1" | tr -d '\r'
  }
  [ "$(sha256_of "$built_exe")" = "$(unsigned_of "$app_exe_name")" ] \
    || die "$built_exe is not the build that was signed (build again with --signing-inputs and sign that)"
  for f in c6529.exe client-signer.exe; do
    [ "$(sha256_of "$engine/$f")" = "$(unsigned_of "engine/$f")" ] || die "$engine/$f is not the file that was signed"
    [ -f "$from_signed/windows/engine/$f" ] || die "no signed windows/engine/$f in $from_signed"
  done
  [ "$(sha256_of "$node_exe")" = "$(unsigned_of node/node.exe)" ] || die "$node_exe is not the node.exe that went to the signing run"
  [ -f "$from_signed/windows/$app_exe_name" ] || die "no signed windows/$app_exe_name in $from_signed"
  signed_channel="$("$python_cmd" -I -c 'import json, sys
print(json.load(open(sys.argv[1], encoding="utf-8")).get("update_channel") or "")' "$(native_path "$facts")" | tr -d '\r')"
  [ "$signed_channel" = "${DESKTOP_UPDATE_CHANNEL:-}" ] \
    || die "the signed build follows update channel '${signed_channel}', this run has DESKTOP_UPDATE_CHANNEL='${DESKTOP_UPDATE_CHANNEL:-}'"
  # The uninstaller: makensis builds it again and must get the very file that
  # was signed (installer-hooks.nsh, swap).
  [ -f "$from_signed/windows/nsis/uninstall.exe" ] || die "no signed windows/nsis/uninstall.exe in $from_signed"
  DESKTOP_UNINSTALLER_MODE=swap
  DESKTOP_UNINSTALLER_UNSIGNED_SHA256="$(unsigned_of nsis/uninstall.exe)"
  DESKTOP_UNINSTALLER_SIGNED="$(cygpath -w "$from_signed/windows/nsis/uninstall.exe")"
  export DESKTOP_UNINSTALLER_UNSIGNED_SHA256 DESKTOP_UNINSTALLER_SIGNED
  # The signed program replaces the build's in the target dir until the
  # installer is made; the build's own comes back afterwards.
  cp "$built_exe" "$built_exe.unsigned"
  cp "$from_signed/windows/$app_exe_name" "$built_exe"
  res_c6529="$from_signed/windows/engine/c6529.exe"
  res_signer="$from_signed/windows/engine/client-signer.exe"
  # The web bundle with the signed native files: hard links into WEB_DIST
  # (which does not change), each signed file put in place of its link.
  signed_web="$dist/stage-windows-web"
  rm -rf "$signed_web"
  cp -al "$web" "$signed_web" 2>/dev/null || cp -a "$web" "$signed_web"
  web_signed_list="$("$python_cmd" -I -c 'import json, sys
for x in json.load(open(sys.argv[1], encoding="utf-8"))["windows"]["files"]:
    if x["path"].startswith("web/"):
        print(x["path"][4:])' "$(native_path "$facts")" | tr -d '\r')"
  while IFS= read -r rel; do
    [ -n "$rel" ] || continue
    [ "$(sha256_of "$signed_web/$rel")" = "$(unsigned_of "web/$rel")" ] || die "WEB_DIST's $rel is not the file that was signed"
    [ -f "$from_signed/windows/web/$rel" ] || die "no signed windows/web/$rel in $from_signed"
    rm -f "$signed_web/$rel"
    cp "$from_signed/windows/web/$rel" "$signed_web/$rel"
  done <<< "$web_signed_list"
  web="$signed_web"
fi

gen="$dist/tauri.packaging.windows.json"
# The web bundle goes in through the installer hook (see
# packaging/windows/installer-hooks.nsh); node and engine are plain resources.
hooks="$(native_path "$pkg_dir/windows/installer-hooks.nsh")"
write_bundle_config "$gen" '["nsis"]' "\"windows\": { \"nsis\": { \"installerHooks\": \"$hooks\" } }" \
  "$node_exe" "node/node.exe" \
  "$res_c6529" "engine/c6529.exe" \
  "$res_signer" "engine/client-signer.exe"

if [ -n "$from_signed" ]; then
  # No compile, and the signed program is not rewritten.
  args=(bundle --bundles nsis --ci --no-binary-patching)
else
  args=(build --bundles nsis --ci)
fi
if [ $production -eq 1 ]; then
  identity=production
  args+=(--config "$(native_path "$repo_root/src-tauri/tauri.production.conf.json")")
  prefix="6529-Desktop"
else
  identity=dev
  args+=(--config "$(native_path "$pkg_dir/tauri.dev.conf.json")")
  prefix="6529-Desktop-Dev"
fi
args+=(--config "$(native_path "$gen")")
[ $selftest -eq 1 ] && args+=(--features selftest)
# Production builds check the signed release list and install their own
# updates (docs/updates.md, sections 2 and 9); dev builds do neither.
if [ $rehearsal -eq 1 ]; then
  args+=(--features rehearsal)
elif [ $production -eq 1 ]; then
  args+=(--features auto-install)
fi

tauri_js="$repo_root/node_modules/@tauri-apps/cli/tauri.js"
if [ ! -f "$tauri_js" ]; then
  log "installing the pinned Tauri CLI (npm ci)"
  (cd "$repo_root" && npm ci --no-audit --no-fund)
fi

# The uninstaller (installer-hooks.nsh, read by makensis at compile time).
uninstaller_capture="$dist/uninstaller-capture"
if [ -z "$from_signed" ]; then
  if [ $signing_inputs -eq 1 ]; then
    DESKTOP_UNINSTALLER_MODE=capture
    rm -rf "$uninstaller_capture"
    DESKTOP_UNINSTALLER_DIR="$(cygpath -w "$uninstaller_capture")"
    export DESKTOP_UNINSTALLER_DIR
  else
    DESKTOP_UNINSTALLER_MODE=none
  fi
fi
DESKTOP_UNINSTALLER_SCRIPT="$(cygpath -w "$pkg_dir/windows/uninstaller-finalize.ps1")"
export DESKTOP_UNINSTALLER_MODE DESKTOP_UNINSTALLER_SCRIPT
log "uninstaller: $DESKTOP_UNINSTALLER_MODE"

# Read by makensis at compile time ($%DESKTOP_PACKAGING_WEB_DIR%).
DESKTOP_PACKAGING_WEB_DIR="$(cygpath -w "$web")"
export DESKTOP_PACKAGING_WEB_DIR
# The longest path inside the install folder, for the installer's path-length
# check (installer-hooks.nsh): web\<longest bundle path>, or the longest of the
# other files. route-cache (written by the server at run time) is not packaged.
web_rel_max="$(cd "$web" && find . -mindepth 1 -not -path '*/route-cache*' | awk '{ l = length($0) - 2; if (l > m) m = l } END { print m + 0 }')"
DESKTOP_PACKAGING_MAX_REL_PATH="$(printf '%s\n' "$(( web_rel_max + 4 ))" 13 24 13 | sort -n | tail -n 1)"
export DESKTOP_PACKAGING_MAX_REL_PATH
log "longest installed path: $DESKTOP_PACKAGING_MAX_REL_PATH characters inside the install folder"
# The default per-user folder is %LOCALAPPDATA%\<product>, e.g.
# C:\Users\<name>\AppData\Local\6529 Desktop Dev: about 45-55 characters.
max_instdir=$(( 240 - DESKTOP_PACKAGING_MAX_REL_PATH - 1 ))
if [ "$max_instdir" -lt 60 ]; then
  log "warning: install folders are limited to $max_instdir characters; the default per-user folder of many users is longer and the installer will refuse it (shorten the bundle's paths)"
fi
log "building ($identity identity, target dir $CARGO_TARGET_DIR)"
(
  cd "$repo_root/src-tauri"
  # shellcheck disable=SC2086
  ${CARGO_WRAPPER:-} node "$(native_path "$tauri_js")" "${args[@]}"
)

version="$(sed -n 's/^  "version": "\(.*\)",$/\1/p' "$repo_root/src-tauri/tauri.conf.json" | head -n 1)"
built="$(ls -t "$CARGO_TARGET_DIR/release/bundle/nsis/"*"_${version}_x64-setup.exe" | head -n 1)"
[ -f "$built" ] || die "no installer found under $CARGO_TARGET_DIR/release/bundle/nsis"
artifact="$dist/${prefix}_${version}_windows-x64-setup.exe"
cp "$built" "$artifact"
printf '%s  %s\n' "$(sha256_of "$artifact")" "$(basename "$artifact")" > "$artifact.sha256"
write_build_info "${artifact%.exe}.build.json" "$identity" "$web" "$("$node_exe" --version | tr -d '\r')" "${DESKTOP_UPDATE_CHANNEL:-}"
log "installer: $artifact ($(du -m "$artifact" | cut -f1) MB) in $(( $(now) - started )) s"

if [ -n "$from_signed" ]; then
  mv -f "$built_exe.unsigned" "$built_exe"
  rm -rf "$signed_web"
fi

if [ $signing_inputs -eq 1 ]; then
  [ -n "$python_cmd" ] || die "python is needed for --signing-inputs"
  sign_dir="$dist/signing-windows"
  rm -rf "$sign_dir"
  mkdir -p "$sign_dir/windows/engine" "$sign_dir/windows/node" "$sign_dir/windows/nsis"
  # The program as the installer holds it: tauri build has written the NSIS
  # bundle type into it, so signing is the last change it sees.
  cp "$built_exe" "$sign_dir/windows/$app_exe_name"
  cp "$engine/c6529.exe" "$engine/client-signer.exe" "$sign_dir/windows/engine/"
  cp "$node_exe" "$sign_dir/windows/node/node.exe"
  [ -f "$uninstaller_capture/uninstall.exe" ] || die "makensis did not hand over the uninstaller (installer-hooks.nsh, !uninstfinalize capture)"
  cp "$uninstaller_capture/uninstall.exe" "$sign_dir/windows/nsis/uninstall.exe"
  # The web server's native files (sharp's addon and libvips), unsigned by their makers.
  native_list="$(cd "$web" && find . -type f \( -iname '*.node' -o -iname '*.dll' -o -iname '*.exe' \) -not -path '*/route-cache/*' | sed 's|^\./||')"
  while IFS= read -r rel; do
    [ -n "$rel" ] || continue
    mkdir -p "$sign_dir/windows/web/$(dirname "$rel")"
    cp "$web/$rel" "$sign_dir/windows/web/$rel"
  done <<< "$native_list"
  build_info windows "$(native_path "$sign_dir")" --version "$version" --identity "$identity" --web "$(native_path "$web")" \
    --channel "${DESKTOP_UPDATE_CHANNEL:-}"
  log "signing inputs: $sign_dir (build-info.windows.json)"
fi
