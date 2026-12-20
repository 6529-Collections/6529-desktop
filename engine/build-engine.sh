#!/usr/bin/env bash
# Builds 6529 Core (c6529 and client-signer) from the commit pinned in
# engine/ENGINE.pin, out of a local checkout of 6529-Collections/6529-client,
# and copies both binaries into an output directory.
#
#   ENGINE_SRC=<6529-client checkout> [ENGINE_OUT=<dir>] engine/build-engine.sh
#
# ENGINE_SRC         required. A local checkout that has the pinned commit. It is
#                    only read (git archive): no checkout, worktree or build in it.
#                    Not needed when $ENGINE_OUT/src/<commit> already holds the
#                    exported tree (the Linux workflow unpacks a checked archive).
# ENGINE_OUT         where the binaries go. Default: <this repo>/target/engine.
#                    The source export (src/) and the Cargo target dir (target/)
#                    live under it too.
# ENGINE_TARGET_DIR  Cargo target dir. Default: $ENGINE_OUT/target.
# ENGINE_REUSE_DIR   optional. A directory with c6529 and client-signer from an
#                    earlier run of this script; reused (copied) when its
#                    ENGINE.built names the pinned commit, instead of building.
# ENGINE_CARGO_WRAPPER  optional command prefix for cargo, e.g. a build lock helper
#                    ("<lock> --lane x --").
# CARGO_BUILD_JOBS   passed through to cargo.
# ENGINE_UNIVERSAL   1: macOS only, for the universal app (packaging/build-macos.sh
#                    --arch universal). Builds aarch64-apple-darwin and
#                    x86_64-apple-darwin (both rustup targets needed) and joins
#                    each program into one universal file with lipo; ENGINE.built
#                    gets "archs=arm64 x86_64". Each slice's --version is checked
#                    where this Mac can run it (x86_64 on Apple silicon needs
#                    Rosetta 2); the other is reported as not run.
#
# The build sets C6529_BUILD_COMMIT to the pinned commit, so `c6529 --version`
# and the serve API's /v1/version report it (`c6529 0.1.0+g<12 hex>`): the
# exported tree has no .git directory, and the engine never calls git.
#
# The result: $ENGINE_OUT/c6529[.exe], $ENGINE_OUT/client-signer[.exe] and
# $ENGINE_OUT/ENGINE.built ("commit=<sha>" and "version=<v>"). A second run with
# the same pin and output reuses that build. The engine source is never vendored
# into this repository.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/.." && pwd)"
pin_file="$here/ENGINE.pin"

pin_value() { sed -n "s/^$1=//p" "$pin_file" | tr -d '\r' | head -n 1; }
commit="$(pin_value commit)"
version="$(pin_value version)"
case "$commit" in
  *[!0-9a-f]* | "") echo "ENGINE.pin: commit must be a full lowercase sha" >&2; exit 2 ;;
esac
[ "${#commit}" -eq 40 ] || { echo "ENGINE.pin: commit must be 40 hex digits" >&2; exit 2; }

out="${ENGINE_OUT:-$repo/target/engine}"
target_dir="${ENGINE_TARGET_DIR:-$out/target}"
exe=""
case "$(uname -s)" in
  MINGW* | MSYS* | CYGWIN*)
    exe=".exe"
    # cargo is a native Windows program: hand it a Windows path.
    target_dir="$(cygpath -m "$target_dir")"
    ;;
esac
bins=("c6529$exe" "client-signer$exe")
universal="${ENGINE_UNIVERSAL:-0}"
case "$universal" in
  0) ;;
  1) [ "$(uname -s)" = Darwin ] || { echo "ENGINE_UNIVERSAL=1 builds on macOS only" >&2; exit 2; } ;;
  *) echo "ENGINE_UNIVERSAL must be 0 or 1" >&2; exit 2 ;;
esac
archs_line="archs=arm64 x86_64"

stamp_matches() { # <dir>
  [ -f "$1/ENGINE.built" ] && grep -qx "commit=$commit" "$1/ENGINE.built" \
    && [ -x "$1/${bins[0]}" ] && [ -x "$1/${bins[1]}" ] \
    && { [ "$universal" = 0 ] || grep -qx "$archs_line" "$1/ENGINE.built"; }
}
write_stamp() {
  printf 'commit=%s\nversion=%s\n' "$commit" "$version" > "$out/ENGINE.built"
  if [ "$universal" = 1 ]; then printf '%s\n' "$archs_line" >> "$out/ENGINE.built"; fi
}

