#!/usr/bin/env bash
# Builds an ad-hoc signed (not notarised) 6529 Desktop .app and .dmg for macOS
# from this checkout, a web bundle and a 6529 Core build. Run on a Mac.
#
#   packaging/build-macos.sh [--arch universal|arm64] [--production --channel test|stable]
#                            [--no-selftest] [--signing-inputs]
#
# --arch universal (default; releases from 0.1.0-rc.6 on, decisions D252 and
# D256): one app for Apple silicon and Intel Macs. The host is built for
# universal-apple-darwin (both rustup targets: aarch64-apple-darwin,
# x86_64-apple-darwin), node is the pinned darwin-arm64 and darwin-x64 builds
# joined with lipo, the engine must be universal (ENGINE_UNIVERSAL=1
# engine/build-engine.sh) and the web bundle gets sharp for both CPUs.
# --arch arm64: Apple silicon only, as up to 0.1.0-rc.5: test builds only
# (quicker); --production refuses it.
#
# Inputs (environment; defaults in brackets):
#   WEB_DIST      web bundle from web/build-web.sh. A bundle built on Windows is
#                 fine: a staged copy gets sharp's darwin packages
#                 (packaging/sharp-platform.sh).                [<repo>/web-dist]
#   WEB_LAYOUT    fork (build-web.sh, default), website (build-web-main.sh,
#                 e.g. WEB_DIST=<repo>/web-dist-main) or auto
#   ENGINE_OUT    engine/build-engine.sh output built on this Mac (c6529,
#                 client-signer, ENGINE.built at engine/ENGINE.pin; universal
#                 for --arch universal)                          [<repo>/target/engine]
#   NODE_DIR      optional: an extracted node folder to take bin/node from (an
#                 official node-v<ver>-darwin-arm64 folder, or for --arch
#                 universal one whose bin/node holds arm64 and x86_64). Default:
#                 download the tarballs from nodejs.org into $DIST_DIR/cache,
#                 verified against node.pin.
#   DIST_DIR      where artifacts go                             [<repo>/target/dist]
#   CARGO_TARGET_DIR  Cargo target dir                           [<repo>/target]
#
# Identity, selftest, update-feed, DESKTOP_UPDATE_CHANNEL (required for
# --production): as in build-windows.sh (dev identity io.6529.desktop.dev,
# "6529 Desktop Dev", localcore6529 unless --production).
#
# Output: $DIST_DIR/6529-Desktop[-Dev]_<version>_macos-universal.dmg
# (_macos-arm64.dmg for --arch arm64) (+ .sha256, .build.json) and the .app
# next to it. Signed ad hoc (codesign -s -) only. The executable, node, c6529
# and client-signer must hold the build's CPUs, and no Mach-O file in the app
# may declare a newer minimum macOS than LSMinimumSystemVersion
# (packaging/macos/macho.py; Node 24 declares 13.5).
#
# --signing-inputs: also writes $DIST_DIR/signing-macos/: macos/<the .dmg>
# and build-info.macos.json (packaging/signing/build_info.py), what 6529-core's
# sign-desktop.yml signs (kind app). Copy that folder to the machine that runs
# packaging/release-signed.sh.
set -euo pipefail
. "$(dirname "$0")/lib.sh"

production=0
selftest=1
signing_inputs=0
channel=""
rehearsal=0
mac_arch=universal
while [ $# -gt 0 ]; do
  case "$1" in
    --arch) [ $# -ge 2 ] || die "--arch needs universal or arm64"; mac_arch="$2"; shift 2 ;;
    --production) production=1; selftest=0; shift ;;
    --channel) [ $# -ge 2 ] || die "--channel needs test or stable"; channel="$2"; shift 2 ;;
    --rehearsal) rehearsal=1; shift ;;
    --no-selftest) selftest=0; shift ;;
    --signing-inputs) signing_inputs=1; shift ;;
    -h | --help) sed -n '2,48p' "$0"; exit 0 ;;
    *) die "unknown argument: $1" ;;
  esac
done
# The CPUs the app runs on: Tauri's target, sharp's platforms, the slices
# every program file must hold, the bundler's and the release's DMG names.
case "$mac_arch" in
  universal)
    target=universal-apple-darwin; sharp_platforms=darwin-arm64,darwin-x64
    cpus="arm64 x86_64"; tauri_dmg_arch=universal ;;
  arm64)
    target=aarch64-apple-darwin; sharp_platforms=darwin-arm64
    cpus="arm64"; tauri_dmg_arch=aarch64 ;;
  *) die "--arch must be universal or arm64 (got '$mac_arch')" ;;
esac
# Releases are universal from 0.1.0-rc.6 on: an Apple silicon only release
# leaves Intel Macs with no installer, and releases-feed.sh add refuses it
# (packaging/signing/releases_feed.py check_mac_names). An older release is
# rebuilt from its own tag, with that tag's script.
if [ $production -eq 1 ] && [ "$mac_arch" != universal ]; then
  die "--production builds are universal (--arch $mac_arch is for test builds only)"
