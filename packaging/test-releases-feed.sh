#!/usr/bin/env bash
# Tests packaging/releases-feed.sh without AWS: every signature is the TEST
# key's (--dry-run), every refusal stops before an AWS call, and `served`
# runs against a local server that serves a bundle as the website does.
#
#   packaging/test-releases-feed.sh
set -euo pipefail
. "$(dirname "$0")/lib.sh"

tool="$pkg_dir/releases-feed.sh"
py_bin="$(find_python)"
[ -n "$py_bin" ] || die "no Python 3.8 or later found"
PYF="$(native_path "$pkg_dir/signing/releases_feed.py")"
w() { native_path "$1"; }
# macOS (checks.yml runs this there too) has shasum, not always sha256sum.
if ! command -v sha256sum >/dev/null 2>&1; then
  sha256sum() { shasum -a 256 "$@"; }
fi

work=$(mktemp -d)
server_pid=""
cleanup() {
  [ -n "$server_pid" ] && kill "$server_pid" 2>/dev/null || true
  rm -rf "$work"
}
trap cleanup EXIT
# Never reach AWS from a test, whatever the caller's environment holds.
unset DESKTOP_RELEASE_SIGNING_ACCOUNT DESKTOP_RELEASES_BUCKET DESKTOP_RELEASES_ACCOUNT RELEASES_AWS_PROFILE SIGNER_SOURCE_PROFILE
export AWS_CONFIG_FILE="$work/no-aws-config" AWS_SHARED_CREDENTIALS_FILE="$work/no-aws-credentials"

passed=0
ok() { passed=$((passed + 1)); printf '  ok  %s\n' "$1"; }
fail() { printf '  FAIL %s\n' "$1" >&2; exit 1; }
expect_refusal() { # <name> <text the refusal must contain> <command...>
  local name=$1 want=$2 out
  shift 2
  if out=$("$@" 2>&1); then fail "$name: accepted"; fi
  case "$out" in
    *"$want"*) ok "$name" ;;
    *) printf '%s\n' "$out" >&2; fail "$name: refused for another reason" ;;
  esac
}
seq_of() { "$py_bin" -I "$PYF" sequence "$(w "$1/releases.json")" | tr -d '\r'; }
# OpenSSL 3.5 or later (OPENSSL, or `openssl` on PATH): the co-signature's.
# Outside CI, run the whole test with OPENSSL=no-such-openssl too.
have_openssl() { "$py_bin" -I "$PYF" openssl > /dev/null 2>&1; }
if [ "${CI:-}" = true ] || [ "${CI:-}" = 1 ] || [ "${GITHUB_ACTIONS:-}" = true ]; then
  have_openssl || fail "CI needs OpenSSL 3.5 or later to test co-signatures and publication"
fi
versions_of() { "$py_bin" -I -c "import json,sys;print(' '.join(r['version'] for r in json.load(open(sys.argv[1]))['releases']))" "$(w "$1/releases.json")"; }

# A release folder as packaging/release-signed.sh writes one.
release() { # <dir> <version>
  mkdir -p "$1"
  printf 'installer %s\n' "$2" > "$1/6529-Desktop_$2_windows-x64-setup.exe"
  printf '{\n  "commit": "%s",\n  "version": "%s",\n  "identity": "production",\n  "desktop_commit": "%s"\n}\n' \
    "$(printf '3%.0s' $(seq 1 40))" "$2" "$(printf '3%.0s' $(seq 1 40))" > "$1/release.json"
  (cd "$1" && sha256sum "6529-Desktop_$2_windows-x64-setup.exe" release.json > SHA256SUMS)
}

echo "releases-feed.sh (no AWS)"
"$py_bin" -I "$PYF" self-test > /dev/null && ok "releases_feed.py self-test"
release "$work/r010" 0.1.0
release "$work/r020" 0.2.0
release "$work/r030" 0.3.0
release "$work/rdev" 0.3.0
# (Not sed -i: BSD sed on macOS reads its argument as a backup suffix.)
sed 's/"identity": "production"/"identity": "dev"/' "$work/rdev/release.json" > "$work/rdev/release.json.new"
mv "$work/rdev/release.json.new" "$work/rdev/release.json"
(cd "$work/rdev" && sha256sum 6529-Desktop_0.3.0_windows-x64-setup.exe release.json > SHA256SUMS)
printf 'What changed.\n' > "$work/notes.txt"
feed="$work/feed"
mkdir -p "$feed"

expect_refusal "add without a mode" "refusing to sign without --sign-for-release 0.1.0" \
  env FEED_DIR="$feed" "$tool" add "$work/r010" 0.1.0 --notes-file "$work/notes.txt"
expect_refusal "add with another version" "does not repeat 0.1.0" \
  env FEED_DIR="$feed" "$tool" add "$work/r010" 0.1.0 --notes-file "$work/notes.txt" --sign-for-release 0.1.1
expect_refusal "add for real without the account" "DESKTOP_RELEASE_SIGNING_ACCOUNT" \
  env FEED_DIR="$feed" "$tool" add "$work/r010" 0.1.0 --notes-file "$work/notes.txt" --sign-for-release 0.1.0
expect_refusal "both modes" "one of --dry-run, --prepare, --sign-for-release" \
  env FEED_DIR="$feed" "$tool" add "$work/r010" 0.1.0 --notes-file "$work/notes.txt" --dry-run --sign-for-release 0.1.0

FEED_DIR="$feed" "$tool" add "$work/r010" 0.1.0 --notes-file "$work/notes.txt" --dry-run > /dev/null
[ -f "$feed/releases.bundle.json" ] || fail "dry-run add wrote no bundle"
ok "dry-run add signs and bundles"
if have_openssl; then
  "$py_bin" -I - "$(w "$PYF")" "$(w "$feed/releases.json")" <<'PY' && ok "a dry-run list is co-signed by the test key, last; a changed co-signature or the pinned key refuses it"
import importlib.util, json, sys
spec = importlib.util.spec_from_file_location("rf", sys.argv[1]); rf = importlib.util.module_from_spec(spec); spec.loader.exec_module(rf)
data = open(sys.argv[2], "rb").read()
(e,) = json.loads(rf.pq_split(data)[1])
assert e["key"] == rf.PQ_TEST_KEY_ID and list(json.loads(data))[-1] == "pq_signatures"
assert rf.pq_check(data, True) == rf.PQ_TEST_KEY_ID
rf.QUIET = True
s = e["signature"]
for bad, key in ((data.replace(s.encode(), (("B" if s[0] != "B" else "C") + s[1:]).encode()), True), (data, False)):
    try:
        rf.pq_check(bad, key)
    except SystemExit:
        continue
    raise SystemExit("accepted a co-signature that is not the key's")
PY
else
  printf '  --  no OpenSSL 3.5 or later: dry-run lists are not co-signed and their co-signature is not tested\n'
fi
"$py_bin" -I "$PYF" check-bundle "$(w "$feed/releases.bundle.json")" --test-key > /dev/null && ok "the bundle verifies under the TEST key"
if have_openssl; then
  "$py_bin" -I "$PYF" check-bundle "$(w "$feed/releases.bundle.json")" --test-key --require-pq > /dev/null \
    && ok "a real publish's check takes a co-signed bundle"
