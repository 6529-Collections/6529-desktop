#!/usr/bin/env bash
# Build a fresh pair from the verified public archive. Use --candidate only in CI.
set -euo pipefail
. "$(dirname "$0")/../packaging/lib.sh"
clean_path
[ "$#" -eq 1 ] || { [ "$#" -eq 2 ] && [ "$2" = --candidate ]; } \
  || die "usage: engine/build-reviewed.sh NEW_DIRECTORY [--candidate]"
out="$1"
shift
mkdir "$out"
out="$(cd "$out" && pwd)"
check_client_review "$@" --archive "$(native_path "$out/client.tar")"
commit="$(pin_value "$repo_root/engine/ENGINE.pin" commit)"
mkdir -p "$out/src/$commit"
tar -xf - -C "$out/src/$commit" < "$out/client.tar"
unset ENGINE_REUSE_DIR ENGINE_SRC ENGINE_CARGO_WRAPPER ENGINE_TARGET_DIR ENGINE_UNIVERSAL
ENGINE_OUT="$out" bash "$repo_root/engine/build-engine.sh"
case "$(uname -s)" in
  MINGW* | MSYS* | CYGWIN*) check_engine "$out" .exe ;;
  *) check_engine "$out" "" ;;
esac
