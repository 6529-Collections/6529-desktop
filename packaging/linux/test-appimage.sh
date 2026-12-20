#!/usr/bin/env bash
# Builds a test AppImage of 6529 Desktop and runs it on a virtual display: what
# can be checked on Linux without a desktop session, a GPU or a sound card.
#
#   packaging/linux/test-appimage.sh [--appimage <file>]
#
# Without --appimage it builds one first: a debug build (so the page
# self-tests run, DESKTOP_SELFTEST_PAGE), dev identity, the `selftest`
# feature, the fake web (dev/fake-web) as the web bundle and the pinned Node
# runtime, no engine, WebKitGTK and GStreamer bundled as in a release
# (bundleMediaFramework). With --appimage it tests that file (for example a
# build-linux.sh AppImage of the real web bundle): then only the layout,
# start-up and deep-link checks run, since release builds have no page
# self-tests, and the start-up check needs the `selftest` feature (dev builds
# have it).
#
# Run it inside a display and a session bus:
#   xvfb-run -a dbus-run-session -- packaging/linux/test-appimage.sh
# Needs ffmpeg (sample media), xdotool (the real click), xdg-utils and
# desktop-file-utils (links, deep links), PulseAudio (sound for playback),
# squashfs-tools (only if the libsoup 2 fallback has to run).
#
# Checks (each start gets its own HOME and XDG folders; the app is stopped
# with SIGTERM after each; a failed check prints the end of the app's output
# and host log):
#   layout     the bundle has usr/bin/desktop-6529[-dev], the web bundle, node
#              (runs, pinned version), GStreamer plugins and their scanner,
#              and nothing that is or links libsoup 2, GUPnP or GSSDP (WebKit
#              uses libsoup 3; both in one process abort it)
#   startup    DESKTOP_ENGINE_SELFTEST=1: the app origin loads with window.api
#              (engine absent in the test build: reported, not failed)
#   deep links two starts with the same HOME and different APPIMAGE paths: the
#              handler file (<identifier>-handler.desktop) names the scheme and
#              follows the AppImage to its new path
#   frames     /frames.html?then-navigate=1: frames load in place, no frame
#              has the bridge or can call a command, a top-level external
#              navigation leaves the page and goes to the browser (window.rs
#              frames_linux)
#   browser    the links the frames test sends out reach a stand-in browser
#              (the default http(s) handler in the test HOME), started in the
#              home folder, whose environment holds nothing of the AppImage's
#              (APPDIR, its paths, GDK_BACKEND=x11, the hook's GTK theme, the
#              GStreamer registry settings); only names are printed
#   links      /links.html?real=1 and a real click (xdotool): target=_blank on
#              the app origin loads in the main window
#   media      /media.html: H.264, AAC, VP8, VP9, Opus, MP3 and WAV decoders;
#              a generated WAV and sample MP4 (H.264/AAC), WebM (VP9/Opus) and
#              M4A (AAC) files (made with ffmpeg) reach "playing" and advance;
#              the web process does not die (no libsoup error, no failed
#              plugin scanner); WebRTC is reported; getInfo().supportsCalls
#              is false
#   bridge     /bridge-selftest.html: every bridge method (reported)
#
# Env: DIST_DIR [<repo>/target/dist], CARGO_TARGET_DIR [<repo>/target],
# TEST_TIMEOUT seconds per start [150].
set -euo pipefail
. "$(dirname "$0")/../lib.sh"

appimage=""
while [ $# -gt 0 ]; do
  case "$1" in
    --appimage) [ $# -ge 2 ] || die "--appimage needs a file"; appimage="$2"; shift 2 ;;
    -h | --help) sed -n '2,55p' "$0"; exit 0 ;;
    *) die "unknown argument: $1" ;;
  esac
done
[ "$(uname -s)" = Linux ] || die "run this on Linux"
[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ] || die "no display: run it under xvfb-run"
[ -n "${DBUS_SESSION_BUS_ADDRESS:-}" ] || die "no session bus: run it under dbus-run-session"

clean_path
dist="${DIST_DIR:-$repo_root/target/dist}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$repo_root/target}"
timeout_s="${TEST_TIMEOUT:-150}"
target=x86_64-unknown-linux-gnu
failures=0
mkdir -p "$dist"

