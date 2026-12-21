# Shared helpers for packaging/build-*.sh. Sourced, not run. Works with the
# macOS system bash (3.2): no associative arrays, no mapfile.

pkg_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "$pkg_dir/.." && pwd)"

log() { printf '[packaging] %s\n' "$*"; }
die() { printf '[packaging] error: %s\n' "$*" >&2; exit 1; }
now() { date +%s; }

# Other repos' `6529` wrappers and npm/npx shims on PATH block plain npm; keep
# only real tool directories.
clean_path() {
  local clean="" part
  local IFS=':'
  for part in $PATH; do
    [ -z "$part" ] && continue
    [ -e "$part/6529" ] && continue
    clean="${clean:+$clean:}$part"
  done
  PATH="$clean"
  export PATH
}

pin_value() { # <file> <key>
  sed -n "s/^$2=//p" "$1" | tr -d '\r' | head -n 1
}

# Native path for tools that are not MSYS programs (cargo, tauri, node).
native_path() {
  case "$(uname -s)" in
    MINGW* | MSYS* | CYGWIN*) cygpath -m "$1" ;;
    *) printf '%s\n' "$1" ;;
  esac
}

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | cut -d' ' -f1
  else
    shasum -a 256 "$1" | cut -d' ' -f1
  fi
}

dir_size_mb() { du -sm "$1" | cut -f1; }

# The web bundle's layout. WEB_LAYOUT selects it:
#   fork     (default) web/build-web.sh: the 6529-core renderer, renderer/out/**
#   website  web/build-web-main.sh: the website's standalone build, .next/**
#   auto     whichever the folder holds
web_layout() { # <dir>
  case "${WEB_LAYOUT:-fork}" in
    fork | website) echo "${WEB_LAYOUT:-fork}" ;;
    auto)
      if [ -f "$1/.next/required-server-files.json" ]; then echo website
      elif [ -d "$1/renderer/out" ]; then echo fork
      else die "WEB_LAYOUT=auto: $1 is neither a fork nor a website web bundle"
      fi ;;
    *) die "WEB_LAYOUT must be fork, website or auto (got '${WEB_LAYOUT}')" ;;
  esac
}

# The folder Node runs the bundle's packages from (holds node_modules/).
web_runtime_dir() { # <dir>
  case "$(web_layout "$1")" in
    website) echo "$1" ;;
    *) echo "$1/renderer/out" ;;
  esac
}

# A Python 3 that runs (on Windows "python3" can be the Store's stub).
find_python() {
  local c
  for c in python3 python; do
    if command -v "$c" >/dev/null 2>&1 && "$c" -c 'import sys; sys.exit(sys.version_info < (3, 8))' >/dev/null 2>&1; then
      printf '%s
' "$c"
      return 0
    fi
  done
  return 0
}

# The web bundle: server.js plus the Next build, and BUILD.json from web/.
check_web() { # <dir>
  local layout
  layout="$(web_layout "$1")"
  [ -f "$1/server.js" ] || die "web bundle has no server.js: $1 (build it with web/build-web.sh or web/build-web-main.sh)"
  case "$layout" in
    website)
      [ -f "$1/.next/BUILD_ID" ] || die "web bundle has no .next/BUILD_ID: $1 (WEB_LAYOUT=website)"
      [ -f "$1/.next/required-server-files.json" ] \
        || die "web bundle has no .next/required-server-files.json: $1 (not a website standalone bundle)"
      [ -z "$(find "$1" -type l -print -quit)" ] || die "web bundle contains symlinks: $1 (assemble it with web/assemble-web-main.cjs)"
      # Written by the server at run time (image cache, regenerated pages):
      # a bundle that was run in place must not ship them.
      for runtime_dir in .next/cache .next/server/route-cache; do
        [ ! -e "$1/$runtime_dir" ] || die "web bundle contains $runtime_dir (it was run in place): delete it or assemble again"
      done
      ;;
    *)
      [ -f "$1/renderer/out/BUILD_ID" ] || die "web bundle has no renderer/out/BUILD_ID: $1 (a website bundle needs WEB_LAYOUT=website)"
      ;;
  esac
  [ -f "$1/BUILD.json" ] || die "web bundle has no BUILD.json: $1"
}

