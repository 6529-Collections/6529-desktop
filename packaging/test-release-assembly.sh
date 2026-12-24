#!/usr/bin/env bash
# Tests packaging/release-signed.sh's release assembly (step 5) on its own:
# the lines between "release assembly" and "end of release assembly", run
# with stand-in signed files. No signing, AWS or GitHub; runs on Windows
# (Git Bash), Linux and macOS.
#
#   packaging/test-release-assembly.sh
set -euo pipefail
. "$(dirname "$0")/lib.sh"

py="$(find_python)"
[ -n "$py" ] || die "no Python 3.8 or later found"
# macOS has shasum, not always sha256sum: the same output and -c.
if ! command -v sha256sum >/dev/null 2>&1; then
  sha256sum() { shasum -a 256 "$@"; }
fi
block="$(sed -n '/^# --- release assembly: /,/^# --- end of release assembly ---$/p' "$pkg_dir/release-signed.sh")"
[ -n "$block" ] || die "release-signed.sh has no marked release assembly block"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
passed=0
ok() { passed=$((passed + 1)); printf '  ok  %s\n' "$1"; }
fail() { printf '  FAIL %s\n' "$1" >&2; exit 1; }

appimage_name=6529-Desktop_0.1.0-rc.6_linux-x86_64.AppImage

# One assembly: <case> <dmg name or empty> [no: the signed dmg did not come
# back] [linux: with Linux inputs; swapped: the same, but the AppImage
# changed after stage 1 checked its SHA-256]. Its status is the block's;
# leaves $work/<case>/out and log.txt.
assemble() {
  local c="$work/$1" dmg="$2" make="${3:-yes}" appimage="" appimage_sha="" linux_inputs=""
  mkdir -p "$c/app/macos" "$c/inst/windows" "$c/out" "$c/work"
  printf 'signed setup\n' > "$c/inst/windows/6529-Desktop_0.1.0-rc.6_windows-x64-setup.exe"
  if [ -n "$dmg" ] && [ "$make" = yes ]; then printf 'signed disk image\n' > "$c/app/macos/$dmg"; fi
  if [ "${4:-}" = linux ] || [ "${4:-}" = swapped ]; then
    appimage="$appimage_name" linux_inputs="$c/release-linux"
    mkdir -p "$linux_inputs/linux"
    printf 'linux appimage\n' > "$linux_inputs/linux/$appimage"
    appimage_sha="$(sha256_of "$linux_inputs/linux/$appimage")"
    if [ "$4" = swapped ]; then printf 'other appimage\n' > "$linux_inputs/linux/$appimage"; fi
    printf '{"desktop_commit": "%s", "web_bundle": {"commit": "w"}, "built_at": "2026-12-07T12:00:00Z"}\n' \
      "$(printf '3%.0s' $(seq 1 40))" > "$linux_inputs/build-info.linux.json"
    printf '# packages (dpkg-query)\r\nlibwebkit2gtk-4.1-0 2.50.0\r\n' > "$linux_inputs/bundle-facts.linux.txt"
  fi
  "$py" -I -c 'import json, sys
facts = {"desktop_commit": "3" * 40, "version": "0.1.0-rc.6", "windows": {"files": []},
         "node": {"version": "v24.24.0"}, "engine":{"version":"0.1.0", "commit":"e"*40},
         "web_bundle":{"windows":{"source":{"website_commit":"4"*40,"next_version":"16","website_tree_sha256":"5"*64}}}}
if sys.argv[2]:
    facts["macos"] = {"dmg": {"name": sys.argv[2], "sha256": "u" * 64, "size": 18}}
json.dump(facts, open(sys.argv[1], "w"))' "$(native_path "$c/work/build-info.json")" "$dmg"
  # A script of its own, run by a new bash: set -e holds inside it, which it
  # would not in a subshell to the left of ||.
  {
    printf 'set -euo pipefail\n'
    printf '. %q\n' "$pkg_dir/lib.sh"
    if ! command -v sha256sum >/dev/null 2>&1; then
      printf '%s\n' 'sha256sum() { shasum -a 256 "$@"; }'
    fi
    printf 'OUT=%q WORK=%q app_signed=%q installer_signed=%q\n' "$c/out" "$c/work" "$c/app" "$c/inst"
    printf 'setup_name=%q dmg_name=%q dry=1 py=%q\n' 6529-Desktop_0.1.0-rc.6_windows-x64-setup.exe "$dmg" "$py"
    printf 'appimage=%q appimage_sha=%q linux_inputs=%q\n' "$appimage" "$appimage_sha" "$linux_inputs"
    printf '%s\n' "$block"
  } > "$c/assemble.sh"
  bash "$c/assemble.sh" > "$c/log.txt" 2>&1
}
must_assemble() { assemble "$@" || { cat "$work/$1/log.txt" >&2; fail "$1: the block failed"; }; }
names_in_sums() { cut -d' ' -f3- "$1/SHA256SUMS" | sort | tr '\n' ' '; }
release_files() {
  "$py" -I -c 'import json, sys; print(" ".join(f["name"] for f in json.load(open(sys.argv[1]))["release"]["files"]))' \
    "$(native_path "$1/release.json")" | tr -d '\r'
}