if [ -z "$appimage" ]; then
  node_bin="$(fetch_node linux-x64 "$dist/cache")"
  check_node "$node_bin"
  # The fake web, plus sample media for /media.html: 4 s of test picture and
  # tone as H.264/AAC (MP4), VP9/Opus (WebM) and AAC (M4A).
  fake="$dist/fake-web-stage"
  rm -rf "$fake"
  cp -a "$repo_root/dev/fake-web" "$fake"
  mkdir -p "$fake/media"
  command -v ffmpeg >/dev/null 2>&1 || die "ffmpeg is needed for the sample media (apt install ffmpeg)"
  ff() { ffmpeg -hide_banner -loglevel error -y "$@"; }
  pic=(-f lavfi -i testsrc=duration=4:size=320x240:rate=25)
  tone=(-f lavfi -i sine=frequency=440:duration=4)
  ff "${pic[@]}" "${tone[@]}" -c:v libx264 -profile:v baseline -pix_fmt yuv420p -c:a aac -b:a 96k \
    -shortest -movflags +faststart "$fake/media/sample.mp4"
  ff "${pic[@]}" "${tone[@]}" -c:v libvpx-vp9 -b:v 300k -c:a libopus -shortest "$fake/media/sample.webm"
  ff "${tone[@]}" -c:a aac -b:a 96k -movflags +faststart "$fake/media/sample.m4a"
  # Every GStreamer plugin but those that reach libsoup 2 (souphttpsrc;
  # webrtc/nice through GUPnP and GSSDP), and linuxdeploy asked not to copy
  # those libraries (packaging/linux/libsoup2.sh), as build-linux.sh does.
  GSTREAMER_PLUGINS_DIR="$(bash "$pkg_dir/linux/libsoup2.sh" plugins-dir "$dist/gst-plugins")"
  LINUXDEPLOY_EXCLUDED_LIBRARIES='libsoup-2.4.so*;libgupnp-1.2.so*;libgupnp-igd-1.0.so*;libgssdp-1.2.so*'
  export GSTREAMER_PLUGINS_DIR LINUXDEPLOY_EXCLUDED_LIBRARIES
  gen="$dist/tauri.test-appimage.json"
  write_bundle_config "$gen" '["appimage"]' '"linux": { "appimage": { "bundleMediaFramework": true } }' \
    "$fake/" "web/" \
    "$node_bin" "node/bin/node"
  tauri_js="$repo_root/node_modules/@tauri-apps/cli/tauri.js"
  if [ ! -f "$tauri_js" ]; then
    log "installing the pinned Tauri CLI (npm ci)"
    (cd "$repo_root" && npm ci --no-audit --no-fund)
  fi
  log "building the test AppImage (debug, dev identity, fake web, no engine)"
  (cd "$repo_root/src-tauri" && APPIMAGE_EXTRACT_AND_RUN=1 node "$tauri_js" build --debug --ci \
    --target "$target" --bundles appimage --features selftest \
    --config "$pkg_dir/tauri.dev.conf.json" --config "$pkg_dir/linux/tauri.dev.linux.conf.json" \
    --config "$gen")
  appimage="$(find "$CARGO_TARGET_DIR/$target/debug/bundle/appimage" -maxdepth 1 -name '*.AppImage' -print | head -n 1)"
  page_tests=1
else
  page_tests=0
fi
[ -f "$appimage" ] || die "no AppImage: $appimage"
appimage="$(cd "$(dirname "$appimage")" && pwd)/$(basename "$appimage")"
log "AppImage: $appimage ($(du -m "$appimage" | cut -f1) MB)"

work="$dist/test-appimage"
rm -rf "$work"
mkdir -p "$work"
(cd "$work" && "$appimage" --appimage-extract >/dev/null)
root="$work/squashfs-root"
# The test build gets the same fallback as build-linux.sh when linuxdeploy
# brought libsoup 2 (or GUPnP/GSSDP) in anyway; a given --appimage is only
# checked. The strict layout check below runs either way.
if [ $page_tests -eq 1 ] && ! bash "$pkg_dir/linux/libsoup2.sh" check "$root" 2>/dev/null; then
  log "libsoup 2 came in with the bundle: using the fallback (packaging/linux/libsoup2.sh strip)"
  bash "$pkg_dir/linux/libsoup2.sh" strip "$appimage"
  rm -rf "$root"
  (cd "$work" && "$appimage" --appimage-extract >/dev/null)