# A production bundle must be built for the 6529 Network the host forwards
# signatures for (src-tauri/src/bridge/wallet/network.rs NETWORK_ID), with the
# host's 6529 Network table (web/wallet-tables.cjs), as
# packaging/windows/release-build.ps1 checks too. build-windows.sh and
# build-macos.sh run it for --production builds. It needs Python 3 and the
# build machine's own node on PATH (the node the build bundles may be fetched
# later, for another platform).
check_network_pin() { # <web dir> <repo root>
  local want have python_cmd
  want="$(grep -o 'pub const NETWORK_ID: &str = "0x[0-9a-f]\{64\}";' "$2/src-tauri/src/bridge/wallet/network.rs" | grep -o '0x[0-9a-f]\{64\}')"
  [ -n "$want" ] || die "network.rs lacks NETWORK_ID"
  python_cmd="$(find_python)"
  [ -n "$python_cmd" ] || die "no Python 3 on PATH: the 6529 Network checks read the web bundle's BUILD.json with it"
  have="$("$python_cmd" -I -c 'import json,sys; m=json.load(open(sys.argv[1], encoding="utf-8")).get("network_move_env") or {}; print(m.get("NEXT_PUBLIC_CHAIN_NETWORK_ID",""))' "$(native_path "$1/BUILD.json")" | tr -d '\r')"
  [ "$have" = "$want" ] || die "web bundle is built for another 6529 Network ($have) than the host forwards signatures for ($want)"
  command -v node >/dev/null 2>&1 \
    || die "node is not on PATH: the 6529 Network table check (web/wallet-tables.cjs) needs it; install Node.js on the build machine"
  node "$(native_path "$2/web/wallet-tables.cjs")" check "$(native_path "$1/BUILD.json")" "$(native_path "$2")" \
    || die "the 6529 Network table check failed (its reason is above)"
}

# The bundle's sharp version must match packaging/sharp.pin.
check_sharp_version() { # <web dir>
  local pkg want have
  pkg="$(web_runtime_dir "$1")/node_modules/sharp/package.json"
  [ -f "$pkg" ] || return 0
  want="$(pin_value "$pkg_dir/sharp.pin" sharp)"
  have="$(sed -n 's/^  "version": "\(.*\)",$/\1/p' "$pkg" | head -n 1)"
  [ "$have" = "$want" ] || die "web bundle has sharp $have, packaging/sharp.pin expects $want"
}

# 6529 Core binaries built by engine/build-engine.sh at the pinned commit.
check_engine() { # <dir> <exe suffix>
  local commit
  commit="$(pin_value "$repo_root/engine/ENGINE.pin" commit)"
  [ -x "$1/c6529$2" ] || die "no c6529$2 in $1 (build it with engine/build-engine.sh)"
  [ -x "$1/client-signer$2" ] || die "no client-signer$2 in $1"
  grep -qx "commit=$commit" "$1/ENGINE.built" 2>/dev/null \
    || die "$1/ENGINE.built does not name the pinned engine commit $commit"
}

# The node binary must report the pinned version.
check_node() { # <node binary>
  local want have
  want="v$(pin_value "$pkg_dir/node.pin" version)"
  have="$("$1" --version 2>/dev/null | tr -d '\r')"
  [ "$have" = "$want" ] || die "node runtime $1 reports '$have', node.pin expects $want"
}

