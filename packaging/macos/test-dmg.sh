#!/usr/bin/env bash
# Smoke test of a 6529 Desktop test build on macOS, run in the logged-in GUI user's
# session (over SSH is fine once that user owns the console):
#
#   packaging/macos/test-dmg.sh <dmg> [scratch dir]
#
# Copies the app out of the DMG into a scratch folder, starts it twice (cold, warm)
# with only DESKTOP_ENGINE_SELFTEST=watch set (needs a build with the `selftest` feature),
# waits for the host log line "engine selftest: {...}" (the loaded page calling
# window.api.getEngineStatus()), takes a screenshot, quits the app and checks that no
# app, node or engine process is left. Dev identity (io.6529.desktop.dev) only.
set -euo pipefail

dmg="$1"
scratch="${2:-$HOME/pk-test}"
id=io.6529.desktop.dev
log="$HOME/Library/Logs/$id/web-server.log"
mnt="$(mktemp -d /tmp/pkdmg.XXXX)"
ms() { python3 -c 'import time; print(int(time.time()*1000))'; }
check_result="$(cd "$(dirname "$0")/.." && pwd)/check-selftest.py"
check_engine() {
  python3 -I "$check_result" engine < "$log"
}
ours() { pgrep -fl "$scratch/" || true; }

[ -z "$(pgrep -f "desktop-6529" || true)" ] || { echo "another 6529 Desktop build is running"; exit 1; }
mkdir -p "$scratch"
scratch="$(mktemp -d "$scratch/desktop.XXXXXX")"
t0=$(ms)
hdiutil attach -quiet -nobrowse -readonly -mountpoint "$mnt" "$dmg"
app_src="$(ls -d "$mnt"/*.app | head -n 1)"
cp -R "$app_src" "$scratch/"
hdiutil detach -quiet "$mnt"
app="$scratch/$(basename "$app_src")"
echo "copied $(basename "$app") from the dmg in $(( $(ms) - t0 )) ms ($(du -sm "$app" | cut -f1) MB)"
codesign --verify --deep --strict "$app"
echo "codesign: valid (ad hoc)"
spctl -a -vv "$app" 2>&1 | sed 's/^/spctl: /' || true

mkdir -p "$(dirname "$log")"
for run in cold warm; do
  : > "$log"
  t0=$(ms)
  open --env DESKTOP_ENGINE_SELFTEST=watch "$app"
  ready="" result=""
  for _ in $(seq 1 900); do
    [ -z "$ready" ] && grep -q "ready at http://localhost" "$log" 2>/dev/null && ready=$(( $(ms) - t0 ))
    if grep -q "engine selftest:" "$log" 2>/dev/null; then result=$(( $(ms) - t0 )); break; fi
    sleep 0.2
  done
  echo "$run: server ready ${ready:-?} ms, page self-test answered ${result:-TIMEOUT} ms"
  sleep 3
  check_engine
  screencapture -x "$scratch/shot-$run.png" && echo "screenshot $scratch/shot-$run.png"
  lsof -nP -iTCP -sTCP:LISTEN | awk '$1=="node"{print "listening: " $1, $2, $9}'
  echo "processes: $(ours | awk '{print $2}' | xargs -n1 basename | sort | uniq -c | xargs)"
  osascript -e "quit app id \"$id\""
  for _ in $(seq 1 100); do [ -z "$(ours)" ] && break; sleep 0.2; done
  left="$(ours)"
  [ -z "$left" ] || { echo "Desktop processes survived quit" >&2; exit 1; }
  echo "after quit: ${left:-no processes left}"
done
# Crash: kill -9 the host; the Node child must follow (stdin lifeline).
: > "$log"
open --env DESKTOP_ENGINE_SELFTEST=watch "$app"
for _ in $(seq 1 600); do grep -q "engine selftest:" "$log" 2>/dev/null && break; sleep 0.2; done
check_engine
host_pid="$(pgrep -f "$app/Contents/MacOS/" | head -n 1)"
kill -9 "$host_pid"
t0=$(ms)
for _ in $(seq 1 100); do [ -z "$(ours)" ] && break; sleep 0.1; done
left="$(ours)"
[ -z "$left" ] || { echo "Desktop processes survived the crash" >&2; exit 1; }
echo "crash (kill -9 host $host_pid): ${left:-children gone in $(( $(ms) - t0 )) ms}"
pgrep -fl "com.apple.WebKit" | grep -i "$id" || true
rm -rf "$app"
echo "removed the test copy; screenshots stay in $scratch"