fi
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
[ "$(uname -s)" = Darwin ] || die "run this on macOS"

clean_path
if [ $production -eq 1 ]; then
  case "${DESKTOP_UPDATE_CHANNEL:-}" in
    stable | test) export DESKTOP_UPDATE_CHANNEL ;;
    *) die "production builds need DESKTOP_UPDATE_CHANNEL=stable or test (the update channel the app follows; docs/release-checklist.md 1.2a)" ;;
  esac
else
  unset DESKTOP_UPDATE_CHANNEL
fi
web="${WEB_DIST:-$repo_root/web-dist}"
engine="${ENGINE_OUT:-$repo_root/target/engine}"
dist="${DIST_DIR:-$repo_root/target/dist}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$repo_root/target}"

# Every slice in $cpus, or die (lipo reads thin and universal files alike).
has_cpus() { # <file>
  # shellcheck disable=SC2086 # $cpus is a list of words
  lipo "$1" -verify_arch $cpus 2>/dev/null || die "$1 does not hold $cpus ($(lipo -archs "$1" 2>/dev/null || echo 'not a Mach-O file'))"
}

if [ "$mac_arch" = universal ] && command -v rustup >/dev/null 2>&1; then
  installed="$(cd "$repo_root/src-tauri" && rustup target list --installed)"
  for t in aarch64-apple-darwin x86_64-apple-darwin; do
    printf '%s\n' "$installed" | grep -qx "$t" || die "--arch universal needs the rustup target $t (rustup target add $t)"
  done
fi

started="$(now)"
log "architecture: $mac_arch ($cpus), target $target"
check_web "$web"
log "web bundle layout: $(web_layout "$web")"
[ $production -eq 0 ] || check_network_pin "$web" "$repo_root"
[ $production -eq 0 ] || check_release_source "$web" original
check_engine "$engine" ""
if [ -n "${NODE_DIR:-}" ]; then
  node_bin="$NODE_DIR/bin/node"
  log "node: $node_bin (from NODE_DIR; archive checksum not re-checked)"
elif [ "$mac_arch" = universal ]; then
  # The two official builds, each checked against node.pin, joined into one
  # file; each slice stays byte for byte the official one.
  node_arm64="$(fetch_node darwin-arm64 "$dist/cache")"
  node_x64="$(fetch_node darwin-x64 "$dist/cache")"
  node_bin="$dist/cache/node-v$(pin_value "$pkg_dir/node.pin" version)-darwin-universal/bin/node"
  mkdir -p "$(dirname "$node_bin")"
  rm -f "$node_bin" "$node_bin.part"
  lipo -create -output "$node_bin.part" "$node_arm64" "$node_x64"
  mv "$node_bin.part" "$node_bin"
  log "node: $node_bin (lipo of the pinned darwin-arm64 and darwin-x64 builds)"
else
  node_bin="$(fetch_node darwin-arm64 "$dist/cache")"
fi
check_node "$node_bin"
for f in "$node_bin" "$engine/c6529" "$engine/client-signer"; do has_cpus "$f"; done
# Each slice that this Mac can run reports the pinned version (x86_64 on
# Apple silicon needs Rosetta 2; check_node above ran the native one).
for cpu in $cpus; do
  if arch "-$cpu" /usr/bin/true 2>/dev/null; then
    check_node_cmd="$(arch "-$cpu" "$node_bin" --version 2>/dev/null | tr -d '\r')"
    [ "$check_node_cmd" = "v$(pin_value "$pkg_dir/node.pin" version)" ] || die "node's $cpu slice reports '$check_node_cmd'"
    log "node $cpu slice: $check_node_cmd"
  else
    log "node $cpu slice: not run here (this Mac cannot run $cpu code; Rosetta 2 runs x86_64 on Apple silicon)"
  fi
done

# Stage the web bundle (APFS clone when possible) with this platform's sharp.
stage="$dist/stage-macos"
rm -rf "$stage"
mkdir -p "$stage"
log "staging the web bundle"
cp -Rc "$web" "$stage/web" 2>/dev/null || cp -R "$web" "$stage/web"
PATH="$(dirname "$node_bin"):$PATH" bash "$pkg_dir/sharp-platform.sh" "$stage/web" "$sharp_platforms" "$node_bin" "$dist/cache"

gen="$dist/tauri.packaging.macos.json"
write_bundle_config "$gen" '["app", "dmg"]' '"macOS": { "signingIdentity": "-" }' \
  "$stage/web/" "web/" \
  "$node_bin" "node/bin/node" \
  "$engine/c6529" "engine/c6529" \
  "$engine/client-signer" "engine/client-signer"

args=(build --target "$target" --bundles app,dmg --ci)
if [ $production -eq 1 ]; then
  identity=production
  args+=(--config "$repo_root/src-tauri/tauri.production.conf.json")
  prefix="6529-Desktop"; app_name="6529 Desktop"