else
  expect_refusal "a real publish's check of a bundle without a co-signature" "no post-quantum co-signature" \
    "$py_bin" -I "$PYF" check-bundle "$(w "$feed/releases.bundle.json")" --test-key --require-pq
fi
# A dry run without OpenSSL 3.5 or later still goes on, with a warning and a
# list without a co-signature: no app installs from a dry-run list (TEST key,
# no rehearsal version), and from 0.1.0-rc.6 no app takes it.
nfeed="$work/dry-no-openssl"
mkdir -p "$nfeed"
out=$(env OPENSSL=no-such-openssl FEED_DIR="$nfeed" "$tool" add "$work/r010" 0.1.0 --notes-file "$work/notes.txt" --dry-run 2>&1) \
  || { printf '%s\n' "$out" >&2; fail "a dry run without OpenSSL"; }
case "$out" in *"this dry-run list is NOT co-signed, so no app from 0.1.0-rc.6 takes it"*) ;; *) printf '%s\n' "$out" >&2; fail "a dry run without OpenSSL: no warning" ;; esac
"$py_bin" -I - "$(w "$PYF")" "$(w "$nfeed/releases.json")" <<'PY' || fail "a dry run without OpenSSL wrote a co-signature"
import importlib.util, sys
spec = importlib.util.spec_from_file_location("rf", sys.argv[1]); rf = importlib.util.module_from_spec(spec); spec.loader.exec_module(rf)
assert rf.pq_split(open(sys.argv[2], "rb").read())[1] is None
PY
ok "a dry run without OpenSSL 3.5 or later warns and writes a list without a co-signature"
expect_refusal "a publish's check of that dry run's bundle" "no post-quantum co-signature" \
  "$py_bin" -I "$PYF" check-bundle "$(w "$nfeed/releases.bundle.json")" --test-key --require-pq
expect_refusal "the bundle under the release key" "not 0xf91Ed41FE48448395Ac484f678a2E52fA922d055" \
  "$py_bin" -I "$PYF" check-bundle "$(w "$feed/releases.bundle.json")"
"$py_bin" -I - "$(w "$feed")" <<'PY' && ok "the bundle decodes to the exact list and signature"
import base64, json, os, sys
d = sys.argv[1]
b = open(os.path.join(d, "releases.bundle.json"), "rb").read()
o = json.loads(b)
assert list(o) == ["version", "list", "signature"] and o["version"] == 1
assert base64.b64decode(o["list"]) == open(os.path.join(d, "releases.json"), "rb").read()
assert base64.b64decode(o["signature"]) == open(os.path.join(d, "releases.json.sig"), "rb").read()
assert b"\n" not in b and b" " not in b
PY

sleep 1
FEED_DIR="$feed" "$tool" add "$work/r020" 0.2.0 --notes-file "$work/notes.txt" --dry-run > /dev/null
s1=$(seq_of "$feed")
[ "$(versions_of "$feed")" = "0.2.0 0.1.0" ] || fail "second add"
ok "a second release goes first"

expect_refusal "resign without a mode" "refusing to sign without --sign-for-release 0.2.0" env FEED_DIR="$feed" "$tool" resign
expect_refusal "resign naming an older release" "does not repeat 0.2.0" env FEED_DIR="$feed" "$tool" resign --sign-for-release 0.1.0
expect_refusal "resign for real without the account" "DESKTOP_RELEASE_SIGNING_ACCOUNT" \
  env FEED_DIR="$feed" "$tool" resign --sign-for-release 0.2.0
"$py_bin" -I -c "import json,sys;r=json.load(open(sys.argv[1]))['releases'];open(sys.argv[2],'w').write(json.dumps(r,sort_keys=True))" \
  "$(w "$feed/releases.json")" "$(w "$work/before.json")"
FEED_DIR="$feed" "$tool" resign --dry-run > /dev/null
s2=$(seq_of "$feed")
[ "$s2" -gt "$s1" ] || fail "resign kept sequence $s1"
"$py_bin" -I -c "import json,sys;r=json.load(open(sys.argv[1]))['releases'];assert json.dumps(r,sort_keys=True)==open(sys.argv[2]).read()" \
  "$(w "$feed/releases.json")" "$(w "$work/before.json")" || fail "resign changed a release"
ok "resign: a new sequence ($s1 -> $s2), the same releases"

expect_refusal "withdraw without a mode" "refusing to sign without --sign-for-release 0.2.0" env FEED_DIR="$feed" "$tool" withdraw 0.2.0
expect_refusal "withdraw for real without the account" "DESKTOP_RELEASE_SIGNING_ACCOUNT" \
  env FEED_DIR="$feed" "$tool" withdraw 0.2.0 --sign-for-release 0.2.0
expect_refusal "withdraw an unlisted version" "the list has no 0.9.0" env FEED_DIR="$feed" "$tool" withdraw 0.9.0 --dry-run
FEED_DIR="$feed" "$tool" withdraw 0.2.0 --dry-run > /dev/null
s3=$(seq_of "$feed")
[ "$s3" -gt "$s2" ] && [ "$(versions_of "$feed")" = "0.1.0" ] || fail "withdraw"
ok "withdraw: a superseding list without 0.2.0 ($s2 -> $s3)"

out=$(FEED_DIR="$feed" "$tool" publish --dry-run)
case "$out" in *"put-object"*"--key feed/releases.bundle.json"*"--content-type application/json"*) ok "publish --dry-run prints the one upload" ;; *) fail "publish dry run" ;; esac
expect_refusal "publish with --sign-for-release" "publish does not sign" env FEED_DIR="$feed" "$tool" publish --sign-for-release 0.1.0
expect_refusal "publish without the bucket" "DESKTOP_RELEASES_BUCKET" \
  env FEED_DIR="$feed" DESKTOP_RELEASES_ACCOUNT=111111111111 "$tool" publish
expect_refusal "publish without the bucket's account" "DESKTOP_RELEASES_ACCOUNT" \
  env FEED_DIR="$feed" DESKTOP_RELEASES_BUCKET=example "$tool" publish
expect_refusal "publish with a malformed account" "DESKTOP_RELEASES_ACCOUNT" \
  env FEED_DIR="$feed" DESKTOP_RELEASES_BUCKET=example DESKTOP_RELEASES_ACCOUNT=default "$tool" publish
expect_refusal "publish a TEST bundle for real" "not 0xf91Ed41FE48448395Ac484f678a2E52fA922d055" \
  env FEED_DIR="$feed" DESKTOP_RELEASES_BUCKET=example DESKTOP_RELEASES_ACCOUNT=111111111111 "$tool" publish
grep -q 'not DESKTOP_RELEASES_ACCOUNT' "$tool" && ok "publish and upload-release compare sts get-caller-identity with the account (guard present)"

# prepare, then sign exactly that list.
pfeed="$work/prepared"
mkdir -p "$pfeed"
expect_refusal "prepare under the release key refuses a dev build" "only production builds" \
  env FEED_DIR="$pfeed" "$tool" add "$work/rdev" 0.3.0 --notes-file "$work/notes.txt" --prepare
expect_refusal "prepare refuses a release without Client provenance" "Client review failed for this release" \
  env FEED_DIR="$pfeed" "$tool" add "$work/r030" 0.3.0 --notes-file "$work/notes.txt" --prepare
