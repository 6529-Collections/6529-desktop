#!/usr/bin/env bash
# Checks packaging/lib.sh's web-bundle helpers for both layouts (WEB_LAYOUT):
# fork (web/build-web.sh, renderer/out/**) and website (web/build-web-main.sh,
# .next/**). Quick: builds nothing, packages nothing.
#
#   packaging/test-web-layout.sh [--fork <web-dist>] [--website <web-dist-main>]
#
# Without arguments it runs on small fixture folders. With real bundles it also
# runs the checks build-windows.sh / build-macos.sh run before packaging
# (check_web, check_sharp_version, the sharp platform package location).
set -euo pipefail
. "$(dirname "$0")/lib.sh"

fork_real=""
website_real=""
while [ $# -gt 0 ]; do
  case "$1" in
    --fork) fork_real="$2"; shift 2 ;;
    --website) website_real="$2"; shift 2 ;;
    -h | --help) sed -n '2,11p' "$0"; exit 0 ;;
    *) die "unknown argument: $1" ;;
  esac
done

pass=0
fail=0
ok() { pass=$((pass + 1)); printf 'ok   %s\n' "$1"; }
bad() { fail=$((fail + 1)); printf 'FAIL %s\n' "$1"; }
expect_eq() { # <label> <want> <have>
  if [ "$2" = "$3" ]; then ok "$1"; else bad "$1: want '$2', have '$3'"; fi
}
# Runs a helper in a subshell (die exits) and reports whether it succeeded.
succeeds() { (set +e; "$@") >/dev/null 2>&1; }
expect_ok() { # <label> <cmd...>
  local label="$1"; shift
  if succeeds "$@"; then ok "$label"; else bad "$label (failed)"; fi
}
expect_die() { # <label> <cmd...>
  local label="$1"; shift
  if succeeds "$@"; then bad "$label (succeeded)"; else ok "$label"; fi
}
with_layout() { # <layout> <cmd...>
  local layout="$1"; shift
  WEB_LAYOUT="$layout" "$@"
}

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

fork="$tmp/fork"
mkdir -p "$fork/renderer/out/node_modules/sharp" "$fork/renderer/out/node_modules/@img/sharp-win32-x64"
echo build > "$fork/renderer/out/BUILD_ID"
printf '{\n  "name": "sharp",\n  "version": "%s",\n' "$(pin_value "$pkg_dir/sharp.pin" sharp)" \
  > "$fork/renderer/out/node_modules/sharp/package.json"
echo '{}' > "$fork/BUILD.json"
echo '' > "$fork/server.js"

site="$tmp/website"
mkdir -p "$site/.next" "$site/node_modules/sharp" "$site/node_modules/@img/sharp-win32-x64"
echo build > "$site/.next/BUILD_ID"
echo '{}' > "$site/.next/required-server-files.json"
cp "$fork/renderer/out/node_modules/sharp/package.json" "$site/node_modules/sharp/package.json"
echo '{}' > "$site/BUILD.json"
echo '' > "$site/server.js"

# Layout selection.
expect_eq "default layout is fork" fork "$(unset WEB_LAYOUT; web_layout "$site")"
expect_eq "WEB_LAYOUT=website" website "$(with_layout website web_layout "$fork")"
expect_eq "auto: website bundle" website "$(with_layout auto web_layout "$site")"
expect_eq "auto: fork bundle" fork "$(with_layout auto web_layout "$fork")"
expect_die "auto: empty folder" with_layout auto web_layout "$tmp"
expect_die "unknown WEB_LAYOUT" with_layout nonsense web_layout "$fork"
expect_eq "fork runtime dir" "$fork/renderer/out" "$(with_layout fork web_runtime_dir "$fork")"
expect_eq "website runtime dir" "$site" "$(with_layout website web_runtime_dir "$site")"

# check_web / check_sharp_version per layout.
expect_ok "fork bundle passes as fork" with_layout fork check_web "$fork"
expect_ok "website bundle passes as website" with_layout website check_web "$site"
expect_die "website bundle refused as fork (default)" check_web "$site"
expect_die "fork bundle refused as website" with_layout website check_web "$fork"
expect_ok "fork sharp version" with_layout fork check_sharp_version "$fork"
expect_ok "website sharp version" with_layout website check_sharp_version "$site"
printf '{\n  "name": "sharp",\n  "version": "0.0.1",\n' > "$site/node_modules/sharp/package.json"
expect_die "website sharp version mismatch refused" with_layout website check_sharp_version "$site"
cp "$fork/renderer/out/node_modules/sharp/package.json" "$site/node_modules/sharp/package.json"
rm "$site/.next/required-server-files.json"
expect_die "website bundle without required-server-files.json refused" with_layout website check_web "$site"
echo '{}' > "$site/.next/required-server-files.json"
mkdir -p "$site/.next/cache/images"
expect_die "website bundle that was run in place (.next/cache) refused" with_layout website check_web "$site"
rm -rf "$site/.next/cache"
mkdir -p "$site/.next/server/route-cache"
expect_die "website bundle with .next/server/route-cache refused" with_layout website check_web "$site"
rm -rf "$site/.next/server"
if ln -s "$site/node_modules/sharp" "$site/node_modules/linked" 2>/dev/null && [ -L "$site/node_modules/linked" ]; then
  expect_die "website bundle with a symlink refused" with_layout website check_web "$site"
  rm "$site/node_modules/linked"
else
  printf 'skip symlink check (cannot create symlinks here)\n'
fi

# Real bundles: the pre-packaging checks of build-windows.sh / build-macos.sh.
real_checks() { # <layout> <dir>
  local layout="$1" dir="$2" runtime
  expect_ok "$layout bundle $dir: check_web" with_layout "$layout" check_web "$dir"
  expect_ok "$layout bundle $dir: check_sharp_version" with_layout "$layout" check_sharp_version "$dir"
  expect_eq "$layout bundle $dir: auto detects it" "$layout" "$(with_layout auto web_layout "$dir")"
  runtime="$(with_layout "$layout" web_runtime_dir "$dir")"
  if ls -d "$runtime"/node_modules/@img/sharp-* >/dev/null 2>&1; then
    ok "$layout bundle: sharp platform package under $(basename "$runtime")/node_modules/@img"
  else
    bad "$layout bundle: no sharp platform package in $runtime/node_modules/@img"
  fi
  # sharp-platform.sh's final rule: no native addon besides sharp's.
  if find "$dir" -name '*.node' | grep -v '/@img/sharp-' | grep -q .; then
    bad "$layout bundle: native addons other than sharp's"
  else
    ok "$layout bundle: only sharp's native addon"
  fi
}
[ -n "$fork_real" ] && real_checks fork "$fork_real"
[ -n "$website_real" ] && real_checks website "$website_real"

printf '%d passed, %d failed\n' "$pass" "$fail"
[ "$fail" -eq 0 ]
