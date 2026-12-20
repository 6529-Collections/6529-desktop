#!/usr/bin/env bash
# 6529 Desktop's signed release list (docs/updates.md, sections 3 to 5):
# builds and signs releases.json with AWS KMS alias/6529-desktop-releases,
# packs it with its signature into the one object the website reads
# (feed/releases.bundle.json), uploads it, and checks what 6529.io serves.
# Git Bash or a POSIX shell with the AWS CLI v2, curl and Python 3.
#
# Commands that sign need exactly one of:
#   --dry-run                  everything but AWS: signed with the TEST key
#                              (no Desktop accepts it), no AWS call at all
#   --sign-for-release <ver>   the real KMS signature; <ver> repeats the
#                              version the command names (see each command)
#
#   packaging/releases-feed.sh add <release-folder> <version> --notes-file F
#        [--channel test|stable] [--severity normal|urgent] [--reason TEXT]
#        [--notes-url URL] [--date YYYY-MM-DD] [--defer-macos | --manual-macos]
#        (--dry-run | --prepare | --sign-for-release <version>)
#      Adds a release from its signed folder (packaging/release-signed.sh's
#      $OUT: release.json and SHA256SUMS, each file checked; signed
#      components in subfolders are checked but not listed). --defer-macos
#      checks the images but omits them from this version's file list, so
#      older Macs cannot install it automatically. --manual-macos keeps
#      the universal image for manual downloads and newer Mac updaters,
#      leaving out the name that rc.4 would install. A dry run uses
#      FEED_DIR or a new temporary folder and accepts a rehearsal folder.
#      --prepare writes the real releases.json.next (release-key checks, no
#      AWS call) and stops, printing its summary, its SHA-256 and the `sign`
#      command, so a person reads the exact list before it is signed.
#   packaging/releases-feed.sh sign (--dry-run | --sign-for-release <newest version in it>)
#        [--expect-sha256 <SHA-256 of releases.json.next>]
#      Signs the prepared FEED_DIR/releases.json.next as it is. A real
#      signature needs --expect-sha256 (the list a person read). The dry run
#      signs a copy in a temporary folder with the TEST key and leaves
#      FEED_DIR untouched.
#   packaging/releases-feed.sh set [--min-supported V] [--deadline YYYY-MM-DDTHH:MM:SSZ]
#        [--deadline-reason TEXT] [--clear-deadline] [--unsafe V=REASON]... [--safe V]...
#        [--allow-newest-unsafe] (--dry-run | --prepare)
#      The list-wide fields the app acts on, with the validator's command and
#      field names: unsafe_versions (a build running one shows U12 "Needs
#      you"; none is installed or gone back to), min_supported (a build below
#      it shows U5 "Urgent update", with the deadline if any) and deadline.
#      --clear-deadline removes min_supported, deadline and deadline_reason.
#      Refused: --unsafe and --safe for one version, --safe for a version not
#      marked, a deadline not in the future or without min_supported, a
#      deadline_reason without a deadline, min_supported above the newest
#      release a channel offers, nothing changing, and marking the newest
#      release a channel offers unsafe (automatic updates there stop until a
#      newer release is listed) without --allow-newest-unsafe. Prints the
#      changes and the list's summary. A real signature only in two steps:
#      --prepare, read, then `sign --sign-for-release <newest version listed>
#      --expect-sha256 <SHA-256>` (docs/release-checklist.md, "Stop a bad
#      release").
#   packaging/releases-feed.sh resign (--dry-run | --sign-for-release <newest version listed>)
#      The 30-day re-signature: the same list, a new sequence and date.
#   packaging/releases-feed.sh withdraw <version> (--dry-run | --sign-for-release <version>)
#      A superseding list without <version> (a new sequence). Never delete
#      the bundle to withdraw: apps keep the newest list they verified, and
#      only a newer signed list replaces it.
#   Each of the three co-signs releases.json.next (the post-quantum member,
#   checked with OpenSSL against the pinned ML-DSA-87 key before it goes
#   last in the list), signs it, checks the signature against the pinned
#   public key before writing releases.json(.sig), then writes
#   releases.bundle.json, checked to decode back to the exact bytes.
#
#   packaging/releases-feed.sh upload-release <release-folder> <version> [--dry-run]
#      Puts the folder's own files SHA256SUMS lists, and SHA256SUMS, at
#      releases/<version>/<file> in the bucket (S3 checks each SHA-256; then
#      each object's SHA-256, size and type are read back). An object already
#      there with the same SHA-256 is left; a different one is refused. The
#      files are private until a signed list names them.
#   packaging/releases-feed.sh publish [--dry-run]
#      Uploads FEED_DIR/releases.bundle.json as feed/releases.bundle.json
#      (one put-object, content type application/json, S3 checks its
#      SHA-256), after checking the bundle as the website reads it, its
#      signature under the pinned key, and that its sequence is above the one
#      6529.io serves. The dry run checks the bundle under the TEST key and
#      prints the upload; no AWS call, no site request.
#   packaging/releases-feed.sh served [--test-key]
#      Until the site serves the bundle (up to SERVED_TRIES, default 25, every
#      SERVED_INTERVAL seconds, default 30): fetches /desktop/releases.json and
#      .sig with one fresh query string, and checks byte for byte against the
#      bundle, the two X-Release-List-Pair headers (equal, and the bundle's),
#      and both required signatures.
#   packaging/releases-feed.sh verify [--test-key] | key
#
# Environment:
#   FEED_DIR  Desktop's list folder: the signed list, its signature and the
#             bundle (required except for a dry-run add).
#   DESKTOP_RELEASE_SIGNING_ACCOUNT  the release-signing account's 12-digit id
#             (real signatures only; never written in this repository).
#   SIGNER_SOURCE_PROFILE  optional: the AWS profile whose identity the role
#             `desktop-release-signer` trusts. Unset: the CLI's own chain.
#   DESKTOP_RELEASES_BUCKET  the website's private Desktop releases bucket
#             (upload-release, publish; never written in this repository).
#   DESKTOP_RELEASES_ACCOUNT  the 12-digit id of the account that holds it:
#             the credentials used must belong to it (`sts
#             get-caller-identity`), or nothing is uploaded.
#   RELEASES_AWS_PROFILE  optional: the AWS profile for the bucket. Unset:
#             the CLI's own chain, still held to DESKTOP_RELEASES_ACCOUNT.
#   RELEASES_SITE  the site to check (default https://6529.io).
#   DESKTOP_REHEARSAL_BUCKET  with --rehearsal: the rehearsal bucket (never
#             the production one).
#   REHEARSAL_FEED_DIR  optional: the rehearsal list folder; a production list
#             must have a higher sequence than its list.
#   OPENSSL   optional: an `openssl` command of version 3.5 or later (it has
#             ML-DSA), for the post-quantum co-signature. Unset: `openssl` on
#             PATH. A real signature, a rehearsal, and checking a co-signed
#             list (verify, publish, served, re-reading it), need it: from
#             0.1.0-rc.6 apps, rehearsal builds included, refuse a list
#             without a co-signature. A dry run without it goes on with a
#             warning and a list without one (no app installs from a dry run).
#
# packaging/releases-feed.sh --rehearsal <command> ...: the same commands for
# a rehearsal list (docs/release-checklist.md, 5a): only 0.0.900-rehearsal.N
# versions, signed with the TEST key and co-signed with the test ML-DSA key
# (no KMS; OpenSSL 3.5 or later, or it refuses before signing anything:
# --prepare still writes the unsigned list, whose signing step refuses),
# DESKTOP_REHEARSAL_BUCKET. A production list refuses rehearsal versions and
# release folders that hold the rehearsal build's mark.
#
# A real signature: check for OpenSSL 3.5 or later, assume
# `desktop-release-signer` (15 minutes) and check the account. Then the
# co-signature (docs/updates.md, section 3): KMS's public key of
# alias/6529-desktop-releases-pq must be the pinned ML-DSA-87 key, one `kms
# sign` (ML_DSA_SHAKE_256, MessageType EXTERNAL_MU) over the mu of
# "6529 Desktop releases v1" || 0x00 || releases.json.next, checked with
# OpenSSL before the member goes last in the list. Then the signature: that
# the alias names the pinned key id and that KMS's public key is the pinned
# one, then one `kms sign` (ECDSA_SHA_256, MessageType DIGEST) over
# SHA-256("6529 Desktop releases v1" || 0x00 || releases.json), the member
# included. The temporary credentials stay in this process's environment
# and are never printed. Publishing needs 6529's approval
# (docs/release-checklist.md).
set -euo pipefail
. "$(dirname "$0")/lib.sh"

