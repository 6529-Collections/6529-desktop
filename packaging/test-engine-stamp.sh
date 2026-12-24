#!/usr/bin/env bash
# Local fixtures only. No Core source, engine execution or compiler needed.
set -euo pipefail
. "$(dirname "$0")/lib.sh"
. "$repo_root/engine/stamp.sh"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
commit="$(pin_value "$repo_root/engine/ENGINE.pin" commit)"
version="$(pin_value "$repo_root/engine/ENGINE.pin" version)"
exe=""
case "$(uname -s)" in MINGW* | MSYS* | CYGWIN*) exe=".exe" ;; esac

fixture() { # <dir> <suffix>
  local name
  mkdir -p "$1"
  for name in "c6529$2" "client-signer$2"; do
    printf '#!/bin/sh\n# fixture for %s\n' "$name" > "$1/$name"
    chmod +x "$1/$name"
  done
  engine_stamp "$1" "$2" "$commit" "$version" 0 > "$1/ENGINE.built"
}

reuse() { # <output> <optional previous output>
  ENGINE_OUT="$1" ENGINE_REUSE_DIR="${2:-}" ENGINE_SRC="" ENGINE_UNIVERSAL=0 \
    bash "$repo_root/engine/build-engine.sh"
}

refuse() {
  if ( "$@" ) > "$work/reason" 2>&1; then
    echo "unexpected success: $*" >&2
    exit 1
  fi
}

cache="$work/original build"
out="$work/copy"
fixture "$cache" "$exe"
check_engine "$cache" "$exe"
reuse "$cache"
reuse "$out" "$cache"
check_engine "$out" "$exe"
cmp "$cache/ENGINE.built" "$out/ENGINE.built"

# A changed file prevents reuse from either location. An intact copy can
# replace the stale output without a source checkout.
for name in "c6529$exe" "client-signer$exe"; do
  printf '# revised\n' >> "$out/$name"
  refuse check_engine "$out" "$exe"
  refuse reuse "$out"
  refuse reuse "$work/empty" "$out"
  reuse "$out" "$cache"
  check_engine "$out" "$exe"
done

printf 'commit=%s\nversion=%s\n' "$commit" "$version" > "$out/ENGINE.built"
refuse check_engine "$out" "$exe"
refuse reuse "$out"
engine_stamp "$out" "$exe" "$commit" "different" 0 > "$out/ENGINE.built"
refuse check_engine "$out" "$exe"
engine_stamp "$out" "$exe" "different" "$version" 0 > "$out/ENGINE.built"
refuse check_engine "$out" "$exe"
refuse engine_stamp_matches "$cache" "$exe" "$commit" "$version" 1
engine_stamp "$out" "$exe" "$commit" "$version" 1 > "$out/ENGINE.built"
engine_stamp_matches "$out" "$exe" "$commit" "$version" 1
check_engine "$out" "$exe"

# The Windows release driver writes the pinned hashes in this exact order.
win="$work/windows"
fixture "$win" .exe
printf 'commit=%s\nversion=%s\nsha256.c6529.exe=%s\nsha256.client-signer.exe=%s\n' \
  "$commit" "$version" "$(sha256_of "$win/c6529.exe")" "$(sha256_of "$win/client-signer.exe")" > "$win/ENGINE.built"
check_engine "$win" .exe
printf 'version=%s\n' "$version" >> "$win/ENGINE.built"
refuse check_engine "$win" .exe
echo "engine stamp checks passed"