# Downloads (or reuses from <cache>) the official Node archive for <platform>
# (win-x64 | darwin-arm64 | darwin-x64 | linux-x64), verifies its SHA-256
# against node.pin and prints the path of the extracted node binary.
fetch_node() { # <platform> <cache dir>
  local platform="$1" cache="$2" version ext name want have bin
  version="$(pin_value "$pkg_dir/node.pin" version)"
  case "$platform" in
    win-x64) ext=zip; bin="node.exe" ;;
    darwin-arm64 | darwin-x64 | linux-x64) ext=tar.gz; bin="bin/node" ;;
    *) die "unknown node platform $platform" ;;
  esac
  name="node-v$version-$platform"
  want="$(pin_value "$pkg_dir/node.pin" "sha256.$platform.$ext")"
  [ -n "$want" ] || die "node.pin has no checksum for $platform.$ext"
  mkdir -p "$cache"
  if [ ! -f "$cache/$name.$ext" ]; then
    log "downloading $name.$ext from nodejs.org" >&2
    curl -fsSL -o "$cache/$name.$ext.part" "https://nodejs.org/dist/v$version/$name.$ext"
    mv "$cache/$name.$ext.part" "$cache/$name.$ext"
  fi
  have="$(sha256_of "$cache/$name.$ext")"
  [ "$have" = "$want" ] || die "$name.$ext SHA-256 $have does not match node.pin ($want)"
  if [ ! -f "$cache/$name/$bin" ]; then
    rm -rf "${cache:?}/$name"
    if [ "$ext" = zip ]; then
      # Recent Git for Windows runners omit unzip. Windows' own tar
      # supports ZIP (the GNU tar earlier on Git Bash's PATH does not).
      if command -v unzip >/dev/null 2>&1; then
        (cd "$cache" && unzip -q "$name.$ext" "$name/$bin") || die "cannot extract $name/$bin"
      else
        (cd "$cache" && "$(cygpath -u "$WINDIR")/System32/tar.exe" -xf "$name.$ext" "$name/$bin") \
          || die "cannot extract $name/$bin with Windows tar"
      fi
    else
      (cd "$cache" && tar -xzf "$name.$ext" "$name/$bin")
    fi
  fi
  printf '%s\n' "$cache/$name/$bin"
}

# Writes the generated Tauri config that turns bundling on and maps the
# release layout (<resources>/web, node, engine). Args: <out file> <targets
# JSON array> <extra bundle JSON (may be empty)> then pairs <source> <dest>.
write_bundle_config() {
  local out="$1" targets="$2" extra="$3"
  shift 3
  local first=1 src dest
  {
    printf '{\n  "bundle": {\n    "active": true,\n    "targets": %s,\n' "$targets"
    [ -n "$extra" ] && printf '    %s,\n' "$extra"
    printf '    "resources": {\n'
    while [ $# -gt 0 ]; do
      src="$(native_path "$1")"; dest="$2"; shift 2
      [ $first -eq 1 ] || printf ',\n'
      first=0
      printf '      "%s": "%s"' "$src" "$dest"
    done
    printf '\n    }\n  }\n}\n'
  } > "$out"
}

check_updater_source() {
  local py
  py="$(find_python)"
  [ -n "$py" ] || die "no Python 3 on PATH to check the shared updater"
  (cd "$repo_root" && "$py" -IB crates/updater-6529/verify.py) || die "the shared updater source check failed"
}

check_release_source() {
  local status
  status="$(git -C "$repo_root" status --porcelain --untracked-files=normal)" || die "cannot read the Desktop checkout"
  [ -z "$status" ] || die "production requires a clean Desktop checkout"
  check_updater_source
  node "$(native_path "$repo_root/web/build-source.cjs")" "$2" "$(native_path "$1")" || die "website provenance check failed"
}

# Records what went into a build next to the artifacts.
write_build_info() { # <out file> <identity> <web dir> <node version> [update channel]
  local web_build
  web_build="$(tr -d '\r' < "$3/BUILD.json" | sed 's/^/  /')"
  cat > "$1" <<EOF
{
  "desktop_commit": "$(git -C "$repo_root" rev-parse HEAD)",
  "desktop_dirty": $( [ -z "$(git -C "$repo_root" status --porcelain --untracked-files=normal)" ] && echo false || echo true ),
  "identity": "$2",
  "engine_commit": "$(pin_value "$repo_root/engine/ENGINE.pin" commit)",
  "node_version": "$4",
  "update_channel": $( [ -n "${5:-}" ] && printf '"%s"' "$5" || echo null ),
  "web_bundle": $(printf '%s' "$web_build" | sed '1s/^  //'),
  "built_at": "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
}
EOF
}