REGION=us-east-1
KEY_ALIAS=alias/6529-desktop-releases
KEY_ID=1cd19a3e-d4c7-46ee-bb45-7ab39381886a
PQ_KEY_ALIAS=alias/6529-desktop-releases-pq
ROLE_NAME=desktop-release-signer
BUNDLE_KEY=feed/releases.bundle.json
SITE=${RELEASES_SITE:-https://6529.io}
PYF="$(native_path "$pkg_dir/signing/releases_feed.py")"
py_bin="$(find_python)"
[ -n "$py_bin" ] || die "no Python 3.8 or later found"
# `--rehearsal` (first argument): a rehearsal list (docs/release-checklist.md,
# 5a): only 0.0.900-rehearsal.N versions, signed with the TEST key that only
# rehearsal builds trust, uploaded to DESKTOP_REHEARSAL_BUCKET. No KMS call.
rehearsal=0
if [ "${1:-}" = "--rehearsal" ]; then
  rehearsal=1
  shift
fi
R=()
[ $rehearsal -eq 1 ] && R=(--rehearsal)
py() { "$py_bin" -I "$PYF" "$@" ${R[@]+"${R[@]}"}; }
w() { native_path "$1"; }

usage() { sed -n '2,/^set -euo pipefail/{/^set -euo/!p;}' "$0"; }

assume_signer() { # <session name>
  local acct=$DESKTOP_RELEASE_SIGNING_ACCOUNT creds key secret token
  local src=()
  [ -n "${SIGNER_SOURCE_PROFILE:-}" ] && src=(--profile "$SIGNER_SOURCE_PROFILE")
  creds=$(aws sts assume-role ${src[@]+"${src[@]}"} --role-arn "arn:aws:iam::$acct:role/$ROLE_NAME" \
    --role-session-name "$1" --duration-seconds 900 \
    --query 'Credentials.[AccessKeyId,SecretAccessKey,SessionToken]' --output text) \
    || die "could not assume $ROLE_NAME"
  read -r key secret token <<< "$(printf '%s' "$creds" | tr -d '\r')"
  unset creds
  [ -n "$token" ] || die "assume-role returned no session"
  unset AWS_PROFILE
  export AWS_ACCESS_KEY_ID="$key" AWS_SECRET_ACCESS_KEY="$secret" AWS_SESSION_TOKEN="$token"
  unset key secret token
  [ "$(aws sts get-caller-identity --query Account --output text | tr -d '\r')" = "$acct" ] \
    || die "the assumed role is not in the release-signing account"
}

check_key() {
  local kid state spki
  read -r kid state <<< "$(aws kms describe-key --region "$REGION" --key-id "$KEY_ALIAS" \
    --query 'KeyMetadata.[KeyId,KeyState]' --output text | tr -d '\r')"
  [ "$kid" = "$KEY_ID" ] || die "$KEY_ALIAS names $kid, not the release key $KEY_ID: refusing"
  [ "$state" = "Enabled" ] || die "the release key is $state"
  spki=$(aws kms get-public-key --region "$REGION" --key-id "$KEY_ID" --query PublicKey --output text | tr -d '\r\n')
  py spki-matches "$spki"
}

# The post-quantum co-signature (docs/updates.md, section 3), as the assumed
# `desktop-release-signer`: the second key's public key must be the pinned
# ML-DSA-87 key; KMS signs the list's mu (MessageType EXTERNAL_MU: a list is
# longer than the 4,096 bytes KMS signs whole); pq-attach checks the
# signature with OpenSSL before the member goes last in releases.json.next.
cosign_kms() {
  local kid spec spki sig
  read -r kid spec spki <<< "$(aws kms get-public-key --region "$REGION" --key-id "$PQ_KEY_ALIAS" \
    --query '[KeyId,KeySpec,PublicKey]' --output text | tr -d '\r')"
  [ "$spec" = "ML_DSA_87" ] || die "$PQ_KEY_ALIAS is ${spec:-not readable}, not ML_DSA_87: refusing"
  py pq-spki-matches "$spki"
  py pq-mu "$(w "$FEED_DIR")" > /dev/null
  sig=$(aws kms sign --region "$REGION" --key-id "$kid" --message "fileb://$(w "$FEED_DIR/pq-mu.bin")" \
    --message-type EXTERNAL_MU --signing-algorithm ML_DSA_SHAKE_256 --query Signature --output text | tr -d '\r\n')
  py pq-attach "$(w "$FEED_DIR")" "$sig"
}

# Mode flags of a signing command: sets dry=1, or sign_for=<version>; the
# remaining arguments go to `rest`.
dry=0; prepare=0; sign_for=""; rest=(); tkey=()
parse_mode() {
  while [ $# -gt 0 ]; do
    case "$1" in
      --dry-run) dry=1; shift ;;
      --prepare) prepare=1; shift ;;
      --sign-for-release) [ $# -ge 2 ] || die "--sign-for-release needs the version"; sign_for=$2; shift 2 ;;
      *) rest+=("$1"); shift ;;
    esac
  done
  if [ $((dry + prepare + (${#sign_for} > 0))) -gt 1 ]; then
    die "one of --dry-run, --prepare, --sign-for-release"
  fi
  if [ $rehearsal -eq 1 ] && [ -n "$sign_for" ]; then
    die "a rehearsal list is never signed with the release key: no --sign-for-release"
  fi
  if [ $dry -eq 1 ]; then tkey=(--test-key); fi
}

# require_gate <version the flag must repeat>
require_gate() {
  # A rehearsal list is co-signed with the test key through OpenSSL, and
  # rehearsal builds from 0.1.0-rc.6 refuse a list without the co-signature:
  # refuse before anything is signed, not with a list no rehearsal takes.
  # --prepare writes only the unsigned list; the step that signs it refuses.
  if [ $rehearsal -eq 1 ] && [ $prepare -eq 0 ]; then
    py openssl > /dev/null 2>&1 || die "a rehearsal list needs the post-quantum co-signature (rehearsal builds from 0.1.0-rc.6 refuse a list without one), and the test key's co-signature needs OpenSSL 3.5 or later (ML-DSA): set OPENSSL or put it on PATH; nothing written"
  fi
  if [ $dry -eq 1 ] || [ $prepare -eq 1 ] || [ $rehearsal -eq 1 ]; then return 0; fi
  [ -n "$sign_for" ] || die "refusing to sign without --sign-for-release $1 (or rehearse with --dry-run)"
  [ "$sign_for" = "$1" ] || die "--sign-for-release $sign_for does not repeat $1"
  [[ "${DESKTOP_RELEASE_SIGNING_ACCOUNT:-}" =~ ^[0-9]{12}$ ]] \
    || die "DESKTOP_RELEASE_SIGNING_ACCOUNT: the release-signing account's 12-digit id"
  command -v aws >/dev/null 2>&1 || die "the AWS CLI is not installed"
}

# The bucket's credentials: RELEASES_AWS_PROFILE or the CLI's chain, held to
# DESKTOP_RELEASES_ACCOUNT. Sets s3_profile for the aws calls.
s3_profile=()
bucket=""
require_bucket_env() {
  if [ $rehearsal -eq 1 ]; then
    [ -n "${DESKTOP_REHEARSAL_BUCKET:-}" ] || die "DESKTOP_REHEARSAL_BUCKET: the rehearsal bucket"
    [ "${DESKTOP_REHEARSAL_BUCKET}" != "${DESKTOP_RELEASES_BUCKET:-}" ] \
      || die "the rehearsal bucket is the production bucket: refusing"
    bucket=$DESKTOP_REHEARSAL_BUCKET
  else
    [ -n "${DESKTOP_RELEASES_BUCKET:-}" ] || die "DESKTOP_RELEASES_BUCKET: the website's Desktop releases bucket"
    bucket=$DESKTOP_RELEASES_BUCKET
  fi
  [[ "${DESKTOP_RELEASES_ACCOUNT:-}" =~ ^[0-9]{12}$ ]] \
    || die "DESKTOP_RELEASES_ACCOUNT: the 12-digit id of the account that holds the bucket"
  command -v aws >/dev/null 2>&1 || die "the AWS CLI is not installed"
  if [ -n "${RELEASES_AWS_PROFILE:-}" ]; then s3_profile=(--profile "$RELEASES_AWS_PROFILE"); fi
}
check_bucket_account() {
  local acct
  acct=$(aws sts get-caller-identity ${s3_profile[@]+"${s3_profile[@]}"} --query Account --output text | tr -d '\r') \
    || die "no AWS credentials for the bucket"
  [ "$acct" = "$DESKTOP_RELEASES_ACCOUNT" ] \
    || die "these credentials are for account ...${acct: -4}, not DESKTOP_RELEASES_ACCOUNT ...${DESKTOP_RELEASES_ACCOUNT: -4}: refusing"
}

b64sha() { "$py_bin" -I -c "import base64,hashlib,sys;print(base64.b64encode(hashlib.sha256(open(sys.argv[1],'rb').read()).digest()).decode())" "$(w "$1")"; }
hex_to_b64() { "$py_bin" -I -c "import base64,sys;print(base64.b64encode(bytes.fromhex(sys.argv[1])).decode())" "$1"; }

content_type_of() {
  case "$1" in
    *.exe) echo application/vnd.microsoft.portable-executable ;;
    *.dmg) echo application/x-apple-diskimage ;;
    *.json) echo application/json ;;
    SHA256SUMS) echo "text/plain; charset=utf-8" ;;
    *) echo application/octet-stream ;;
  esac
}

