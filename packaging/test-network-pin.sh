#!/usr/bin/env bash
# Checks the updater source and packaging/lib.sh's check_network_pin, which build-windows.sh,
# build-macos.sh and build-linux.sh run for --production builds: the web
# bundle's 6529 Network id (BUILD.json network_move_env) and table hash
# (BUILD.json wallet_tables) must
# be the host's (src-tauri/src/bridge/wallet/network.rs NETWORK_ID and
# testdata/website-network.json). Quick: builds nothing, on fixture folders.
#
#   packaging/test-network-pin.sh
set -euo pipefail
. "$(dirname "$0")/lib.sh"

pass=0
fail=0
ok() { pass=$((pass + 1)); printf 'ok   %s\n' "$1"; }
bad() { fail=$((fail + 1)); printf 'FAIL %s\n' "$1"; }

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

network_a="0x$(printf 'ab%.0s' $(seq 1 32))"
network_b="0x$(printf 'cd%.0s' $(seq 1 32))"

# A host checkout: NETWORK_ID, the table copy and the checker itself.
host="$work/host"
mkdir -p "$host/src-tauri/src/bridge/wallet/testdata" "$host/web"
printf 'pub const NETWORK_ID: &str = "%s";\n' "$network_a" > "$host/src-tauri/src/bridge/wallet/network.rs"
printf '{\n  "sha256": "aa",\n  "canonical": { "v": 1 }\n}\n' > "$host/src-tauri/src/bridge/wallet/testdata/website-network.json"
cp "$repo_root/web/wallet-tables.cjs" "$host/web/wallet-tables.cjs"

table_hash() { # <file>
  node -e 'console.log(require(process.argv[1]).tableHash(process.argv[2]))' \
    "$(native_path "$host/web/wallet-tables.cjs")" "$(native_path "$1")" | tr -d '\r'
}
host_table="$(table_hash "$host/src-tauri/src/bridge/wallet/testdata/website-network.json")"
other_table="$(printf '%064d' 0)"

bundle() { # <name> <network id> <wallet_tables JSON or "none">
  local dir="$work/$1"
  mkdir -p "$dir"
  if [ "$3" = none ]; then
    printf '{"network_move_env": {"NEXT_PUBLIC_CHAIN_NETWORK_ID": "%s"}}\n' "$2" > "$dir/BUILD.json"
  else
    printf '{"network_move_env": {"NEXT_PUBLIC_CHAIN_NETWORK_ID": "%s"}, "wallet_tables": %s}\n' "$2" "$3" > "$dir/BUILD.json"
  fi
  printf '%s\n' "$dir"
}


# PATH without the folders that hold node, after a folder of links to the
# tools check_network_pin needs before its node check (grep, Python, tr, and
# uname and cygpath for native_path): a folder that holds node may hold them
# too, and dropping it must not drop them.
tools="$work/tools"
mkdir -p "$tools"
for tool in grep python3 python tr uname cygpath; do
  found="$(command -v "$tool" 2>/dev/null || true)"
  case "$found" in
    /*) printf '#!/bin/sh\nexec "%s" "$@"\n' "$found" > "$tools/$tool" && chmod +x "$tools/$tool" ;;
  esac
done
no_node_path="$tools"
IFS=: read -r -a path_dirs <<< "$PATH"
for d in "${path_dirs[@]}"; do
  if [ -e "$d/node" ] || [ -e "$d/node.exe" ]; then continue; fi
  no_node_path="$no_node_path:$d"
done
if PATH="$no_node_path" command -v node >/dev/null 2>&1; then
  bad "the missing-node PATH still finds node"
fi

# check_network_pin in a subshell (die exits), printing its output: as is,
# without node on PATH, and with no Python 3 found (find_python prints nothing).
pin() { (set +e; check_network_pin "$@") 2>&1; }
pin_without_node() { (set +e; PATH="$no_node_path"; check_network_pin "$@") 2>&1; }
pin_without_python() { (set +e; find_python() { return 0; }; check_network_pin "$@") 2>&1; }

# Runs a pin variant: sets out and status.
run() { set +e; out="$("$@")"; status=$?; set -e; }

expect_pass() { # <label>
  if [ "$status" -eq 0 ]; then ok "$1"; else bad "$1: $out"; fi
}
expect_refused() { # <label> <message part>...: refused, naming every part
  local label="$1" part
  shift
  if [ "$status" -eq 0 ]; then bad "$label (passed)"; return; fi
  for part in "$@"; do
    if [[ "$out" != *"$part"* ]]; then bad "$label: no '$part' in: $out"; return; fi
  done
  ok "$label"
}

same="$(bundle same "$network_a" "{\"website-network.json\": \"$host_table\"}")"
other_id="$(bundle other-id "$network_b" "{\"website-network.json\": \"$host_table\"}")"
other_table_dir="$(bundle other-table "$network_a" "{\"website-network.json\": \"$other_table\"}")"
unrecorded="$(bundle unrecorded "$network_a" none)"

run pin "$same" "$host"
expect_pass "the host's network id and table pass"
run pin "$other_id" "$host"
expect_refused "another network id is refused, naming both ids" \
  "built for another 6529 Network" "$network_b" "$network_a"
run pin "$other_table_dir" "$host"
expect_refused "another table is refused, naming both hashes" "$other_table" "$host_table"
run pin "$unrecorded" "$host"
expect_refused "a bundle that recorded no table is refused" "build it again"
# A missing tool is named as such (not reported as a mismatch).
run pin_without_node "$same" "$host"
expect_refused "a missing node is named as such" "node is not on PATH"
run pin_without_python "$same" "$host"
expect_refused "a missing Python 3 is named as such" "no Python 3 on PATH"

# Stub the clean checkout and website checks to isolate the updater check.
release_source() {
  (
    repo_root="$host"
    git() { return 0; }
    node() { return 0; }
    check_release_source "$same" original
  ) 2>&1
}
mkdir -p "$host/crates/updater-6529"
printf 'import sys\nassert sys.flags.isolated and sys.dont_write_bytecode\n' > "$host/crates/updater-6529/verify.py"
run release_source
expect_pass "production accepts a verified updater"
printf 'raise SystemExit("fixture rejected")\n' >> "$host/crates/updater-6529/verify.py"
run release_source
expect_refused "production stops when the updater check fails" "fixture rejected" "shared updater source check failed"

# Every production build runs both checks (comment lines do not count). The second
# grep reads to the end. With -q it stops at the first match; the first grep,
# still writing a long script, then dies of SIGPIPE, and pipefail counts that
# as a failure.
for script in build-windows.sh build-macos.sh build-linux.sh; do
  if grep -v '^[[:space:]]*#' "$pkg_dir/$script" \
    | grep -F '[ $production -eq 0 ] || check_release_source "$web"' >/dev/null; then
    ok "$script runs check_release_source for --production"
  else
    bad "$script does not run check_release_source for --production"
  fi
  if grep -v '^[[:space:]]*#' "$pkg_dir/$script" \
    | grep -F '[ $production -eq 0 ] || check_network_pin "$web" "$repo_root"' >/dev/null; then
    ok "$script runs check_network_pin for --production"
  else
    bad "$script does not run check_network_pin for --production"
  fi
done

printf '%d passed, %d failed\n' "$pass" "$fail"
[ "$fail" -eq 0 ]