[ ! -e "$pfeed/releases.json.next" ] || fail "unreviewed release changed the list"

# The synthetic releases below have no public Git tags. Isolate the public
# lookup in a disposable copy of the tool. Keep the real tool for all other calls.
mirror="$work/fixture"
mkdir -p "$mirror/signing"
cp "$pkg_dir/lib.sh" "$tool" "$mirror/"
cp "$pkg_dir/signing/releases_feed.py" "$mirror/signing/"
cat > "$mirror/client_review.py" <<'PY'
import json, sys
assert sys.argv[1:] == ["--public", "--release"]
entry = json.load(sys.stdin)
facts = json.loads(entry["manifest"])
assert entry["installers"] and all(f["size"] > 0 and len(f["sha256"]) == 64 for f in entry["installers"])
assert facts["desktop_commit"] == "3" * 40 and facts["version"] in {"0.3.0", "0.5.0"}
PY
prepared="$mirror/releases-feed.sh"
FEED_DIR="$pfeed" "$prepared" add "$work/r030" 0.3.0 --notes-file "$work/notes.txt" --prepare > "$work/prepare.out"
[ -f "$pfeed/releases.json.next" ] && [ ! -f "$pfeed/releases.json" ] || fail "prepare signed or wrote nothing"
grep -q "sign --sign-for-release 0.3.0 --expect-sha256 " "$work/prepare.out" || fail "prepare printed no sign command"
ok "add --prepare writes the real list unsigned and prints the sign command"
nsha=$("$py_bin" -I "$PYF" next-sha256 "$(w "$pfeed")" | tr -d '\r')
zeros=0000000000000000000000000000000000000000000000000000000000000000
expect_refusal "sign without a mode" "refusing to sign without --sign-for-release 0.3.0" env FEED_DIR="$pfeed" "$tool" sign
expect_refusal "sign for real without the account" "DESKTOP_RELEASE_SIGNING_ACCOUNT" \
  env FEED_DIR="$pfeed" "$tool" sign --sign-for-release 0.3.0 --expect-sha256 "$nsha"
expect_refusal "sign for real without --expect-sha256" "needs --expect-sha256 $nsha" \
  env FEED_DIR="$pfeed" DESKTOP_RELEASE_SIGNING_ACCOUNT=222222222222 "$tool" sign --sign-for-release 0.3.0
expect_refusal "sign a list other than the one read" "nothing signed" \
  env FEED_DIR="$pfeed" DESKTOP_RELEASE_SIGNING_ACCOUNT=222222222222 "$tool" sign --sign-for-release 0.3.0 --expect-sha256 "$zeros"
before=$(ls "$pfeed" | sort | tr '\n' ' ')
out=$(FEED_DIR="$pfeed" "$tool" sign --dry-run --expect-sha256 "$nsha")
after=$(ls "$pfeed" | sort | tr '\n' ' ')
[ "$before" = "$after" ] || fail "sign --dry-run changed FEED_DIR"
copy=$(printf '%s\n' "$out" | sed -n 's/.*signing a copy in \(.*\) with the TEST key.*/\1/p')
[ -n "$copy" ] || fail "sign --dry-run named no copy"
# The signed list is the prepared bytes, with the co-signature member last.
"$py_bin" -I - "$(w "$PYF")" "$(w "$copy/releases.json")" "$(w "$pfeed/releases.json.next")" <<'PY' \
  || fail "the dry-run signature is not over the prepared bytes"
import importlib.util, sys
spec = importlib.util.spec_from_file_location("rf", sys.argv[1]); rf = importlib.util.module_from_spec(spec); spec.loader.exec_module(rf)
signed, prepared = (open(p, "rb").read() for p in sys.argv[2:4])
assert rf.without_member(signed) == prepared
PY
"$py_bin" -I "$PYF" check-bundle "$(w "$copy/releases.bundle.json")" --test-key > /dev/null || fail "dry-run bundle"
ok "sign --dry-run signs the exact prepared bytes in a copy, FEED_DIR untouched"
rm -rf "$copy"

# upload-release: the dry run lists the folder's own files; components are not uploaded.
mkdir -p "$work/r030/signed-components/windows"
printf 'component\n' > "$work/r030/signed-components/windows/app.exe"
(cd "$work/r030" && sha256sum signed-components/windows/app.exe >> SHA256SUMS)
out=$(env DESKTOP_RELEASES_BUCKET=example "$tool" upload-release "$work/r030" 0.3.0 --dry-run)
case "$out" in
  *"6529-Desktop_0.3.0_windows-x64-setup.exe"*"release.json"*"SHA256SUMS"*) ;;
  *) printf '%s\n' "$out" >&2; fail "upload-release dry run" ;;
esac
case "$out" in *signed-components*) fail "upload-release would upload a component" ;; esac
ok "upload-release --dry-run: installers, release.json, SHA256SUMS; no components"
expect_refusal "upload-release names another version" "not a clean production build of 0.3.1" \
  env DESKTOP_RELEASES_BUCKET=example DESKTOP_RELEASES_ACCOUNT=111111111111 "$tool" upload-release "$work/r030" 0.3.1
expect_refusal "upload-release without the account" "DESKTOP_RELEASES_ACCOUNT" \
  env DESKTOP_RELEASES_BUCKET=example "$tool" upload-release "$work/r030" 0.3.0

# upload-release against a stand-in AWS CLI (no network): it stores what
# put-object sends and answers head-object with it; FAKE_S3_TYPE replaces the
# content type S3 reports for SHA256SUMS (6529bot review of PR #2: spelling of the type).
mkdir -p "$work/fake-bin" "$work/fake-s3"
cat > "$work/fake-bin/aws" <<'FAKE'
#!/usr/bin/env bash
set -euo pipefail
s3="$FAKE_S3"
key="" body="" ctype="" sum="" query=""
args=("$@")
for ((i = 0; i < ${#args[@]}; i++)); do
  case "${args[$i]}" in
    --key) key=${args[$((i + 1))]} ;;
    --body) body=${args[$((i + 1))]} ;;
    --content-type) ctype=${args[$((i + 1))]} ;;
    --checksum-sha256) sum=${args[$((i + 1))]} ;;
    --query) query=${args[$((i + 1))]} ;;
  esac
done
rec="$s3/$(printf '%s' "$key" | tr '/' '_')"
case "$1 $2" in
  "sts get-caller-identity") echo 111111111111 ;;
  "s3api put-object") printf '%s\t%s\t%s\n' "$sum" "$(wc -c < "$body" | tr -d ' ')" "$ctype" > "$rec" ;;
  "s3api head-object")
    [ -f "$rec" ] || { echo "An error occurred (404) when calling the HeadObject operation: Not Found" >&2; exit 254; }
    IFS=$'\t' read -r gsum gsize gtype < "$rec"
    case "$query" in
      ChecksumSHA256) echo "$gsum" ;;
      *) [ "${key##*/}" = SHA256SUMS ] && gtype=${FAKE_S3_TYPE:-$gtype}
         printf '%s\t%s\t%s\n' "$gsum" "$gsize" "$gtype" ;;
    esac ;;
  *) echo "fake aws: unexpected $*" >&2; exit 2 ;;
