#!/usr/bin/env bash
# Exercise the packaging inputs offline with small, non-executable fixtures.
set -euo pipefail
. "$(dirname "$0")/lib.sh"

fixture="$(mktemp -d)"
trap 'rm -rf "$fixture"' EXIT
pkg_dir="$fixture/packaging"
cache="$fixture/build cache"
supplied="$fixture/inputs/node"
mkdir -p "$pkg_dir" "$cache" "$supplied/bin" "$fixture/inputs/cache"
printf 'version=1.2.3\n' > "$pkg_dir/node.pin"
curl() { die "the fixture must stay offline"; }

refuse() {
  local reason="$1" output
  shift
  if output="$("$@" 2>&1)"; then die "expected refusal: $reason"; fi
  [[ "$output" = *"$reason"* ]] || die "unexpected refusal: $output"
}

for platform in linux-x64 darwin-arm64 darwin-x64; do
  name="node-v1.2.3-$platform"
  mkdir -p "$fixture/$name/bin"
  printf '%s\n' "$platform" > "$fixture/$name/bin/node"
  tar -czf "$cache/$name.tar.gz" -C "$fixture" "$name/bin/node"
  printf 'sha256.%s.tar.gz=%s\n' "$platform" "$(sha256_of "$cache/$name.tar.gz")" >> "$pkg_dir/node.pin"
done

linux="$(fetch_node linux-x64 "$cache")"
[ "$(cat "$linux")" = linux-x64 ] || die "wrong Linux runtime"
cp "$linux" "$supplied/bin/node"
printf 'previous extraction\n' > "$linux"
linux="$(fetch_node linux-x64 "$cache" "$supplied")"
[ "$(cat "$linux")" = linux-x64 ] && [ "$linux" != "$supplied/bin/node" ] || die "expected fresh Linux runtime"
refuse 'differs from the pinned build' fetch_node darwin-arm64 "$cache" "$supplied"
cp "$fixture/node-v1.2.3-darwin-arm64/bin/node" "$supplied/bin/node"
fetch_node darwin-arm64 "$cache" "$supplied" >/dev/null

# Model lipo's two inputs. The Intel Mac workflow checks real Mach-O slices.
lipo() {
  [ "$1" = -create ] && [ "$2" = -output ] || return 1
  cat "$4" "$5" > "$3"
}
refuse 'differs from the pinned build' fetch_universal_node "$cache" "$supplied"
printf 'darwin-arm64\ndarwin-x64\n' > "$supplied/bin/node"
universal="$(fetch_universal_node "$cache" "$supplied")"
[ "$(cat "$universal")" = "$(cat "$supplied/bin/node")" ] || die "wrong universal Node"
printf 'changed\n' >> "$cache/node-v1.2.3-darwin-x64.tar.gz"
refuse 'does not match node.pin' fetch_universal_node "$cache" "$supplied"

# The Windows release context holds the zip alongside its extracted runtime.
python_cmd="$(find_python)"
[ -n "$python_cmd" ] || die "Python 3 is needed for the zip fixture"
zip="$fixture/inputs/cache/node-v1.2.3-win-x64.zip"
"$python_cmd" -I -c 'import sys, zipfile
with zipfile.ZipFile(sys.argv[1], "w") as z:
    z.writestr("node-v1.2.3-win-x64/node.exe", b"win-x64\n")' "$(native_path "$zip")"
printf 'sha256.win-x64.zip=%s\n' "$(sha256_of "$zip")" >> "$pkg_dir/node.pin"
refuse 'missing supplied Node runtime' fetch_node win-x64 "$cache" "$supplied"
printf 'win-x64\n' > "$supplied/node.exe"
windows="$(fetch_node win-x64 "$cache" "$supplied")"
[ "$(cat "$windows")" = win-x64 ] || die "wrong Windows runtime"
printf 'other\n' > "$supplied/node.exe"
refuse 'differs from the pinned build' fetch_node win-x64 "$cache" "$supplied"
printf 'Node archive and supplied runtime checks passed\n'