echo "release-signed.sh release assembly"
must_assemble universal 6529-Desktop_0.1.0-rc.6_macos-universal.dmg
out="$work/universal/out"
[ -f "$out/6529-Desktop_0.1.0-rc.6_macos-arm64.dmg" ] || fail "universal: no _macos-arm64.dmg copy"
cmp -s "$out/6529-Desktop_0.1.0-rc.6_macos-arm64.dmg" "$out/6529-Desktop_0.1.0-rc.6_macos-universal.dmg" \
  || fail "universal: the copy is not the same bytes"
ok "a universal image is also written as _macos-arm64.dmg, the same bytes"
[ "$(names_in_sums "$out")" = "6529-Desktop_0.1.0-rc.6_macos-arm64.dmg 6529-Desktop_0.1.0-rc.6_macos-universal.dmg 6529-Desktop_0.1.0-rc.6_windows-x64-setup.exe release.json " ] \
  || fail "universal: SHA256SUMS lists $(names_in_sums "$out")"
(cd "$out" && sha256sum -c SHA256SUMS > /dev/null) || fail "universal: SHA256SUMS does not check"
ok "SHA256SUMS lists both names and checks"
[ "$(release_files "$out")" = "6529-Desktop_0.1.0-rc.6_macos-arm64.dmg 6529-Desktop_0.1.0-rc.6_macos-universal.dmg 6529-Desktop_0.1.0-rc.6_windows-x64-setup.exe" ] \
  || fail "universal: release.json lists $(release_files "$out")"
"$py" -I -c 'import json, sys; d = json.load(open(sys.argv[1]))["macos"]["dmg"]; sys.exit(d.get("also_listed_as") != "6529-Desktop_0.1.0-rc.6_macos-arm64.dmg")' \
  "$(native_path "$out/release.json")" || fail "universal: release.json lacks macos.dmg.also_listed_as"
ok "release.json lists both names and says which is the copy"

must_assemble arm64 6529-Desktop_0.1.0-rc.5_macos-arm64.dmg
out="$work/arm64/out"
[ "$(names_in_sums "$out")" = "6529-Desktop_0.1.0-rc.5_macos-arm64.dmg 6529-Desktop_0.1.0-rc.6_windows-x64-setup.exe release.json " ] \
  || fail "arm64: SHA256SUMS lists $(names_in_sums "$out")"
ok "an Apple silicon image gets no copy"

must_assemble windows ""
out="$work/windows/out"
[ "$(names_in_sums "$out")" = "6529-Desktop_0.1.0-rc.6_windows-x64-setup.exe release.json " ] \
  || fail "windows-only: SHA256SUMS lists $(names_in_sums "$out")"
ok "a Windows-only release has no disk image"

must_assemble linux 6529-Desktop_0.1.0-rc.6_macos-universal.dmg yes linux
out="$work/linux/out"
cmp -s "$out/$appimage_name" "$work/linux/release-linux/linux/$appimage_name" || fail "linux: the AppImage is not copied as it is"
[ "$(names_in_sums "$out")" = "6529-Desktop_0.1.0-rc.6_linux-x86_64.AppImage 6529-Desktop_0.1.0-rc.6_macos-arm64.dmg 6529-Desktop_0.1.0-rc.6_macos-universal.dmg 6529-Desktop_0.1.0-rc.6_windows-x64-setup.exe release.json " ] \
  || fail "linux: SHA256SUMS lists $(names_in_sums "$out")"