esac
FAKE
chmod +x "$work/fake-bin/aws"
upload() { env PATH="$work/fake-bin:$PATH" FAKE_S3="$work/fake-s3" DESKTOP_RELEASES_BUCKET=example \
  DESKTOP_RELEASES_ACCOUNT=111111111111 "$@" "$tool" upload-release "$work/r030" 0.3.0; }
out=$(upload env FAKE_S3_TYPE="TEXT/PLAIN;charset=UTF-8" 2>&1) || { printf '%s\n' "$out" >&2; fail "upload-release with the type spelled otherwise"; }
case "$out" in *"SHA256SUMS: "*"read back"*) ;; *) printf '%s\n' "$out" >&2; fail "upload-release read back" ;; esac
ok "upload-release: uploads, reads back; a content type spelled with other case and spacing is the same type"
out=$(upload env 2>&1) || { printf '%s\n' "$out" >&2; fail "upload-release again"; }
case "$out" in *"already there, same SHA-256"*) ok "upload-release again: already there, same SHA-256" ;; *) printf '%s\n' "$out" >&2; fail "upload-release again" ;; esac
expect_refusal "upload-release: S3 reports another content type" "content type application/octet-stream, expected" \
  upload env FAKE_S3_TYPE=application/octet-stream
rm -rf "$work/fake-s3"
release "$work/r-empty" 0.3.0
: > "$work/r-empty/6529-Desktop_0.3.0_windows-x64-setup.exe"
(cd "$work/r-empty" && sha256sum 6529-Desktop_0.3.0_windows-x64-setup.exe release.json > SHA256SUMS)
mkdir -p "$work/empty-feed"
expect_refusal "a release folder with an empty file" "is empty" \
  env FEED_DIR="$work/empty-feed" "$tool" add "$work/r-empty" 0.3.0 --notes-file "$work/notes.txt" --dry-run
mkdir -p "$work/comp"
FEED_DIR="$work/comp" "$tool" add "$work/r030" 0.3.0 --notes-file "$work/notes.txt" --dry-run > /dev/null
names=$("$py_bin" -I -c "import json,sys;print(' '.join(f['name'] for f in json.load(open(sys.argv[1]))['releases'][0]['files']))" "$(w "$work/comp/releases.json")")
[ "$names" = "6529-Desktop_0.3.0_windows-x64-setup.exe SHA256SUMS release.json" ] || fail "the list names: $names"
ok "the list names the folder's own files and SHA256SUMS, not the signed components"

# Rehearsal lists (review finding 1): only 0.0.900-rehearsal.N, TEST key, and
# never mixed with production.
release "$work/reh1" 0.0.900-rehearsal.1
rfeed="$work/rehearsal"
mkdir -p "$rfeed"
# Rehearsal builds from 0.1.0-rc.6 refuse a list without the co-signature:
# without OpenSSL 3.5 or later a rehearsal refuses before writing anything,
# and the tool's own co-signing step refuses too.
mkdir -p "$work/reh-no-openssl"
expect_refusal "a rehearsal without OpenSSL 3.5 or later" "a rehearsal list needs the post-quantum co-signature" \
  env OPENSSL=no-such-openssl FEED_DIR="$work/reh-no-openssl" "$tool" --rehearsal add "$work/reh1" 0.0.900-rehearsal.1 --notes-file "$work/notes.txt"
[ -z "$(ls -A "$work/reh-no-openssl")" ] || fail "a rehearsal without OpenSSL wrote $(ls -A "$work/reh-no-openssl")"
expect_refusal "the tool's rehearsal co-signature without OpenSSL 3.5 or later" "a rehearsal list needs the post-quantum co-signature" \
  env OPENSSL=no-such-openssl "$py_bin" -I "$PYF" cosign-test "$(w "$work/reh-no-openssl")" --rehearsal
# A rehearsal list without a co-signature (as the tool made one before
# 0.1.0-rc.6 when OpenSSL was missing): a rehearsal publish refuses it,
# before any AWS call.
ofeed="$work/reh-not-cosigned"
mkdir -p "$ofeed"
"$py_bin" -I "$PYF" add "$(w "$ofeed")" "$(w "$work/reh1")" 0.0.900-rehearsal.1 --notes-file "$(w "$work/notes.txt")" --rehearsal > /dev/null
"$py_bin" -I "$PYF" digest "$(w "$ofeed")" --rehearsal > /dev/null
der=$("$py_bin" -I "$PYF" sign-test "$(w "$ofeed")" --rehearsal | tr -d '\r')
"$py_bin" -I "$PYF" attach "$(w "$ofeed")" "$der" --rehearsal > /dev/null
"$py_bin" -I "$PYF" bundle "$(w "$ofeed")" --rehearsal > /dev/null
expect_refusal "a rehearsal publish of a list without a co-signature" "no post-quantum co-signature" \
  env PATH="$work/fake-bin:$PATH" FEED_DIR="$ofeed" DESKTOP_REHEARSAL_BUCKET=rehearsal-example DESKTOP_RELEASES_ACCOUNT=111111111111 \
  "$tool" --rehearsal publish
if have_openssl; then
  FEED_DIR="$rfeed" "$tool" --rehearsal add "$work/reh1" 0.0.900-rehearsal.1 --notes-file "$work/notes.txt" > /dev/null
  "$py_bin" -I "$PYF" check-bundle "$(w "$rfeed/releases.bundle.json")" --rehearsal --require-pq > /dev/null \
    && ok "a rehearsal list is signed with the TEST key and co-signed by the test key"
  expect_refusal "a rehearsal list under the production rules" "is a rehearsal version" \
    "$py_bin" -I "$PYF" check-bundle "$(w "$rfeed/releases.bundle.json")" --test-key
else
  printf '  --  no OpenSSL 3.5 or later: no rehearsal list is made, and the tests that need one are skipped\n'
fi
mkdir -p "$work/reh-wrong"
# Without OpenSSL the rehearsal stops first, for that (tested above).
if have_openssl; then
  expect_refusal "a production version in a rehearsal list" "is not a rehearsal version" \
    env FEED_DIR="$work/reh-wrong" "$tool" --rehearsal add "$work/r010" 0.1.0 --notes-file "$work/notes.txt"
fi
mkdir -p "$work/prod-reh"
expect_refusal "a rehearsal version in a production list" "is a rehearsal version" \
  env FEED_DIR="$work/prod-reh" "$tool" add "$work/reh1" 0.0.900-rehearsal.1 --notes-file "$work/notes.txt" --dry-run
expect_refusal "a rehearsal list signed with the release key" "never signed with the release key" \
  env FEED_DIR="$rfeed" "$tool" --rehearsal add "$work/reh1" 0.0.900-rehearsal.1 --notes-file "$work/notes.txt" --sign-for-release 0.0.900-rehearsal.1
if have_openssl; then
  expect_refusal "the rehearsal bucket is the production bucket" "is the production bucket" \
    env FEED_DIR="$rfeed" DESKTOP_REHEARSAL_BUCKET=same DESKTOP_RELEASES_BUCKET=same DESKTOP_RELEASES_ACCOUNT=111111111111 "$tool" --rehearsal publish
