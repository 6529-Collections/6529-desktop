#!/usr/bin/env bash
# Builds an unsigned 6529 Desktop AppImage for Linux x86_64 from this checkout,
# a web bundle and a 6529 Core build made on Linux. Run on Linux x86_64 (the
# CI workflow .github/workflows/linux.yml runs it on ubuntu-22.04).
#
#   packaging/build-linux.sh [--production --channel test|stable] [--no-selftest] [--release-inputs]
#
# Inputs (environment; defaults in brackets):
#   WEB_DIST      web bundle. The website bundle from the `Web bundle` workflow
#                 (WEB_LAYOUT=website) is built on Linux already; a bundle
#                 built on Windows is fine too: a staged copy gets sharp's
#                 linux-x64 packages (packaging/sharp-platform.sh).  [<repo>/web-dist]
#   WEB_LAYOUT    fork (build-web.sh, default), website (build-web-main.sh,
#                 e.g. WEB_DIST=<repo>/web-dist-main) or auto
#   ENGINE_OUT    engine/build-engine.sh output built on Linux x86_64 (c6529,
#                 client-signer, ENGINE.built at engine/ENGINE.pin) [<repo>/target/engine]
#   NODE_DIR      optional: an extracted official node-v<ver>-linux-x64 folder
#                 to take bin/node from. Default: download the tarball from
#                 nodejs.org into $DIST_DIR/cache, verified against node.pin.
#   DIST_DIR      where artifacts go                             [<repo>/target/dist]
#   CARGO_TARGET_DIR  Cargo target dir                           [<repo>/target]
#
# Identity and selftest: as in build-windows.sh (dev identity
# io.6529.desktop.dev, "6529 Desktop Dev", localcore6529 unless --production).
#
# Updates: production builds compile `update-feed`: the app checks 6529.io's
# signed release list and announces a newer release with its download page
# (docs/updates.md, sections 2 and 6). They do not compile `auto-install`:
# Linux has no install step yet (src-tauri/src/updates/auto/policy.rs knows no
# Linux installer), getInfo().supportsInAppUpdates is false, and the website's
# update notice then offers the download page instead of Download. Production
# builds need the update channel (--channel or DESKTOP_UPDATE_CHANNEL), as on
# Windows and macOS. There is no --rehearsal on Linux.
#
# Format: AppImage (docs/packaging.md, "Linux"): per-user, no root, one file,
# WebKitGTK and GStreamer bundled (bundleMediaFramework) so media playback does
# not depend on the distribution's codec packages. glibc floor: the build
# machine's (2.35 on ubuntu-22.04). Linux has no OS code signature; the file's
# SHA-256 (SHA256SUMS, the signed release list) is its check.
#
# Output: $DIST_DIR/6529-Desktop[-Dev]_<version>_linux-x86_64.AppImage (+ .sha256,
# .build.json, and .tools.txt: the bundled WebKitGTK/GStreamer package versions
# and the SHA-256 of the AppImage tools the Tauri CLI downloaded, which this
# repository does not pin). Nothing is signed or uploaded.
#
# --release-inputs: also writes $DIST_DIR/release-linux/: linux/<the AppImage>,
# <the AppImage>.sha256 (its SHA-256 as built here, which release-signed.sh
# checks it against), build-info.linux.json and bundle-facts.linux.txt, the
# Linux part of a release folder.
set -euo pipefail
. "$(dirname "$0")/lib.sh"

production=0
selftest=1
release_inputs=0
channel=""
while [ $# -gt 0 ]; do
  case "$1" in
    --production) production=1; selftest=0; shift ;;
    --channel) [ $# -ge 2 ] || die "--channel needs test or stable"; channel="$2"; shift 2 ;;
    --no-selftest) selftest=0; shift ;;
    --release-inputs) release_inputs=1; shift ;;
    --rehearsal) die "--rehearsal is not supported on Linux (no automatic install there)" ;;
    -h | --help) sed -n '2,48p' "$0"; exit 0 ;;
    *) die "unknown argument: $1" ;;
  esac
done
case "$channel" in
  test | stable) ;;
  "") ;; # DESKTOP_UPDATE_CHANNEL from the environment, checked below
  *) die "--channel must be test or stable (got '$channel')" ;;
esac
if [ -n "$channel" ]; then
  DESKTOP_UPDATE_CHANNEL="$channel"
  export DESKTOP_UPDATE_CHANNEL
fi
# The list address is compiled in (src-tauri/src/updates.rs feed_url): a
# production build always reads 6529.io's list.
if [ $production -eq 1 ] && [ -n "${DESKTOP_UPDATE_FEED_URL:-}" ]; then
  die "DESKTOP_UPDATE_FEED_URL is set: production builds read 6529.io's list (unset it)"