(cd "$out" && sha256sum -c SHA256SUMS > /dev/null) || fail "linux: SHA256SUMS does not check"
[ "$(release_files "$out")" = "6529-Desktop_0.1.0-rc.6_linux-x86_64.AppImage 6529-Desktop_0.1.0-rc.6_macos-arm64.dmg 6529-Desktop_0.1.0-rc.6_macos-universal.dmg 6529-Desktop_0.1.0-rc.6_windows-x64-setup.exe" ] \
  || fail "linux: release.json lists $(release_files "$out")"
ok "the AppImage is in the release, SHA256SUMS and release.json's files"
"$py" -I -c 'import hashlib, json, sys
release = json.load(open(sys.argv[1]))
assert release["source_url"].endswith("/" + release["commit"])
for f in release["release"]["files"]:
    parts = release["components_by_installer"][f["name"]]
    assert parts["sha256"] == f["sha256"] and parts["node"] == "v24.24.0"
    assert parts["website"] == "4"*40 and parts["core"]["commit"] == "e"*40
d = release["linux"]
a = d["appimage"]
want = hashlib.sha256(open(sys.argv[2], "rb").read()).hexdigest()
listed = [f for f in release["release"]["files"] if f["name"] == sys.argv[3]]
if len(listed) != 1 or listed[0]["sha256"] != want or listed[0]["size"] != a["size"]:
    sys.exit("The release list input must identify the assembled AppImage by name, size and SHA-256.")
ok = (a["name"] == sys.argv[3] and a["sha256"] == want and a["size"] == 15 and d["signed"] is False
      and d["web_bundle"] == {"commit": "w"} and d["built_at"] == "2026-12-07T12:00:00Z"
      and d["bundle_facts"] == ["# packages (dpkg-query)", "libwebkit2gtk-4.1-0 2.50.0"])
sys.exit(0 if ok else 1)' "$(native_path "$out/release.json")" "$(native_path "$out/$appimage_name")" "$appimage_name" \
  || fail "linux: release.json's linux facts are not the AppImage's and its build's"
ok "release.json records the AppImage (unsigned), its web bundle and bundle facts"

# Stage 1 checked the AppImage's SHA-256; a file swapped or damaged since
# then stops the block at its copy, before release.json is written.
if assemble swapped 6529-Desktop_0.1.0-rc.6_macos-universal.dmg yes swapped; then fail "swapped AppImage: the block succeeded"; fi
[ ! -e "$work/swapped/out/release.json" ] && [ ! -e "$work/swapped/out/SHA256SUMS" ] \
  || fail "swapped AppImage: the block went on to write release.json or SHA256SUMS"
grep -F "is not the AppImage the Linux build made" "$work/swapped/log.txt" > /dev/null \
  || fail "swapped AppImage: stopped for another reason: $(cat "$work/swapped/log.txt")"
ok "an AppImage changed since stage 1 is refused before release.json is written"

# set -e holds in the block: a signed image that did not come back stops it
# at its copy, before release.json is written.
if assemble missing 6529-Desktop_0.1.0-rc.6_macos-universal.dmg no; then fail "missing image: the block succeeded"; fi
[ ! -e "$work/missing/out/release.json" ] || fail "missing image: the block went on after the failed copy"
ok "the block stops at its first failing line"