fi
expect_refusal "a rehearsal version uploaded as production" "upload it with --rehearsal" \
  env DESKTOP_RELEASES_BUCKET=example DESKTOP_RELEASES_ACCOUNT=111111111111 "$tool" upload-release "$work/reh1" 0.0.900-rehearsal.1
# A production folder whose programs hold the rehearsal build's mark.
release "$work/rmark" 0.4.0
mkdir -p "$work/rmark/signed-components/windows"
printf 'xx6529 Desktop REHEARSAL build: trusts the test release key; never shipyy' > "$work/rmark/signed-components/windows/desktop-6529.exe"
(cd "$work/rmark" && sha256sum signed-components/windows/desktop-6529.exe >> SHA256SUMS)
mkdir -p "$work/prod-mark"
expect_refusal "a production folder holding a rehearsal build" "is a rehearsal build" \
  env FEED_DIR="$work/prod-mark" "$tool" add "$work/rmark" 0.4.0 --notes-file "$work/notes.txt" --dry-run
# A build could contain the rehearsal key without the build mark. Split the
# key ID across the scanner's first two chunks.
"$py_bin" -I - "$(w "$work/rmark/signed-components/windows/desktop-6529.exe")" <<'PY'
import sys
with open(sys.argv[1], "wb") as f:
    f.write(b"x" * ((1 << 20) - 9) + b"0x1424d792f069405597873acf4f2970d2e8812501")
PY
(cd "$work/rmark" && sha256sum 6529-Desktop_0.4.0_windows-x64-setup.exe release.json signed-components/windows/desktop-6529.exe > SHA256SUMS)
expect_refusal "a production program holding the rehearsal key ID" "rehearsal key ID" \
  env FEED_DIR="$work/prod-mark" "$tool" add "$work/rmark" 0.4.0 --notes-file "$work/notes.txt" --dry-run
# A universal disk image (0.1.0-rc.6 on) is listed under the Apple silicon
# name too, or Apple silicon builds up to 0.1.0-rc.5 stop updating.
release "$work/runi" 0.5.0
printf 'universal\n' > "$work/runi/6529-Desktop_0.5.0_macos-universal.dmg"
(cd "$work/runi" && sha256sum 6529-Desktop_0.5.0_macos-universal.dmg >> SHA256SUMS)
mkdir -p "$work/feed-uni"
expect_refusal "a universal disk image without its Apple silicon name" "install only that name" \
  env FEED_DIR="$work/feed-uni" "$tool" add "$work/runi" 0.5.0 --notes-file "$work/notes.txt" --dry-run
cp "$work/runi/6529-Desktop_0.5.0_macos-universal.dmg" "$work/runi/6529-Desktop_0.5.0_macos-arm64.dmg"
(cd "$work/runi" && sha256sum 6529-Desktop_0.5.0_macos-arm64.dmg >> SHA256SUMS)
FEED_DIR="$work/feed-uni" "$tool" add "$work/runi" 0.5.0 --notes-file "$work/notes.txt" --dry-run > /dev/null
"$py_bin" -I -c 'import json,sys; n={f["name"] for f in json.load(open(sys.argv[1]))["releases"][0]["files"]}; sys.exit(not {"6529-Desktop_0.5.0_macos-arm64.dmg","6529-Desktop_0.5.0_macos-universal.dmg"} <= n)' \
  "$(w "$work/feed-uni/releases.json")" && ok "a universal disk image is listed under both names"
mkdir -p "$work/feed-manual"
expect_refusal "no automatic upgrade for legacy Apple silicon" "choose --manual-macos" \
  env FEED_DIR="$work/feed-manual" "$prepared" add "$work/runi" 0.5.0 --notes-file "$work/notes.txt" --prepare
expect_refusal "manual delivery requires a universal image" "needs a universal Mac image" \
  env FEED_DIR="$work/feed-manual" "$prepared" add "$work/r030" 0.3.0 --notes-file "$work/notes.txt" --manual-macos --prepare
FEED_DIR="$work/feed-manual" "$prepared" add "$work/runi" 0.5.0 --notes-file "$work/notes.txt" --manual-macos --prepare > /dev/null
"$py_bin" -I -c 'import json,sys; names={f["name"] for f in json.load(open(sys.argv[1]))["releases"][0]["files"]}; sys.exit(not ("6529-Desktop_0.5.0_macos-universal.dmg" in names and "6529-Desktop_0.5.0_macos-arm64.dmg" not in names))' \
  "$(w "$work/feed-manual/releases.json.next")" && ok "manual delivery keeps only the universal name"
# From 0.1.0-rc.6 on the Apple silicon name never comes alone (Intel Macs
# would find no installer), and the two names hold the same bytes.
release "$work/rarm6" 0.1.0-rc.6
printf 'arm64 only\n' > "$work/rarm6/6529-Desktop_0.1.0-rc.6_macos-arm64.dmg"
(cd "$work/rarm6" && sha256sum 6529-Desktop_0.1.0-rc.6_macos-arm64.dmg >> SHA256SUMS)
mkdir -p "$work/feed-arm6"
expect_refusal "an Apple silicon disk image without the universal one (0.1.0-rc.6 on)" "Intel Macs install only the universal image" \
  env FEED_DIR="$work/feed-arm6" "$tool" add "$work/rarm6" 0.1.0-rc.6 --notes-file "$work/notes.txt" --dry-run
release "$work/rarm5" 0.1.0-rc.5
printf 'arm64 only\n' > "$work/rarm5/6529-Desktop_0.1.0-rc.5_macos-arm64.dmg"
(cd "$work/rarm5" && sha256sum 6529-Desktop_0.1.0-rc.5_macos-arm64.dmg >> SHA256SUMS)
mkdir -p "$work/feed-arm5"
FEED_DIR="$work/feed-arm5" "$tool" add "$work/rarm5" 0.1.0-rc.5 --notes-file "$work/notes.txt" --dry-run > /dev/null \
  && ok "an Apple silicon disk image alone is still accepted before 0.1.0-rc.6"
printf 'universal\n' > "$work/rarm6/6529-Desktop_0.1.0-rc.6_macos-universal.dmg"
(cd "$work/rarm6" && sha256sum 6529-Desktop_0.1.0-rc.6_macos-universal.dmg >> SHA256SUMS)
expect_refusal "the two macOS names with different bytes" "differ: both names hold the one universal image" \
  env FEED_DIR="$work/feed-arm6" "$tool" add "$work/rarm6" 0.1.0-rc.6 --notes-file "$work/notes.txt" --dry-run
# Production sequences stay above every rehearsal sequence.
mkdir -p "$work/reh-high"
printf '{"sequence": 99999999999}\n' > "$work/reh-high/releases.json"
mkdir -p "$work/prod-floor"
expect_refusal "a production list below the rehearsal sequence" "is not above the rehearsal sequence" \
  env FEED_DIR="$work/prod-floor" REHEARSAL_FEED_DIR="$work/reh-high" "$tool" add "$work/r010" 0.1.0 --notes-file "$work/notes.txt" --dry-run