fi
[ "$(uname -s)" = Linux ] || die "run this on Linux"
[ "$(uname -m)" = x86_64 ] || die "run this on x86_64 (got $(uname -m))"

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
target=x86_64-unknown-linux-gnu

started="$(now)"
check_web "$web"
log "web bundle layout: $(web_layout "$web")"
[ $production -eq 0 ] || check_network_pin "$web" "$repo_root"
[ $production -eq 0 ] || check_release_source "$web" original
check_engine "$engine" ""
if [ -n "${NODE_DIR:-}" ]; then
  node_bin="$NODE_DIR/bin/node"
  log "node: $node_bin (from NODE_DIR; archive checksum not re-checked)"
else
  node_bin="$(fetch_node linux-x64 "$dist/cache")"
fi
check_node "$node_bin"
for bin in "$node_bin" "$engine/c6529" "$engine/client-signer"; do
  file -L "$bin" | grep -q 'ELF 64-bit.*x86-64' || die "$bin is not a Linux x86-64 binary"
done

# Stage the web bundle with this platform's sharp (the original is never changed).
stage="$dist/stage-linux"
rm -rf "$stage"
mkdir -p "$stage"
log "staging the web bundle"
cp -a --reflink=auto "$web" "$stage/web"
PATH="$(dirname "$node_bin"):$PATH" bash "$pkg_dir/sharp-platform.sh" "$stage/web" linux-x64 "$node_bin" "$dist/cache"

gen="$dist/tauri.packaging.linux.json"
write_bundle_config "$gen" '["appimage"]' '"linux": { "appimage": { "bundleMediaFramework": true } }' \
  "$stage/web/" "web/" \
  "$node_bin" "node/bin/node" \
  "$engine/c6529" "engine/c6529" \
  "$engine/client-signer" "engine/client-signer"

args=(build --target "$target" --bundles appimage --ci)
if [ $production -eq 1 ]; then
  identity=production
  args+=(--config "$repo_root/src-tauri/tauri.production.conf.json")
  prefix="6529-Desktop"; product="6529 Desktop"; bin_name=desktop-6529
else
  identity=dev
  # The dev binary has its own name on Linux (desktop-6529-dev), so a dev
  # AppImage is told apart from a production one by name.
  args+=(--config "$pkg_dir/tauri.dev.conf.json" --config "$pkg_dir/linux/tauri.dev.linux.conf.json")
  prefix="6529-Desktop-Dev"; product="6529 Desktop Dev"; bin_name=desktop-6529-dev