# A content type in one spelling: lower case, no spaces or tabs.
same_type() { printf '%s' "$1" | tr -d ' \t' | tr '[:upper:]' '[:lower:]'; }

need_feed_dir() {
  [ -n "${FEED_DIR:-}" ] || die "FEED_DIR: Desktop's list folder"
  [ -d "$FEED_DIR" ] || die "FEED_DIR $FEED_DIR does not exist"
}


# Co-signs and signs FEED_DIR/releases.json.next (test keys in a dry run),
# checks, bundles.
sign_next() { # <session name>
  local der
  py digest "$(w "$FEED_DIR")" > /dev/null
  if [ $rehearsal -eq 1 ]; then
    log "REHEARSAL: co-signed and signed with the test keys (only rehearsal builds trust the TEST key); no AWS call"
    py cosign-test "$(w "$FEED_DIR")"
    py digest "$(w "$FEED_DIR")" > /dev/null
    der=$(py sign-test "$(w "$FEED_DIR")" | tr -d '\r')
    py attach "$(w "$FEED_DIR")" "$der"
  elif [ $dry -eq 1 ]; then
    log "DRY RUN: would assume $ROLE_NAME in <DESKTOP_RELEASE_SIGNING_ACCOUNT>, check that $PQ_KEY_ALIAS's public key is the pinned post-quantum key, then:"
    log "    aws kms sign --region $REGION --key-id <its key> --message fileb://<FEED_DIR>/pq-mu.bin --message-type EXTERNAL_MU --signing-algorithm ML_DSA_SHAKE_256"
    log "  and check $KEY_ALIAS -> $KEY_ID and its public key, then:"
    log "    aws kms sign --region $REGION --key-id $KEY_ID --message fileb://<FEED_DIR>/digest.bin --message-type DIGEST --signing-algorithm ECDSA_SHA_256"
    py cosign-test "$(w "$FEED_DIR")" --test-key
    py digest "$(w "$FEED_DIR")" > /dev/null
    der=$(py sign-test "$(w "$FEED_DIR")" | tr -d '\r')
    py attach "$(w "$FEED_DIR")" "$der" --test-key
  else
    # The co-signature is checked with OpenSSL: refuse before any AWS call
    # when it is missing or older than 3.5.
    py openssl > /dev/null
    clock_check
    assume_signer "$1"
    cosign_kms
    py digest "$(w "$FEED_DIR")" > /dev/null
    check_key
    der=$(aws kms sign --region "$REGION" --key-id "$KEY_ID" --message "fileb://$(w "$FEED_DIR/digest.bin")" \
      --message-type DIGEST --signing-algorithm ECDSA_SHA_256 --query Signature --output text | tr -d '\r\n')
    py attach "$(w "$FEED_DIR")" "$der"
  fi
  py verify "$(w "$FEED_DIR")" ${tkey[@]+"${tkey[@]}"}
  py bundle "$(w "$FEED_DIR")" ${tkey[@]+"${tkey[@]}"}
  if [ $dry -eq 1 ]; then
    log "DRY RUN done: $FEED_DIR (TEST key: only rehearsal builds accept it, and they ignore non-rehearsal versions)"
  else
    log "signed $FEED_DIR/releases.json, .sig and releases.bundle.json; nothing uploaded"
  fi
}