# A list must keep the going-back installer of a release it keeps.
"$py_bin" -I - "$(w "$PYF")" <<'PY'
import importlib.util, sys
spec = importlib.util.spec_from_file_location("rf", sys.argv[1]); rf = importlib.util.module_from_spec(spec); spec.loader.exec_module(rf)
rf.QUIET = True
f = lambda n: {"name": n, "size": 1, "sha256": "a" * 64}
prev = {"releases": [{"version": "0.2.0", "files": [f("6529-Desktop_0.2.0_windows-x64-setup.exe"), f("SHA256SUMS")]}]}
new = {"releases": [{"version": "0.3.0", "files": []}, {"version": "0.2.0", "files": [f("SHA256SUMS")]}]}
try:
    rf.keep_go_back(prev, new)
except SystemExit:
    pass
else:
    raise SystemExit("accepted")
try:
    rf.keep_go_back(prev, {"releases": [{"version": "0.3.0", "files": []}]})
except SystemExit:
    pass
else:
    raise SystemExit("accepted a dropped release")
rf.keep_go_back(prev, {"releases": [{"version": "0.3.0", "files": []}]}, withdrawn=("0.2.0",))
image = f("6529-Desktop_0.2.0_linux-x86_64.AppImage")
prev["releases"][0]["files"].append(image)
keep = prev["releases"][0]["files"][:-1]
new["releases"][1]["files"] = [image, *keep]
rf.keep_go_back(prev, new)
for change in ([], [dict(image, name="renamed.AppImage")], [dict(image, size=2)], [dict(image, sha256="b" * 64)]):
    new["releases"][1]["files"] = keep + change
    try:
        rf.keep_go_back(prev, new)
    except SystemExit:
        continue
    raise SystemExit(f"accepted a missing or changed AppImage record: {change}")
rf.keep_go_back(prev, {"releases": [{"version": "0.3.0", "files": []}]}, withdrawn=("0.2.0",))
PY
ok "a retained release keeps its installers and the original AppImage size and SHA-256"

# The shared freshness and publishing rules (2026-11-17).
"$py_bin" -I - "$(w "$PYF")" <<'PY'
import importlib.util, sys
from unittest.mock import patch
spec = importlib.util.spec_from_file_location("rf", sys.argv[1]); rf = importlib.util.module_from_spec(spec); spec.loader.exec_module(rf)
base = {"format": 1, "published": "2026-11-17T03:15:29Z", "download_page": "https://6529.io/desktop", "releases": []}
with patch.object(rf.time, "time", return_value=1794885329 - 86400):
    rf.check(dict(base, sequence=1794885329))
with patch.object(rf.time, "time", return_value=1794885329 - 86401):
    try:
        rf.check(dict(base, sequence=1794885329))
    except AssertionError as exc:
        if "ahead" not in str(exc):
            raise
    else:
        raise SystemExit("accepted a publication more than a day ahead of the clock")
rf.check(dict(base, sequence=1794885329))
rf.check(dict(base, sequence=1794885329 + 86400))
try:
    rf.check(dict(base, sequence=1794885329 + 86401))
except AssertionError:
    pass
else:
    raise SystemExit("accepted a sequence more than a day after published")
PY
ok "publication and sequence each stay within their one-day limits"
lfeed="$work/ledger"
mkdir -p "$lfeed"
printf '{"format":1,"sequence":1794885329,"published":"2026-11-17T03:15:29Z","releases":[]}\n' > "$lfeed/releases.json"
"$py_bin" -I "$PYF" ledger-add "$(w "$lfeed")"
"$py_bin" -I "$PYF" ledger-check "$(w "$lfeed")" > /dev/null && ok "a published list matches its own ledger entry"
printf '{"format":1,"sequence":1794885329,"published":"2026-11-17T03:15:29Z","releases":[ ]}\n' > "$lfeed/releases.json"
expect_refusal "a sequence published before with other bytes" "already published with other bytes" \
  "$py_bin" -I "$PYF" ledger-check "$(w "$lfeed")"
expect_refusal "a clock 10 minutes off" "off the time source" \
  "$py_bin" -I "$PYF" clock-check "$("$py_bin" -I -c 'import email.utils, time; print(email.utils.formatdate(time.time() - 600, usegmt=True))' | tr -d '\r')"
"$py_bin" -I "$PYF" clock-check "$(date -u '+%a, %d %b %Y %H:%M:%S GMT')" > /dev/null && ok "a clock within 5 minutes passes"

# set: unsafe_versions, min_supported and deadline (the validator's `set`),
# with Desktop's safety checks.
sfeed="$work/set"
mkdir -p "$sfeed"
FEED_DIR="$sfeed" "$tool" add "$work/r010" 0.1.0 --notes-file "$work/notes.txt" --channel stable --dry-run > /dev/null
FEED_DIR="$sfeed" "$tool" add "$work/r020" 0.2.0 --notes-file "$work/notes.txt" --channel stable --dry-run > /dev/null
field() { # <feed dir> <python expression over the list d>
  "$py_bin" -I -c "import json,sys;d=json.load(open(sys.argv[1]));print($2)" "$(w "$1/releases.json")" | tr -d '\r'
}
# (Python, not GNU date -d, which macOS's date does not have.)
future=$("$py_bin" -I -c 'import time; print(time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() + 14 * 86400)))' | tr -d '\r')
expect_refusal "set without a change" "name at least one change" env FEED_DIR="$sfeed" "$tool" set --dry-run
expect_refusal "set without a mode" "refusing to sign without --sign-for-release 0.2.0" \
  env FEED_DIR="$sfeed" "$tool" set --unsafe "0.1.0=Signs wrong."
expect_refusal "set signed for real in one step" "set signs for real only in two steps" \
  env FEED_DIR="$sfeed" "$tool" set --unsafe "0.1.0=Signs wrong." --sign-for-release 0.2.0
expect_refusal "set --prepare reads the list under the release key" "not the release key" \
  env FEED_DIR="$sfeed" "$tool" set --unsafe "0.1.0=Signs wrong." --prepare
s0=$(seq_of "$sfeed")
out=$(FEED_DIR="$sfeed" "$tool" set --unsafe "0.1.0=It signs the wrong day: install 0.2.0." --dry-run)
case "$out" in *"unsafe_versions: + 0.1.0: It signs the wrong day"*"release 0.1.0 (UNSAFE)"*) ;; *) printf '%s\n' "$out" >&2; fail "set --unsafe summary" ;; esac
[ "$(seq_of "$sfeed")" -gt "$s0" ] || fail "set kept the sequence"
[ "$(field "$sfeed" "d['unsafe_versions']")" = "[{'version': '0.1.0', 'reason': 'It signs the wrong day: install 0.2.0.'}]" ] || fail "set --unsafe"
# The validator's order; a dry run's co-signature comes last (tested above).
[ "$(field "$sfeed" "[k for k in d if k != 'pq_signatures']")" = "['format', 'sequence', 'published', 'download_page', 'unsafe_versions', 'releases']" ] \
  || fail "field order: $(field "$sfeed" "list(d)")"
FEED_DIR="$sfeed" "$tool" verify --test-key > /dev/null || fail "the set list does not verify"
ok "set --unsafe: a new sequence, the change and the summary printed, the validator's field order, verified"
expect_refusal "the newest release marked unsafe without the flag" "newest release the stable channel offers" \
  env FEED_DIR="$sfeed" "$tool" set --unsafe "0.2.0=Broken." --dry-run