fi
args+=(--config "$gen")
features=()
[ $selftest -eq 1 ] && features+=(selftest)
# Production: check the signed release list and announce releases; no
# automatic install on Linux (see the header).
[ $production -eq 1 ] && features+=(update-feed)
[ ${#features[@]} -eq 0 ] || args+=(--features "$(IFS=,; echo "${features[*]}")")

tauri_js="$repo_root/node_modules/@tauri-apps/cli/tauri.js"
if [ ! -f "$tauri_js" ]; then
  log "installing the pinned Tauri CLI (npm ci)"
  (cd "$repo_root" && npm ci --no-audit --no-fund)
fi

# The GStreamer plugins to bundle: the build machine's, without those that
# reach libsoup 2 (souphttpsrc; webrtc/nice through GUPnP and GSSDP), which
# would abort WebKit's libsoup 3 web process (packaging/linux/libsoup2.sh).
# linuxdeploy is also asked not to copy those libraries.
GSTREAMER_PLUGINS_DIR="$(bash "$pkg_dir/linux/libsoup2.sh" plugins-dir "$dist/gst-plugins")"
LINUXDEPLOY_EXCLUDED_LIBRARIES='libsoup-2.4.so*;libgupnp-1.2.so*;libgupnp-igd-1.0.so*;libgssdp-1.2.so*'
export GSTREAMER_PLUGINS_DIR LINUXDEPLOY_EXCLUDED_LIBRARIES

log "building ($identity identity, target dir $CARGO_TARGET_DIR)"
# The AppImage tools Tauri downloads are AppImages themselves: run them
# without FUSE (CI runners and containers have none).
(cd "$repo_root/src-tauri" && APPIMAGE_EXTRACT_AND_RUN=1 node "$tauri_js" "${args[@]}")

version="$(sed -n 's/^  "version": "\(.*\)",$/\1/p' "$repo_root/src-tauri/tauri.conf.json" | head -n 1)"
bundle_dir="$CARGO_TARGET_DIR/$target/release/bundle"
appimage="$(ls -t "$bundle_dir/appimage/"*"_${version}_amd64.AppImage" 2>/dev/null | head -n 1)"
[ -f "$appimage" ] || die "no AppImage under $bundle_dir/appimage"

log "checking the AppImage"
check="$dist/check-linux"
rm -rf "$check"
mkdir -p "$check"
(cd "$check" && "$appimage" --appimage-extract >/dev/null)
# If linuxdeploy brought libsoup 2 (or GUPnP/GSSDP) in anyway, take them and
# whatever links them out of the AppImage; the strict check below still runs.
if ! bash "$pkg_dir/linux/libsoup2.sh" check "$check/squashfs-root" 2>/dev/null; then
  log "libsoup 2 came in with the bundle: using the fallback (packaging/linux/libsoup2.sh strip)"
  bash "$pkg_dir/linux/libsoup2.sh" strip "$appimage"
  rm -rf "$check/squashfs-root"
  (cd "$check" && "$appimage" --appimage-extract >/dev/null)
fi
# Tauri's resource dir on Linux is usr/lib/<product name> (tauri-utils
# resource_dir_from); expected here: usr/lib/$product.
res="$check/squashfs-root/usr/lib/$product"
if [ ! -f "$res/web/server.js" ]; then
  found="$(find "$check/squashfs-root/usr/lib" -maxdepth 3 -path '*/web/server.js' | head -n 1)"
  die "release layout: no usr/lib/$product/web/server.js in the AppImage${found:+ (found ${found#"$check/squashfs-root/"})}"
fi
for f in web/server.js node/bin/node engine/c6529 engine/client-signer; do
  [ -e "$res/$f" ] || die "release layout: $f is missing in the AppImage (looked under usr/lib/$product)"
done
[ -x "$check/squashfs-root/usr/bin/$bin_name" ] || die "the AppImage has no usr/bin/$bin_name"
"$res/node/bin/node" --version | grep -qx "v$(pin_value "$pkg_dir/node.pin" version)" \
  || die "the bundled node does not run or is not the pinned version"
"$res/engine/c6529" --version | grep -q '^c6529 ' || die "the bundled c6529 does not run"
desktop_file="$(ls "$check/squashfs-root/"*.desktop | head -n 1)"
log "  desktop entry: $(basename "$desktop_file")"
grep -E '^(Name|Exec|MimeType|Categories)=' "$desktop_file" | sed 's/^/[packaging]   /'
gst="$(find "$check/squashfs-root" -path '*gstreamer-1.0*' -name '*.so' | wc -l)"
log "  GStreamer plugins bundled: $gst"
[ "$gst" -gt 0 ] || die "no GStreamer plugins in the AppImage (bundleMediaFramework)"
[ -x "$check/squashfs-root/usr/lib/gstreamer1.0/gstreamer-1.0/gst-plugin-scanner" ] \
  || die "no GStreamer plugin scanner in the AppImage (plugins would load inside the web process)"
bash "$pkg_dir/linux/libsoup2.sh" check "$check/squashfs-root" \
  || die "libsoup 2, GUPnP or GSSDP is in the AppImage (above): WebKit's web process would abort on media"
rm -rf "$check"

artifact="$dist/${prefix}_${version}_linux-x86_64.AppImage"
cp "$appimage" "$artifact"
chmod 755 "$artifact"
printf '%s  %s\n' "$(sha256_of "$artifact")" "$(basename "$artifact")" > "$artifact.sha256"
write_build_info "${artifact%.AppImage}.build.json" "$identity" "$web" "$("$node_bin" --version)" "${DESKTOP_UPDATE_CHANNEL:-}"
# Not pinned here: the bundled WebKitGTK/GStreamer packages and the AppImage
# tools the Tauri CLI downloaded. Recorded next to the artifact.
bash "$pkg_dir/linux/bundle-facts.sh" "${artifact%.AppImage}.tools.txt" "$dist/gst-plugins.left-out.txt"
if [ $release_inputs -eq 1 ]; then
  rel="$dist/release-linux"
  rm -rf "$rel"
  mkdir -p "$rel/linux"
  cp "$artifact" "$rel/linux/"
  cp "$artifact.sha256" "$rel/"
  cp "${artifact%.AppImage}.build.json" "$rel/build-info.linux.json"
  cp "${artifact%.AppImage}.tools.txt" "$rel/bundle-facts.linux.txt"
  log "release inputs: $rel"
  log "  $(cat "$rel/$(basename "$artifact").sha256")"
fi
rm -rf "$stage"
log "AppImage: $artifact ($(du -m "$artifact" | cut -f1) MB) in $(( $(now) - started )) s"