# The sequence and `published` are this computer's time: refuse to sign
# when it is more than 5 minutes off a trusted server's (6529.io over TLS,
# an uncached answer).
clock_check() {
  local d
  d=$(curl -fsSI --max-time 20 "https://6529.io/desktop/releases.json?clock=$(date +%s)$RANDOM" 2>/dev/null \
    | tr -d '\r' | sed -n 's/^[Dd]ate: //p' | head -n 1)
  [ -n "$d" ] || d=$(curl -sI --max-time 20 "https://6529.io/desktop/releases.json?clock=$RANDOM$RANDOM" \
    | tr -d '\r' | sed -n 's/^[Dd]ate: //p' | head -n 1)
  [ -n "$d" ] || die "no time from 6529.io: refusing to sign without a clock check"
  py clock-check "$d"
}

check_transition() { # <snapshot bundle> <empty directory>
  local q code
  q="publish-$(date +%s)-$RANDOM$RANDOM"
  code=$(curl -sS --max-time 30 --max-filesize 57344 -w '%{http_code}' -o "$(w "$2/releases.json")" \
    "$SITE/desktop/releases.json?pair=$q") || die "could not read the current release list"
  # Only a separate rehearsal bucket can be empty. A production outage
  # must never reset the sequence comparison to zero.
  if [ "$code" = 404 ] && [ "$rehearsal" -eq 1 ]; then return 0; fi
  [ "$code" = 200 ] || die "could not read the current release list (HTTP $code)"
  code=$(curl -sS --max-time 30 --max-filesize 1024 -w '%{http_code}' -o "$(w "$2/releases.json.sig")" \
    "$SITE/desktop/releases.json.sig?pair=$q") || die "could not read the current release signature"
  [ "$code" = 200 ] || die "could not read the current release signature (HTTP $code)"
  py check-transition "$(w "$1")" "$(w "$2")"
}