out=$(FEED_DIR="$sfeed" "$tool" set --unsafe "0.2.0=Broken." --allow-newest-unsafe --dry-run)
case "$out" in *"the stable channel offers 0.2.0 (UNSAFE"*) ok "--allow-newest-unsafe marks the newest release (the brake), and says updates stop" ;; *) fail "the brake" ;; esac
FEED_DIR="$sfeed" "$tool" set --safe 0.2.0 --dry-run > /dev/null
[ "$(field "$sfeed" "[u['version'] for u in d['unsafe_versions']]")" = "['0.1.0']" ] || fail "set --safe"
ok "set --safe takes a mark back"
expect_refusal "--safe for a version not marked" "does not name 0.9.0 unsafe" env FEED_DIR="$sfeed" "$tool" set --safe 0.9.0 --dry-run
expect_refusal "--unsafe and --safe for one version" "named by --unsafe and --safe at once" \
  env FEED_DIR="$sfeed" "$tool" set --unsafe "0.1.0=x" --safe 0.1.0 --dry-run
expect_refusal "--unsafe without a reason" "VERSION=REASON" env FEED_DIR="$sfeed" "$tool" set --unsafe 0.1.0 --dry-run
expect_refusal "--unsafe with an empty reason" "one line of at most 300 characters" env FEED_DIR="$sfeed" "$tool" set --unsafe "0.1.0= " --dry-run
expect_refusal "--unsafe with a long reason" "one line of at most 300 characters" \
  env FEED_DIR="$sfeed" "$tool" set --unsafe "0.1.0=$(printf 'x%.0s' $(seq 1 301))" --dry-run
expect_refusal "--unsafe naming a bad version" "MAJOR.MINOR.PATCH" env FEED_DIR="$sfeed" "$tool" set --unsafe "next=x" --dry-run
expect_refusal "an unchanged mark" "nothing changes" \
  env FEED_DIR="$sfeed" "$tool" set --unsafe "0.1.0=It signs the wrong day: install 0.2.0." --dry-run
expect_refusal "min_supported above the newest release" "is above 0.2.0, the newest release the stable channel offers" \
  env FEED_DIR="$sfeed" "$tool" set --min-supported 0.3.0 --dry-run
expect_refusal "a deadline without min_supported" "a deadline needs min_supported" \
  env FEED_DIR="$sfeed" "$tool" set --deadline "$future" --dry-run
expect_refusal "a deadline in the past" "is not in the future" \
  env FEED_DIR="$sfeed" "$tool" set --min-supported 0.2.0 --deadline 2020-01-01T00:00:00Z --dry-run
expect_refusal "a deadline that is no real time" "a real UTC time" \
  env FEED_DIR="$sfeed" "$tool" set --min-supported 0.2.0 --deadline 2030-02-30T00:00:00Z --dry-run
expect_refusal "a deadline_reason without a deadline" "a deadline_reason needs a deadline" \
  env FEED_DIR="$sfeed" "$tool" set --min-supported 0.2.0 --deadline-reason "Why." --dry-run
expect_refusal "a flag given twice" "unknown arguments" \
  env FEED_DIR="$sfeed" "$tool" set --min-supported 0.2.0 --min-supported 0.1.0 --dry-run
FEED_DIR="$sfeed" "$tool" set --min-supported 0.2.0 --deadline "$future" --deadline-reason "0.1.0 signs the wrong day." --dry-run > /dev/null
[ "$(field "$sfeed" "[d.get(k) for k in ('min_supported','deadline','deadline_reason')]")" = "['0.2.0', '$future', '0.1.0 signs the wrong day.']" ] || fail "set min/deadline"
[ "$(field "$sfeed" "[k for k in d if k != 'pq_signatures']")" = "['format', 'sequence', 'published', 'download_page', 'min_supported', 'deadline', 'deadline_reason', 'unsafe_versions', 'releases']" ] \
  || fail "field order with a deadline"
ok "set --min-supported --deadline --deadline-reason, in the validator's order"
FEED_DIR="$sfeed" "$tool" resign --dry-run > /dev/null
FEED_DIR="$sfeed" "$tool" add "$work/r030" 0.3.0 --notes-file "$work/notes.txt" --channel stable --dry-run > /dev/null
[ "$(field "$sfeed" "(d.get('min_supported'), d.get('deadline'), len(d['unsafe_versions']), d['releases'][0]['version'])")" = "('0.2.0', '$future', 1, '0.3.0')" ] \
  || fail "carried forward"
ok "the fields carry forward through resign and add"
expect_refusal "adding a version marked unsafe" "names 0.1.0 unsafe" \
  env FEED_DIR="$sfeed" "$tool" add "$work/r010" 0.1.0 --notes-file "$work/notes.txt" --channel stable --dry-run
FEED_DIR="$sfeed" "$tool" set --min-supported 0.3.0 --dry-run > /dev/null
expect_refusal "withdrawing below min_supported" "is above 0.2.0" env FEED_DIR="$sfeed" "$tool" withdraw 0.3.0 --dry-run
FEED_DIR="$sfeed" "$tool" set --clear-deadline --dry-run > /dev/null
[ "$(field "$sfeed" "[k for k in ('min_supported','deadline','deadline_reason') if k in d]")" = "[]" ] || fail "--clear-deadline"
ok "--clear-deadline removes min_supported, deadline and deadline_reason (the validator's)"
expect_refusal "a rehearsal version marked in a production list" "is a rehearsal version" \
  env FEED_DIR="$sfeed" "$tool" set --unsafe "0.0.900-rehearsal.1=x" --dry-run
if have_openssl; then
  expect_refusal "a production version in a rehearsal list" "not a rehearsal version" \
    env FEED_DIR="$rfeed" "$tool" --rehearsal set --min-supported 0.1.0
  expect_refusal "a rehearsal list's only release marked unsafe" "newest release the test channel offers" \
    env FEED_DIR="$rfeed" "$tool" --rehearsal set --unsafe "0.0.900-rehearsal.1=Rehearsal."
  FEED_DIR="$rfeed" "$tool" --rehearsal set --unsafe "0.0.900-rehearsal.1=Rehearsal." --allow-newest-unsafe > /dev/null
  "$py_bin" -I "$PYF" check-bundle "$(w "$rfeed/releases.bundle.json")" --rehearsal --require-pq > /dev/null \
    && ok "a rehearsal list carries an unsafe mark, TEST key, co-signed"
fi
"$py_bin" -I - "$(w "$PYF")" <<'PY' && ok "check(): the app's rules for the four fields"
import importlib.util, sys
spec = importlib.util.spec_from_file_location("rf", sys.argv[1]); rf = importlib.util.module_from_spec(spec); spec.loader.exec_module(rf)
base = {"format": 1, "sequence": 1794885329, "published": "2026-11-17T03:15:29Z", "releases": []}
rf.check(dict(base, min_supported="0.1.0", deadline="2026-12-01T00:00:00Z", deadline_reason="Why.",
              unsafe_versions=[{"version": "0.1.0", "reason": "Signs wrong."}]))