mkdir -p "$out"
if stamp_matches "$out"; then
  echo "engine $commit already built in $out"
  exit 0
fi
if [ -n "${ENGINE_REUSE_DIR:-}" ] && stamp_matches "$ENGINE_REUSE_DIR"; then
  for b in "${bins[@]}"; do cp -f "$ENGINE_REUSE_DIR/$b" "$out/$b"; done
  write_stamp
  echo "engine $commit reused from $ENGINE_REUSE_DIR"
  exit 0
fi

# A clean export of exactly the pinned tree; the checkout itself is untouched.
# An export already in place (for example unpacked from a `git archive` of the
# pinned commit whose embedded commit id was checked, as the Linux workflow
# does) is built as it is, without ENGINE_SRC.
src="$out/src/$commit"
if [ ! -f "$src/Cargo.lock" ]; then
  : "${ENGINE_SRC:?set ENGINE_SRC to a local 6529-client checkout}"
  git -C "$ENGINE_SRC" cat-file -e "$commit^{commit}" 2>/dev/null || {
    echo "$ENGINE_SRC does not have commit $commit (fetch it first)" >&2
    exit 1
  }
  rm -rf "$src.tmp"
  mkdir -p "$src.tmp"
  git -C "$ENGINE_SRC" archive --format=tar "$commit" | tar -x -C "$src.tmp"
  mv "$src.tmp" "$src"
fi

wrapper=()
if [ -n "${ENGINE_CARGO_WRAPPER:-}" ]; then
  # shellcheck disable=SC2206 # intentional word splitting of a command prefix
  wrapper=(${ENGINE_CARGO_WRAPPER})
fi
cargo_build() { # [cargo build arguments...]
  (
    cd "$src"
    # ${a[@]+"${a[@]}"}: an empty array is fine under set -u on bash 3.2 (macOS) too.
    CARGO_TARGET_DIR="$target_dir" C6529_BUILD_COMMIT="$commit" ${wrapper[@]+"${wrapper[@]}"} \
      cargo build --release --locked -p client-cli -p client-signer "$@"
  )
}

# Both programs report the pinned version; the arguments (if any) run them
# under `arch -<cpu>`.
check_versions() {
  local reported expected
  reported="$(${1+"$@"} "$out/${bins[1]}" --version | tr -d '\r')"
  if [ "$reported" != "client-signer $version" ]; then
    echo "built signer reports '$reported', ENGINE.pin says version=$version" >&2
    exit 1
  fi
  reported="$(${1+"$@"} "$out/${bins[0]}" --version | tr -d '\r')"
  expected="c6529 $version+g$(printf '%s' "$commit" | cut -c1-12)"
  if [ "$reported" != "$expected" ]; then
    echo "built engine reports '$reported', expected '$expected'" >&2
    exit 1
  fi
}

if [ "$universal" = 1 ]; then
  for t in aarch64-apple-darwin x86_64-apple-darwin; do cargo_build --target "$t"; done
  for b in "${bins[@]}"; do
    lipo -create -output "$out/$b" \
      "$target_dir/aarch64-apple-darwin/release/$b" "$target_dir/x86_64-apple-darwin/release/$b"
    lipo "$out/$b" -verify_arch arm64 x86_64 || { echo "$out/$b is not arm64 + x86_64" >&2; exit 1; }
  done
  ran=0
  for cpu in arm64 x86_64; do
    if arch "-$cpu" /usr/bin/true 2>/dev/null; then
      check_versions arch "-$cpu"
      echo "engine $cpu slice: versions checked"
      ran=$((ran + 1))
    else
      echo "engine $cpu slice: not run here (this Mac cannot run $cpu code; Rosetta 2 runs x86_64 on Apple silicon)"
    fi
  done
  [ $ran -gt 0 ] || { echo "no slice of the engine could be run here" >&2; exit 1; }
else
  cargo_build
  for b in "${bins[@]}"; do cp -f "$target_dir/release/$b" "$out/$b"; done
  check_versions
fi
write_stamp
echo "engine $commit built into $out"