header_of() { # <header file> <name>: the last response's value, or nothing
  tr -d '\r' < "$1" | awk -v n="$(printf '%s' "$2" | tr '[:upper:]' '[:lower:]')" '
    /^HTTP\// { v = "" }
    { i = index($0, ":"); if (i > 0 && tolower(substr($0, 1, i - 1)) == n) { v = substr($0, i + 1); sub(/^[ \t]+/, "", v) } }
    END { print v }'
}

cmd=${1:-}
shift || true
case "$cmd" in
  add)
    [ $# -ge 2 ] || { usage; exit 2; }
    DIR=$1; VER=$2; shift 2
    [[ "$VER" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || die "bad version $VER"
    parse_mode "$@"
    args=()
    set -- ${rest[@]+"${rest[@]}"}
    while [ $# -gt 0 ]; do
      case "$1" in
        --notes-file) [ $# -ge 2 ] || die "--notes-file needs a file"; args+=("$1" "$(w "$2")"); shift 2 ;;
        --defer-macos|--manual-macos) args+=("$1"); shift ;;
        --channel | --severity | --reason | --notes-url | --date)
          [ $# -ge 2 ] || die "$1 needs a value"; args+=("$1" "$2"); shift 2 ;;
        *) die "unknown argument: $1" ;;
      esac
    done
    require_gate "$VER"
    if [ ! -f "$DIR/release.json" ] || [ ! -f "$DIR/SHA256SUMS" ]; then die "$DIR has no release.json and SHA256SUMS"; fi
    if [ $dry -eq 1 ]; then
      FEED_DIR=${FEED_DIR:-$(mktemp -d)}
      mkdir -p "$FEED_DIR"
      log "DRY RUN: the TEST key, folder $FEED_DIR; no AWS call"
    fi
    need_feed_dir
    py add "$(w "$FEED_DIR")" "$(w "$DIR")" "$VER" ${args[@]+"${args[@]}"} ${tkey[@]+"${tkey[@]}"}
    if [ $prepare -eq 1 ]; then
      py summary "$(w "$FEED_DIR/releases.json.next")"
      log "prepared $FEED_DIR/releases.json.next (not signed). Sign exactly this list with:"
      log "    FEED_DIR=$FEED_DIR DESKTOP_RELEASE_SIGNING_ACCOUNT=<release-signing account> packaging/releases-feed.sh sign --sign-for-release $VER --expect-sha256 $(py next-sha256 "$(w "$FEED_DIR")" | tr -d '\r')"
      exit 0
    fi
    sign_next "desktop-releases-$VER"
    ;;
  sign)
    expect=""
    parse_mode "$@"
    set -- ${rest[@]+"${rest[@]}"}
    while [ $# -gt 0 ]; do
      case "$1" in
        --expect-sha256) [ $# -ge 2 ] || die "--expect-sha256 needs a value"; expect=$2; shift 2 ;;
        *) die "unknown argument: $1" ;;
      esac
    done
    [ $prepare -eq 0 ] || die "sign does not prepare"
    need_feed_dir
    [ -f "$FEED_DIR/releases.json.next" ] || die "no $FEED_DIR/releases.json.next: run add --prepare first"
    newest=$(py next-newest "$(w "$FEED_DIR")" | tr -d '\r')
    [ -n "$newest" ] || die "releases.json.next names no release"
    require_gate "$newest"
    actual=$(py next-sha256 "$(w "$FEED_DIR")" | tr -d '\r')
    if [ $dry -eq 0 ] && [ -z "$expect" ]; then
      die "a real signature needs --expect-sha256 $actual (the SHA-256 of the list you read)"
    fi
    if [ -n "$expect" ] && [ "$expect" != "$actual" ]; then
      die "releases.json.next is $actual, not the $expect you expected: nothing signed"
    fi
    if [ $dry -eq 1 ]; then
      copy=$(mktemp -d)
      cp "$FEED_DIR/releases.json.next" "$copy/"
      log "DRY RUN: signing a copy in $copy with the TEST key; $FEED_DIR is not changed"
      FEED_DIR=$copy
    fi
    sign_next "desktop-releases-$newest"
    ;;
  set)
    parse_mode "$@"
    [ ${#rest[@]} -gt 0 ] || die "set: name at least one change (see --help)"
    need_feed_dir
    newest=$(py newest "$(w "$FEED_DIR")" | tr -d '\r')
    [ -n "$newest" ] || die "the list names no release: nothing to set"
    # A real signature of a changed list goes through --prepare and `sign
    # --expect-sha256`, so a person reads the exact list first.
    if [ -n "$sign_for" ] && [ $rehearsal -eq 0 ]; then
      die "set signs for real only in two steps: set ... --prepare (read the summary), then sign --sign-for-release $newest --expect-sha256 <SHA-256>"
    fi
    require_gate "$newest"
    args=()
    set -- ${rest[@]+"${rest[@]}"}
    while [ $# -gt 0 ]; do
      case "$1" in
        --min-supported | --deadline | --deadline-reason | --unsafe | --safe)
          [ $# -ge 2 ] || die "$1 needs a value"; args+=("$1" "$2"); shift 2 ;;
        --clear-deadline | --allow-newest-unsafe) args+=("$1"); shift ;;
        *) die "unknown argument: $1" ;;
      esac
    done
    py set "$(w "$FEED_DIR")" ${args[@]+"${args[@]}"} ${tkey[@]+"${tkey[@]}"}
    py summary "$(w "$FEED_DIR/releases.json.next")"
    if [ $prepare -eq 1 ]; then
      log "prepared $FEED_DIR/releases.json.next (not signed). Read the summary above, then sign exactly this list with:"
      log "    FEED_DIR=$FEED_DIR DESKTOP_RELEASE_SIGNING_ACCOUNT=<release-signing account> packaging/releases-feed.sh sign --sign-for-release $newest --expect-sha256 $(py next-sha256 "$(w "$FEED_DIR")" | tr -d '\r')"
      exit 0
    fi
    sign_next "desktop-releases-set"
    ;;
  resign)
    parse_mode "$@"
    [ ${#rest[@]} -eq 0 ] || die "unknown argument: ${rest[0]}"
    need_feed_dir
    newest=$(py newest "$(w "$FEED_DIR")" | tr -d '\r')
    [ -n "$newest" ] || die "the list names no release: nothing to re-sign"
    require_gate "$newest"
    py resign "$(w "$FEED_DIR")" ${tkey[@]+"${tkey[@]}"}
    sign_next "desktop-releases-resign"
    ;;
  withdraw)
    parse_mode "$@"
    [ ${#rest[@]} -eq 1 ] || die "withdraw <version> (--dry-run | --sign-for-release <version>)"
    VER=${rest[0]}
    require_gate "$VER"
    need_feed_dir
    py withdraw "$(w "$FEED_DIR")" "$VER" ${tkey[@]+"${tkey[@]}"}
    sign_next "desktop-releases-withdraw-$VER"
    ;;
  publish)
    parse_mode "$@"
    [ ${#rest[@]} -eq 0 ] || die "unknown argument: ${rest[0]}"
    [ -z "$sign_for" ] || die "publish does not sign: no --sign-for-release"
    need_feed_dir
    [ -f "$FEED_DIR/releases.bundle.json" ] || die "no bundle: sign a list first"
    if [ $dry -eq 0 ]; then require_bucket_env; fi
    # The sequence check, publication ledger and upload all refer to one
    # immutable snapshot, even if the operator prepares another list.
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    mkdir "$tmp/current"
    cp "$FEED_DIR/releases.json" "$FEED_DIR/releases.json.sig" "$FEED_DIR/releases.bundle.json" "$tmp/"
    bundle="$tmp/releases.bundle.json"
    # A real or rehearsal publish never sends a list with the ECDSA
    # signature alone: apps from 0.1.0-rc.6, rehearsal builds included,
    # refuse it.
    pqreq=()
    [ $dry -eq 0 ] && pqreq=(--require-pq)
    py check-bundle "$(w "$bundle")" --match-pair "$(w "$tmp")" ${tkey[@]+"${tkey[@]}"} ${pqreq[@]+"${pqreq[@]}"}
    if [ $dry -eq 0 ]; then check_bucket_account; fi
    sha=$(b64sha "$bundle")
    if [ $dry -eq 1 ]; then
      log "DRY RUN: would check that the bundle's sequence is above the one $SITE serves, then:"
      log "    aws s3api put-object --bucket <DESKTOP_RELEASES_BUCKET> --key $BUNDLE_KEY --body <FEED_DIR>/releases.bundle.json --content-type application/json --checksum-algorithm SHA256 --checksum-sha256 $sha"
      log "DRY RUN done: no AWS call, no site request"
      exit 0
    fi
    here=$(py sequence "$(w "$tmp/releases.json")" | tr -d '\r')
    check_transition "$bundle" "$tmp/current"
    # Never the same sequence with other bytes than a list published before.
    py ledger-check "$(w "$FEED_DIR")" "$(w "$tmp")"
    aws s3api put-object ${s3_profile[@]+"${s3_profile[@]}"} --bucket "$bucket" --key "$BUNDLE_KEY" \
      --body "$(w "$bundle")" --content-type application/json \
      --checksum-algorithm SHA256 --checksum-sha256 "$sha" > /dev/null
    py ledger-add "$(w "$FEED_DIR")" "$(w "$tmp")"
    log "uploaded $BUNDLE_KEY (sequence $here); check with: packaging/releases-feed.sh served"
    ;;
  upload-release)
    [ $# -ge 2 ] || { usage; exit 2; }
    DIR=$1; VER=$2; shift 2
    [[ "$VER" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || die "bad version $VER"
    parse_mode "$@"
    [ ${#rest[@]} -eq 0 ] || die "unknown argument: ${rest[0]}"
    [ -z "$sign_for" ] && [ $prepare -eq 0 ] || die "upload-release takes only --dry-run"
    if [ $rehearsal -eq 1 ]; then
      [[ "$VER" =~ ^0\.0\.900-rehearsal(\.(0|[1-9][0-9]*))?$ ]] || die "$VER is not a rehearsal version (0.0.900-rehearsal.N)"
    else
      case "$VER" in *-rehearsal | *-rehearsal.*) die "$VER is a rehearsal version: upload it with --rehearsal" ;; esac
    fi
    "$py_bin" -I -c "import json,sys;d=json.load(open(sys.argv[1]));sys.exit(0 if d.get('version')==sys.argv[2] and (d.get('identity')=='production' or sys.argv[3]=='1') and not d.get('dry_run') and not d.get('desktop_dirty') else 1)" \
      "$(w "$DIR/release.json")" "$VER" "$dry" || die "$DIR/release.json is not a clean production build of $VER"
    files=$(py release-files "$(w "$DIR")" | tr -d '\r')
    if [ $dry -eq 1 ]; then
      log "DRY RUN: would upload to s3://<DESKTOP_RELEASES_BUCKET>/releases/$VER/:"
      printf '%s\n' "$files" | while read -r sha size name; do
        log "    $name  $size bytes  sha256 $sha  ($(content_type_of "$name"))"
      done
      exit 0
    fi
    require_bucket_env
    check_bucket_account
    while read -r sha size name; do
      key="releases/$VER/$name"
      want=$(hex_to_b64 "$sha")
      ctype=$(content_type_of "$name")
      have=$(aws s3api head-object ${s3_profile[@]+"${s3_profile[@]}"} --bucket "$bucket" --key "$key" \
        --checksum-mode ENABLED --query ChecksumSHA256 --output text 2>/dev/null < /dev/null | tr -d '\r' || true)
      if [ -n "$have" ] && [ "$have" != "None" ]; then
        [ "$have" = "$want" ] || die "$key is already in the bucket with another SHA-256: refusing"
        log "  $key: already there, same SHA-256"
      else
        aws s3api put-object ${s3_profile[@]+"${s3_profile[@]}"} --bucket "$bucket" --key "$key" \
          --body "$(w "$DIR/$name")" --content-type "$ctype" \
          --checksum-algorithm SHA256 --checksum-sha256 "$want" < /dev/null > /dev/null
      fi
      read -r got_sha got_size got_type <<< "$(aws s3api head-object ${s3_profile[@]+"${s3_profile[@]}"} \
        --bucket "$bucket" --key "$key" --checksum-mode ENABLED \
        --query '[ChecksumSHA256,ContentLength,ContentType]' --output text < /dev/null | tr -d '\r' | tr '\t' ' ')"
      [ "$got_sha" = "$want" ] || die "$key: S3 reports SHA-256 $got_sha, expected $want"
      [ "$got_size" = "$size" ] || die "$key: S3 reports $got_size bytes, expected $size"
      # got_type is the rest of the line ("text/plain; charset=utf-8").
      # Media types and charset names ignore case and the spaces around ";".
      [ "$(same_type "$got_type")" = "$(same_type "$ctype")" ] || die "$key: content type $got_type, expected $ctype"
      log "  $key: $size bytes, SHA-256 checked by S3 and read back ($ctype)"
    done <<< "$files"
    ;;
  served)
    test_key=()
    for a in "$@"; do
      case "$a" in
        --test-key) test_key=(--test-key) ;;
        *) die "unknown argument: $a" ;;
      esac
    done
    need_feed_dir
    bundle="$FEED_DIR/releases.bundle.json"
    [ -f "$bundle" ] || die "no $bundle"
    tries=${SERVED_TRIES:-25}; interval=${SERVED_INTERVAL:-30}
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    ok=
    for i in $(seq 1 "$tries"); do
      q="served-$(date +%s)-$RANDOM$RANDOM"
      if curl -fsS --max-time 30 -D "$(w "$tmp/list.h")" -o "$(w "$tmp/list")" "$SITE/desktop/releases.json?pair=$q" \
        && curl -fsS --max-time 30 -D "$(w "$tmp/sig.h")" -o "$(w "$tmp/sig")" "$SITE/desktop/releases.json.sig?pair=$q" \
        && py served-check "$(w "$tmp/list")" "$(w "$tmp/sig")" "$(header_of "$tmp/list.h" X-Release-List-Pair)" \
          "$(header_of "$tmp/sig.h" X-Release-List-Pair)" "$(w "$bundle")" --require-pq ${test_key[@]+"${test_key[@]}"}; then
        ok=1; break
      fi
      [ "$i" -lt "$tries" ] && sleep "$interval"
    done
    [ -n "$ok" ] || die "after $tries tries $SITE does not serve this bundle"
    ;;
  verify)
    need_feed_dir
    py verify "$(w "$FEED_DIR")" "$@"
    ;;
  key)
    py key
    ;;
  -h | --help | "")
    usage
    [ -n "$cmd" ] || exit 2
    ;;
  *)
    die "unknown command $cmd"
    ;;
esac