for bad in ({"deadline": "2026-12-01T00:00:00Z"}, {"min_supported": "0.1.0", "deadline": "1 Dec"},
            {"min_supported": "next"}, {"deadline_reason": "two\nlines"},
            {"unsafe_versions": [{"version": "x", "reason": "r"}]}, {"unsafe_versions": [{"version": "0.1.0", "reason": " "}]},
            {"unsafe_versions": [{"version": "0.1.0"}]}, {"checkpoints": []}):
    try:
        rf.check(dict(base, **bad))
    except AssertionError:
        continue
    raise SystemExit(f"accepted {bad}")
c = rf.canonical(dict(base, download_page="https://6529.io/desktop", unsafe_versions=[]))
assert b"unsafe_versions" not in c, "an empty unsafe_versions is left out"
PY

# served, against a local server that serves the bundle as the website does.
cat > "$work/server.py" <<'PY'
import base64, hashlib, http.server, json, os, socketserver, sys
bundle, mode, portfile = sys.argv[1], sys.argv[2], sys.argv[3]
o = json.load(open(bundle))
lst, sig = base64.b64decode(o["list"]), base64.b64decode(o["signature"])
pair = hashlib.sha256(str(len(lst)).encode() + b"\n" + lst + sig).hexdigest()[:32]
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        path = self.path.split("?")[0]
        if mode in ("outage", "missing"):
            self.send_error(404 if mode == "missing" else 503)
            return
        body = sig if path.endswith(".sig") else lst
        p = pair
        if mode == "mixed" and path.endswith(".sig"):
            p = "0" * 32
        if mode == "nopair-sig" and path.endswith(".sig"):
            p = None
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        if p:
            self.send_header("X-Release-List-Pair", p)
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *a):
        pass
class S(http.server.HTTPServer):
    # Not HTTPServer.server_bind: it also looks up the host's full name
    # (socket.getfqdn, a reverse name lookup of 127.0.0.1), a call to the
    # system's name service that this test does not need, made before the
    # port is written.
    def server_bind(self):
        socketserver.TCPServer.server_bind(self)
        self.server_name, self.server_port = "127.0.0.1", self.server_address[1]
s = S(("127.0.0.1", 0), H)
with open(portfile + ".part", "w") as fh:
    fh.write(str(s.server_address[1]))
os.replace(portfile + ".part", portfile)
s.serve_forever()
PY
serve() { # <mode> [bundle]
  [ -n "$server_pid" ] && kill "$server_pid" 2>/dev/null || true
  rm -f "$work/port"
  "$py_bin" -I "$(w "$work/server.py")" "$(w "${2:-$feed/releases.bundle.json}")" "$1" "$(w "$work/port")" 2> "$work/server.err" &
  server_pid=$!
  for _ in $(seq 1 300); do [ -s "$work/port" ] && break; sleep 0.1; done
  [ -s "$work/port" ] || { cat "$work/server.err" >&2; fail "the local server did not report its port within 30 s"; }
  site="http://127.0.0.1:$(cat "$work/port")"
}
serve good "$nfeed/releases.bundle.json"
expect_refusal "served: matching bytes without a co-signature" "no post-quantum co-signature" \
  env RELEASES_SITE="$site" SERVED_TRIES=1 FEED_DIR="$nfeed" "$tool" served --test-key
if have_openssl; then
  serve good
  RELEASES_SITE="$site" SERVED_TRIES=1 FEED_DIR="$feed" "$tool" served --test-key > /dev/null
  ok "served: the same bytes, one pair, both signatures verified"
fi
serve mixed
expect_refusal "served: two different pairs" "different pairs" \
  env RELEASES_SITE="$site" SERVED_TRIES=1 FEED_DIR="$feed" "$tool" served --test-key
serve nopair-sig
expect_refusal "served: one answer without the pair header" "different pairs" \
  env RELEASES_SITE="$site" SERVED_TRIES=1 FEED_DIR="$feed" "$tool" served --test-key
serve good
expect_refusal "served: under the release key" "not 0xf91Ed41FE48448395Ac484f678a2E52fA922d055" \
  env RELEASES_SITE="$site" SERVED_TRIES=1 FEED_DIR="$feed" "$tool" served

if have_openssl; then
  "$py_bin" -I "$(w "$pkg_dir/test-release-transition.py")" "$(w "$work/transition")" > /dev/null
  ok "production transition rules with offline test keys"
  mkdir -p "$work/fake-s3"
  # Run the unmodified publish command without --rehearsal. Use only the
  # TEST keys to check this disposable bundle. Never add a key override to
  # the production tool.
  mkdir -p "$work/prod/signing"
  cp "$tool" "$pkg_dir/lib.sh" "$work/prod/"
  cat > "$work/prod/signing/releases_feed.py" <<'PY'
import os, runpy, sys
if sys.argv[1] == "check-bundle":
    sys.argv.append("--test-key")
runpy.run_path(os.environ["TEST_FEED_HELPER"], run_name="__main__")
PY
  serve missing
  production="$work/transition/upgrade"
  expect_refusal "a production 404 stops publication" "HTTP 404" \
    env PATH="$work/fake-bin:$PATH" FAKE_S3="$work/fake-s3" RELEASES_SITE="$site" FEED_DIR="$production" \
      TEST_FEED_HELPER="$PYF" DESKTOP_RELEASES_BUCKET=example DESKTOP_RELEASES_ACCOUNT=111111111111 \
      bash "$work/prod/releases-feed.sh" publish
  [ ! -e "$work/fake-s3/feed_releases.bundle.json" ] && [ ! -e "$production/published.log" ] \
    || fail "a production 404 wrote the bundle or advanced the ledger"
  ok "a production 404 leaves the bucket and ledger untouched"
  publish_local() {
    env PATH="$work/fake-bin:$PATH" FAKE_S3="$work/fake-s3" RELEASES_SITE="$site" FEED_DIR="$rfeed" \
      DESKTOP_REHEARSAL_BUCKET=rehearsal-example DESKTOP_RELEASES_ACCOUNT=111111111111 "$tool" --rehearsal publish
  }
  serve outage "$rfeed/releases.bundle.json"
  expect_refusal "an outage cannot reset the published sequence" "HTTP 503" publish_local
  serve good "$rfeed/releases.bundle.json"
  expect_refusal "an equal sequence cannot replace the served pair" "not newer" publish_local
  [ ! -f "$work/fake-s3/feed_releases.bundle.json" ] || fail "uploaded before checks passed"
  serve good "$ofeed/releases.bundle.json"
  publish_local > /dev/null
  [ -s "$work/fake-s3/feed_releases.bundle.json" ] && [ -s "$rfeed/published.log" ] || fail "missing upload or ledger"
  ok "the checked rehearsal snapshot reaches the fake bucket and its ledger"
  serve missing
  mkdir -p "$work/empty-rehearsal"
  env PATH="$work/fake-bin:$PATH" FAKE_S3="$work/empty-rehearsal" RELEASES_SITE="$site" FEED_DIR="$rfeed" \
    DESKTOP_REHEARSAL_BUCKET=empty-rehearsal DESKTOP_RELEASES_ACCOUNT=111111111111 "$tool" --rehearsal publish > /dev/null
  [ -s "$work/empty-rehearsal/feed_releases.bundle.json" ] || fail "the first rehearsal publish failed"
  ok "a separate rehearsal bucket can start empty"
fi

echo "$passed passed"