# build_info.py linux: stage 1's check that the Linux inputs are the
# release's build. <case> sets up $work/li-<case>; run it with check_linux.
echo "build_info.py linux"
commit="$(printf '4%.0s' $(seq 1 40))"
web_source='{"website_commit":"1111111111111111111111111111111111111111","website_clean":true,"website_repository":"6529-Collections/6529seize-frontend","website_uncommitted_merges":[],"website_tree_sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","wallet_fixtures":{"test":"test"},"next_build_id":"sample", "network_move_env": {"NEXT_PUBLIC_CHAIN_NETWORK_ID": "0xab"}, "built_at": "2026-12-01T00:00:00Z"}'
linux_case() { # <case> <AppImage name> <AppImage bytes: elf|text> <Linux desktop_commit>
  local d="$work/li-$1"
  mkdir -p "$d/in/linux"
  "$py" -I -c 'import json, sys
src = json.loads(sys.argv[3])
facts = {"version": "0.1.0-rc.6", "identity": "production", "identifier": "io.6529.desktop",
         "desktop_commit": sys.argv[2], "desktop_dirty": False,
         "engine": {"commit": "e" * 40}, "node": {"version": "v24.22.3"}, "update_channel": "stable",
         "web_bundle": {"windows": {"source": src}, "macos": {"source": dict(src)}}}
json.dump(facts, open(sys.argv[1], "w"))' "$(native_path "$d/build-info.json")" "$commit" "$web_source"
  "$py" -I -c 'import json, sys
src = json.loads(sys.argv[3])
json.dump({"desktop_commit": sys.argv[2], "desktop_dirty": False, "identity": "production",
           "engine_commit": "e" * 40, "node_version": "v24.22.3", "update_channel": "stable",
           "web_bundle": src, "built_at": "2026-12-07T12:00:00Z"}, open(sys.argv[1], "w"))' \
    "$(native_path "$d/in/build-info.linux.json")" "$4" "$web_source"
  printf 'facts\n' > "$d/in/bundle-facts.linux.txt"
  if [ "$3" = elf ] || [ "$3" = program ]; then
    # An x86-64 ELF header; elf: with the AppImage type 2 mark (AI, 2) at
    # byte 8, program: without it.
    "$py" -I -c 'import struct, sys
mark = b"AI\x02" if sys.argv[2] == "elf" else bytes(3)
head = b"\x7fELF" + bytes([2, 1, 1, 0]) + mark + bytes(5) + struct.pack("<HH", 2, 0x3E)
open(sys.argv[1], "wb").write(head + bytes(100))' "$(native_path "$d/in/linux/$2")" "$3"
  else
    printf 'not a program\n' > "$d/in/linux/$2"
  fi
  # The SHA-256 the build writes beside it (build-linux.sh --release-inputs).
  printf '%s  %s\n' "$(sha256_of "$d/in/linux/$2")" "$2" > "$d/in/$2.sha256"
}
check_linux() { # <case> [--allow-mismatch]: sets out and status
  set +e
  out="$("$py" -I "$(native_path "$pkg_dir/signing/build_info.py")" linux \
    "$(native_path "$work/li-$1/build-info.json")" "$(native_path "$work/li-$1/in")" "${@:2}" 2>&1 | tr -d '\r')"
  status=$?
  set -e
}

linux_case same "$appimage_name" elf "$commit"
check_linux same
built="$(sha256_of "$work/li-same/in/linux/$appimage_name")"
[ "$status" -eq 0 ] && [ "$out" = "$appimage_name $built" ] || fail "the same build is refused or misreported: $out"
ok "the same build passes (build times aside); its AppImage's name and SHA-256 are printed"

linux_case commit "$appimage_name" elf "$(printf '5%.0s' $(seq 1 40))"
check_linux commit
[ "$status" -ne 0 ] && [[ "$out" == *"refusing: desktop_commit"* ]] || fail "another commit is not refused: $out"
check_linux commit --allow-mismatch
[ "$status" -eq 0 ] && [[ "$out" == *"warning: desktop_commit"* ]] \
  && [[ "$out" == *"$appimage_name $(sha256_of "$work/li-commit/in/linux/$appimage_name")" ]] \
  || fail "--allow-mismatch does not warn and go on: $out"
ok "another commit is refused, and only warns with --allow-mismatch (dry runs)"

# The AppImage must be the bytes its build hashed: refused even with
# --allow-mismatch, so a dry run refuses too.
linux_case damaged "$appimage_name" elf "$commit"
printf 'x' >> "$work/li-damaged/in/linux/$appimage_name"
check_linux damaged --allow-mismatch
[ "$status" -ne 0 ] && [[ "$out" == *"a changed or damaged copy"* ]] || fail "a damaged AppImage is not refused: $out"
linux_case swapped "$appimage_name" elf "$commit"
"$py" -I -c 'import sys; open(sys.argv[1], "r+b").write(b"\x7fELF\x02\x01\x01\x00AI\x02\x00\x00\x00\x00\x00\x02\x00\x3e\x00\x01")' \
  "$(native_path "$work/li-swapped/in/linux/$appimage_name")"
check_linux swapped --allow-mismatch
[ "$status" -ne 0 ] && [[ "$out" == *"a changed or damaged copy"* ]] || fail "a swapped AppImage is not refused: $out"
ok "an AppImage whose bytes differ from its build's SHA-256 is refused, dry run or not"