else
  identity=dev
  args+=(--config "$pkg_dir/tauri.dev.conf.json")
  prefix="6529-Desktop-Dev"; app_name="6529 Desktop Dev"
fi
args+=(--config "$gen")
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

log "building ($identity identity, target dir $CARGO_TARGET_DIR)"
# CI=true: the DMG step skips its Finder (AppleScript) window layout.
(cd "$repo_root/src-tauri" && CI=true node "$tauri_js" "${args[@]}")

version="$(sed -n 's/^  "version": "\(.*\)",$/\1/p' "$repo_root/src-tauri/tauri.conf.json" | head -n 1)"
bundle_dir="$CARGO_TARGET_DIR/$target/release/bundle"
app="$bundle_dir/macos/$app_name.app"
dmg="$(ls -t "$bundle_dir/dmg/"*"_${version}_${tauri_dmg_arch}.dmg" | head -n 1)"
[ -d "$app" ] || die "no app at $app"
[ -f "$dmg" ] || die "no dmg under $bundle_dir/dmg"

log "checking the bundle"
codesign --verify --deep --strict "$app"
codesign -dv "$app" 2>&1 | grep -E '^(Identifier|Signature|TeamIdentifier)' | sed 's/^/[packaging]   /'
plist="$app/Contents/Info.plist"
for key in CFBundleIdentifier LSMinimumSystemVersion CFBundleURLTypes.0.CFBundleURLSchemes.0; do
  printf '[packaging]   %s = %s\n' "$key" "$(plutil -extract "$key" raw -o - "$plist" 2>/dev/null || echo MISSING)"
done
res="$app/Contents/Resources"
for f in web/server.js node/bin/node engine/c6529 engine/client-signer; do
  [ -e "$res/$f" ] || die "release layout: $f is missing in the app"
done
check_node "$res/node/bin/node"
# The four programs hold every CPU of the build.
app_min="$(plutil -extract LSMinimumSystemVersion raw -o - "$plist")"
exe="$app/Contents/MacOS/$(plutil -extract CFBundleExecutable raw -o - "$plist")"
for f in "$exe" "$res/node/bin/node" "$res/engine/c6529" "$res/engine/client-signer"; do
  has_cpus "$f"
  log "  ${f#"$app/"}: $(lipo -archs "$f")"
done
# Every Mach-O file in the app (the programs, sharp's addon and libraries:
# what sign-desktop.yml signs) declares a minimum macOS at or below the app's
# own, so macOS never opens the app where one of its parts declares it does
# not support the system.
log "  minimum macOS of every Mach-O file, against LSMinimumSystemVersion $app_min:"
python3 -I "$pkg_dir/macos/macho.py" check "$app" "$app_min" > "$dist/macho-check.txt" \
  || { sed 's/^/[packaging]   /' "$dist/macho-check.txt"; die "packaging/macos/macho.py refused the app ($(grep -c '^REFUSED ' "$dist/macho-check.txt") REFUSED line(s) above say which file and why; for a minimum above $app_min, raise bundle.macOS.minimumSystemVersion)"; }
sed 's/^/[packaging]     /' "$dist/macho-check.txt"
rm -f "$dist/macho-check.txt"
img="$(web_runtime_dir "$res/web")/node_modules/@img"
for p in ${sharp_platforms//,/ }; do
  if [ ! -d "$img/sharp-$p" ] || [ ! -d "$img/sharp-libvips-$p" ]; then die "the app's web bundle lacks sharp for $p"; fi
done

artifact="$dist/${prefix}_${version}_macos-${mac_arch}.dmg"
cp "$dmg" "$artifact"
rm -rf "$dist/$app_name.app"
cp -R "$app" "$dist/$app_name.app"
printf '%s  %s\n' "$(sha256_of "$artifact")" "$(basename "$artifact")" > "$artifact.sha256"
write_build_info "${artifact%.dmg}.build.json" "$identity" "$web" "$("$node_bin" --version)" "${DESKTOP_UPDATE_CHANNEL:-}"
if [ $signing_inputs -eq 1 ]; then
  sign_dir="$dist/signing-macos"
  rm -rf "$sign_dir"
  mkdir -p "$sign_dir/macos"
  cp "$artifact" "$sign_dir/macos/"
  # The web bundle as the app holds it (with the darwin sharp packages).
  python3 -I "$pkg_dir/signing/build_info.py" macos "$sign_dir" --version "$version" --identity "$identity" --web "$stage/web" \
    --channel "${DESKTOP_UPDATE_CHANNEL:-}"
  log "signing inputs: $sign_dir (build-info.macos.json)"
fi
rm -rf "$stage"
log "dmg: $artifact ($(du -m "$artifact" | cut -f1) MB), app $(dir_size_mb "$dist/$app_name.app") MB, in $(( $(now) - started )) s"
