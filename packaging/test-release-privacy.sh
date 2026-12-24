#!/usr/bin/env bash
# Exercise the transfer inputs with stand-ins for every external service.
set -euo pipefail
. "$(dirname "$0")/lib.sh"
py="$(find_python)"
[ -n "$py" ] || die "no Python 3.8 or later found"
source_file="$pkg_dir/release-signed.sh"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
WORK=$work
printf 'fixture line one\nfixture line two\n' > "$WORK/transfer.pem"
sed -n '/^presign() {/,/^}/p' "$source_file" > "$work/presign.sh"
sed -n '/^  # --- transfer request ---$/,/^  # --- end of transfer request ---$/p' "$source_file" > "$work/request.sh"
[ -s "$work/presign.sh" ] && [ -s "$work/request.sh" ] || die "missing transfer request code"

AWS_PROFILE=fixture
AWS_ACCESS_KEY_ID=unused
AWS_SECRET_ACCESS_KEY=unused
AWS_SESSION_TOKEN=unused
SIGNING_AWS_PROFILE=fixture
DESKTOP_SIGNING_BUCKET=fixture
PRESIGN_SECONDS=600
CORE=fixture/project
WORKFLOW=fixture.yml
CORE_REF=fixture-ref
VER=0.0.0
sha=fixture-sha
key=fixture-path
link='https://example.invalid/a%20b?x=one&y=two%2Bthree'
env() { die "unexpected env command"; }
aws() {
  case "$*" in
    *"configure get role_arn") echo fixture-role ;;
    *"configure get source_profile") echo fixture-source ;;
    *"sts assume-role"*) printf 'sample-a\tsample-b\tsample-c\n' ;;
    "s3 presign "*)
      [ -z "${AWS_PROFILE+x}" ] || return 1
      [ "$AWS_ACCESS_KEY_ID/$AWS_SECRET_ACCESS_KEY/$AWS_SESSION_TOKEN" = sample-a/sample-b/sample-c ] || return 1
      [[ "$*" != *sample-* ]] || return 1
      printf '%s\r\n' "$link" ;;
    *) return 1 ;;
  esac
}
curl() {
  [ "$*" = "-q -fsS -r 0-0 --config -" ] || return 1
  [ "$(cat)" = "url = \"$link\"" ] || return 1
}
gh() {
  [ "$*" = "workflow run fixture.yml -R fixture/project --ref fixture-ref --json" ] || return 1
  "$py" -I -c 'import json, sys
windows = sys.argv[1] == "1"
expected = dict(version="0.0.0", kind="installer" if windows else "app",
                notarize="false" if windows else "true", bundle_sha256="fixture-sha",
                recipient_cert="fixture line one\nfixture line two",
                bundle_url="https://example.invalid/a%20b?x=one&y=two%2Bthree")
if windows:
    expected["platforms"] = "windows"
if json.load(sys.stdin) != expected:
    sys.exit(1)
print("actions/runs/123")' "$windows_only"
}
. "$work/presign.sh"
for windows_only in 0 1; do
  if [ "$windows_only" = 1 ]; then
    kind=installer
    notarize=false
  else
    kind=app
    notarize=true
  fi
  . "$work/request.sh"
  [ "${started%$'\r'}" = actions/runs/123 ] || die "missing run number"
  [ "$AWS_PROFILE/$AWS_ACCESS_KEY_ID/$AWS_SECRET_ACCESS_KEY/$AWS_SESSION_TOKEN" = fixture/unused/unused/unused ] ||
    die "transfer changed the parent environment"
done
printf '%s\n' "Transfer inputs passed."