fi
left_out_list=""
[ $page_tests -eq 1 ] && left_out_list="$dist/gst-plugins.left-out.txt"
bash "$pkg_dir/linux/bundle-facts.sh" "$work/bundle-facts.txt" "$left_out_list"
sed "s/^/[packaging]   /" "$work/bundle-facts.txt"
# <resources> is usr/lib/<product name>: "6529 Desktop Dev" or "6529 Desktop".
server_js="$(find "$root/usr/lib" -maxdepth 3 -path '*/web/server.js' | head -n 1)"
res="$(dirname "$(dirname "${server_js:-$root/usr/lib/none/web/server.js}")")"
bin="$(find "$root/usr/bin" -maxdepth 1 -type f -name 'desktop-6529*' -print | head -n 1)"
bin_name="$(basename "${bin:-none}")"
case "$bin_name" in
  desktop-6529-dev) scheme=localcore6529; identifier=io.6529.desktop.dev ;;
  *) scheme=core6529; identifier=io.6529.desktop ;;
esac
log "  AppRun hooks (what the AppImage sets before the app starts):"
cat "$root"/apprun-hooks/*.sh 2>/dev/null | grep -E '^\s*export ' | sed 's/^/[packaging]   | /' || true

pass() { log "PASS $*"; }
fail() { log "FAIL $*"; failures=$((failures + 1)); }
# The end of a start's output and host log, after a failed check.
show_tail() { # <name>
  local f
  for f in "$work/$1.stdout" "$work/$1.web-server.log"; do
    [ -f "$f" ] || continue
    log "  --- last lines of $(basename "$f")"
    tail -n 40 "$f" | sed 's/^/[packaging]   | /'
  done
}

# --- layout
if [ -n "$bin" ] && [ -x "$bin" ] && [ -f "$res/web/server.js" ] \
  && "$res/node/bin/node" --version | grep -qx "v$(pin_value "$pkg_dir/node.pin" version)"; then
  pass "layout: usr/bin/$bin_name, web/server.js, node $("$res/node/bin/node" --version)"
else
  fail "layout: missing binary, web bundle or a working pinned node under $res"
fi
gst="$(find "$root" -path '*gstreamer-1.0*' -name '*.so' | wc -l)"
if [ "$gst" -gt 0 ]; then pass "layout: $gst GStreamer plugins bundled"; else fail "layout: no GStreamer plugins bundled"; fi
scanner="$root/usr/lib/gstreamer1.0/gstreamer-1.0/gst-plugin-scanner"
if [ -x "$scanner" ]; then
  pass "layout: the GStreamer plugin scanner is bundled (plugins are read in their own process)"
else
  fail "layout: no $scanner"
fi
if bash "$pkg_dir/linux/libsoup2.sh" check "$root"; then
  pass "layout: nothing bundled is or links libsoup 2, GUPnP or GSSDP (WebKit uses libsoup 3)"
else
  fail "layout: libsoup 2, GUPnP or GSSDP is in the AppImage (see the lines above): the web process can abort"
fi
# Sound for the playback checks: a user PulseAudio with its fallback null sink.
if command -v pulseaudio >/dev/null 2>&1 && ! pactl info >/dev/null 2>&1; then
  pulseaudio --start --exit-idle-time=-1 >/dev/null 2>&1 || log "  (pulseaudio did not start)"
fi

# A stand-in browser: the default handler for http(s) and mailto links in every
# test HOME. It records the environment it was started with.
probe="$work/probe-browser.sh"
cat > "$probe" <<EOF
#!/bin/sh
n="\$(date +%s%N)"
{ printf 'URL=%s\n' "\$1"; env; } > "$work/browser-env.\$n"
EOF
chmod 755 "$probe"
prepare_home() { # <home>
  mkdir -p "$1/.local/share/applications" "$1/.config"
  cat > "$1/.local/share/applications/probe-browser.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Probe browser
Exec=$probe %u
MimeType=x-scheme-handler/http;x-scheme-handler/https;x-scheme-handler/mailto;
EOF
  cat > "$1/.config/mimeapps.list" <<EOF
[Default Applications]
x-scheme-handler/http=probe-browser.desktop
x-scheme-handler/https=probe-browser.desktop
x-scheme-handler/mailto=probe-browser.desktop
EOF
}

# Starts the extracted app with the given environment until the host log has a
# line matching <pattern>; prints that line (empty on timeout). The HOME is
# $work/home-<home name> (reused when two starts name the same one; the
# previous start's host log is removed first, so it cannot answer for this
# one). APPDIR is set as the AppImage runtime sets it (its hooks read it).
# With RUN_ACTION_PATTERN and RUN_ACTION set, RUN_ACTION runs once when the
# host log first matches RUN_ACTION_PATTERN.
run_app() { # <name> <home name> <pattern> [VAR=value ...]
  local name="$1" home="$work/home-$2" pattern="$3" log="" line="" pid acted=0
  shift 3
  prepare_home "$home"
  find "$home" -name 'web-server.log*' -delete 2>/dev/null || true
  (
    export HOME="$home" XDG_DATA_HOME="$home/.local/share" XDG_CONFIG_HOME="$home/.config" \
      XDG_CACHE_HOME="$home/.cache" XDG_STATE_HOME="$home/.local/state"
    export BROWSER="$probe" APPDIR="$root"
    for kv in "$@"; do export "${kv?}"; done
    exec "$root/AppRun" >"$work/$name.stdout" 2>&1
  ) &
  pid=$!
  for _ in $(seq 1 "$timeout_s"); do
    sleep 1
    log="$(find "$home" -name web-server.log 2>/dev/null | head -n 1)"
    if [ -n "$log" ]; then
      if [ $acted -eq 0 ] && [ -n "${RUN_ACTION_PATTERN:-}" ] && grep -q -E "$RUN_ACTION_PATTERN" "$log"; then
        acted=1
        sleep 1
        eval "$RUN_ACTION" >&2 || true
      fi
      line="$(grep -m 1 -E "$pattern" "$log" || true)"
      [ -n "$line" ] && break
    fi
    kill -0 "$pid" 2>/dev/null || break
  done
  kill -TERM "$pid" 2>/dev/null || true
  for _ in $(seq 1 20); do kill -0 "$pid" 2>/dev/null || break; sleep 0.5; done
  kill -KILL "$pid" 2>/dev/null || true
  wait "$pid" 2>/dev/null || true
  if [ -n "$log" ]; then cp "$log" "$work/$name.web-server.log"; fi
  printf '%s\n' "$line"
}

# --- startup
line="$(run_app startup startup 'engine selftest: \{' DESKTOP_ENGINE_SELFTEST=1)"
log "  $line"
case "$line" in
  *'"api":"object"'*'"origin":"http://localhost:'*) pass "startup: the app origin loaded with window.api" ;;
  *) fail "startup: no engine self-test line with window.api"; show_tail startup ;;
esac

# --- deep links: the handler follows the AppImage, and is this identity's own
# file (<identifier>-handler.desktop).
handler="$work/home-links/.local/share/applications/$identifier-handler.desktop"
for n in 1 2; do
  moved="/tmp/6529-desktop-test-$n/6529-Desktop-test-$n.AppImage"
  line="$(run_app "deeplink-$n" links "deep links: (could not register )?$scheme://" "APPIMAGE=$moved")"
  if [ "$line" != "${line%points at this build}" ] \
    && grep -q "^Exec=\"$moved\" %u\$" "$handler" 2>/dev/null \
    && grep -Eq "^MimeType=(.*;)?x-scheme-handler/$scheme(;|\$)" "$handler"; then
    pass "deep links: start $n: $(basename "$handler") names $scheme:// and the AppImage at its path"
  else
    fail "deep links: start $n: ${line:-no registration line}; $handler should point at $moved for $scheme://"
    [ -f "$handler" ] && sed 's/^/[packaging]   | /' "$handler"
    show_tail "deeplink-$n"
  fi
done

if [ $page_tests -eq 1 ]; then
  line="$(run_app frames frames 'page selftest: frames selftest:' 'DESKTOP_SELFTEST_PAGE=/frames.html?then-navigate=1')"
  log "  ${line:0:600}"
  case "$line" in
    *'"fail":0,'*) pass "frames: every frame check passed" ;;
    *) fail "frames"; show_tail frames ;;
  esac
  if grep -q 'opening in the system browser: https://example.org' "$work/frames.web-server.log" 2>/dev/null; then
    pass "frames: the top-level external navigation went to the system browser"
  else
    fail "frames: no 'opening in the system browser: https://example.org' in the host log"
  fi

  # --- browser: what the stand-in browser was started with. Only variable
  # names are printed (CI masks some values).
  sleep 3
  records="$(find "$work" -maxdepth 1 -name 'browser-env.*' | wc -l)"
  if [ "$records" -eq 0 ]; then
    fail "browser: no link reached the stand-in browser"
    show_tail frames
  else
    leaked="$(cat "$work"/browser-env.* | grep -v '^URL=' \
      | grep -E "^(APPDIR|APPIMAGE|ARGV0|OWD|GST_REGISTRY_1_0|GST_REGISTRY_REUSE_PLUGIN_SCANNER)=|^GDK_BACKEND=x11\$|^GTK_THEME=(Adwaita.*)?\$|$root" \
      | cut -d= -f1 | sort -u || true)"
    started_in="$(sed -n 's/^PWD=//p' "$work"/browser-env.* | sort -u | head -n 1)"
    if [ -n "$leaked" ]; then
      fail "browser: the browser inherited the AppImage's environment in: $(printf '%s' "$leaked" | tr '\n' ' ')"
    elif [ -n "$started_in" ] && [ "$started_in" != "$work/home-frames" ]; then
      fail "browser: the browser was not started in the home folder"
    else
      pass "browser: $records link(s) opened from the home folder, with none of the AppImage's environment"
    fi
  fi

  # --- links: a real click (xdotool) on a same-origin target=_blank link
  # that fills the window. Script clicks do not count as a person's on
  # WebKitGTK, so it opens no window for them.
  if command -v xdotool >/dev/null 2>&1; then
    line="$(RUN_ACTION_PATTERN='fake web: selftest ready: links' \
      RUN_ACTION='xdotool search --onlyvisible --name "6529 Desktop" mousemove --window %1 300 300 click 1 || xdotool mousemove --sync 640 512 click 1' \
      run_app links-page links-page 'page selftest: links selftest:' 'DESKTOP_SELFTEST_PAGE=/links.html?real=1')"
    log "  $line"
    case "$line" in
      *'links selftest: PASS'*) pass "links: a real click on target=_blank (same origin) loads it in the main window" ;;
      *) fail "links"; show_tail links-page ;;
    esac
  else
    fail "links: xdotool is not installed (apt install xdotool)"
  fi

  # --- media: real files played through; the web process must not die.
  line="$(run_app media media 'page selftest: media selftest:' DESKTOP_SELFTEST_PAGE=/media.html)"
  log "  $line"
  case "$line" in
    *'"ok":true'*) pass "media: decoders present, MP4, WebM and M4A played through, calls flag matches the web view" ;;
    *) fail "media (see the line above)"; show_tail media ;;
  esac
  case "$line" in
    *'"supportsCalls":false'*) pass "media: getInfo().supportsCalls is false on Linux" ;;
    *) fail "media: getInfo().supportsCalls is not false" ;;
  esac
  for sign in 'libsoup-ERROR' 'External plugin loader failed' 'WebKitWebProcess.*(crashed|terminated|SIG)'; do
    if grep -q -E "$sign" "$work/media.stdout" 2>/dev/null; then
      fail "media: the app's output has '$sign'"
    fi
  done

  line="$(run_app bridge bridge 'page selftest: bridge selftest:' DESKTOP_SELFTEST_PAGE=/bridge-selftest.html)"
  log "  bridge: $line"
  if printf '%s' "$line" | python3 -c '
import json, sys
result = json.loads(sys.stdin.read().split("bridge selftest: ", 1)[1])
sys.exit(0 if result["pass"] > 0 and result["fail"] == 0 and result["failed"] == [] else 1)
'; then
    pass "bridge"
  else
    fail "bridge"
    show_tail bridge
  fi
fi

if [ $failures -gt 0 ]; then
  die "$failures check(s) failed; logs in $work"
fi
log "all checks passed; logs in $work"