linux_case nosums "$appimage_name" elf "$commit"
rm -- "$work/li-nosums/in/$appimage_name.sha256"
check_linux nosums --allow-mismatch
[ "$status" -ne 0 ] && [[ "$out" == *"has no $appimage_name.sha256"* ]] || fail "a missing .sha256 is not refused: $out"
linux_case othersums "$appimage_name" elf "$commit"
printf '%s  %s\n' "$(sha256_of "$work/li-othersums/in/linux/$appimage_name")" other.AppImage \
  > "$work/li-othersums/in/$appimage_name.sha256"
check_linux othersums --allow-mismatch
[ "$status" -ne 0 ] && [[ "$out" == *"must hold one line"* ]] || fail "a .sha256 for another file is not refused: $out"
ok "the AppImage's .sha256 must be there and name it"

linux_case web "$appimage_name" elf "$commit"
"$py" -I -c 'import json, sys
p = sys.argv[1]; d = json.load(open(p)); d["web_bundle"]["website_tree_sha256"] = "b" * 64; json.dump(d, open(p, "w"))' \
  "$(native_path "$work/li-web/in/build-info.linux.json")"
check_linux web
[ "$status" -ne 0 ] && [[ "$out" == *"another source"* ]] || fail "another web source is not refused: $out"
ok "another web bundle source is refused"

linux_case dev 6529-Desktop-Dev_0.1.0-rc.6_linux-x86_64.AppImage elf "$commit"
check_linux dev
[ "$status" -ne 0 ] && [[ "$out" == *"must hold $appimage_name"* ]] || fail "a dev-named AppImage is not refused: $out"
linux_case extra "$appimage_name" elf "$commit"
printf 'x\n' > "$work/li-extra/in/linux/notes.txt"
check_linux extra
[ "$status" -ne 0 ] && [[ "$out" == *"nothing else"* ]] || fail "an extra file is not refused: $out"
ok "linux/ must hold the production AppImage name for this version, and nothing else"

linux_case text "$appimage_name" text "$commit"
check_linux text
[ "$status" -ne 0 ] && [[ "$out" == *"not an ELF file"* ]] || fail "a file that is no program is not refused: $out"
linux_case program "$appimage_name" program "$commit"
check_linux program
[ "$status" -ne 0 ] && [[ "$out" == *"not a type 2 AppImage"* ]] || fail "a program without the AppImage mark is not refused: $out"
ok "a file that is not an x86-64 type 2 AppImage is refused"

# Exercise only the return list with local names and in-memory metadata.
"$py" -I - "$(native_path "$pkg_dir/signing/returned_files.py")" "$(native_path "$work")" <<'PY'
from pathlib import Path
import runpy
import sys
import tarfile

plan = runpy.run_path(sys.argv[1])["plan"]
bundle = Path(sys.argv[2]) / "submitted"
outdir = Path(sys.argv[2]) / "returned"
outdir.mkdir()
app = "windows/nsis/uninstall.exe"
vendor = "windows/node/node.exe"
dmg = "macos/Desktop.dmg"
for name in [app, dmg, vendor, "build-info.json"]:
    path = bundle / name
    path.parent.mkdir(parents=True, exist_ok=True)
    path.touch()

folder = tarfile.TarInfo("./windows")
folder.type = tarfile.DIRTYPE
program = tarfile.TarInfo("./" + app)
image = tarfile.TarInfo(dmg)
assert plan(bundle, outdir, [folder, program]) == [(program, outdir.resolve() / app)]
assert plan(bundle, outdir, [image]) == [(image, outdir.resolve() / dmg)]

for extra in [program, tarfile.TarInfo(vendor), tarfile.TarInfo("build-info.json"),
              tarfile.TarInfo("windows/other.exe")]:
    try:
        plan(bundle, outdir, [program, extra])
    except ValueError:
        continue
    raise SystemExit("accepted a duplicate or unexpected signing result")
assert not list(outdir.iterdir())

installer = Path(sys.argv[2]) / "installer-inputs"
setup = "windows/Desktop-setup.exe"
(installer / "windows").mkdir(parents=True)
(installer / setup).touch()
member = tarfile.TarInfo(setup)
assert plan(installer, outdir, [member]) == [(member, outdir.resolve() / setup)]
(outdir / "windows").mkdir()
(outdir / setup).touch()
try:
    plan(installer, outdir, [member])
except ValueError:
    pass
else:
    raise SystemExit("accepted a second copy of the installer")
PY
ok "each signing pass accepts its own files once"

echo "$passed passed"
