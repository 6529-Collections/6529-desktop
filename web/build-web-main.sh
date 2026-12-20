#!/usr/bin/env bash
# Builds web-dist-main/: the 6529 website from its own repository
# (6529-Collections/6529seize-frontend), as a Next.js standalone production
# server for 6529 Desktop. This replaces build-web.sh (the 6529-core fork)
# once the website carries the desktop code. See web/README.md.
#
# Usage: web/build-web-main.sh [--web-src DIR] [--out DIR] [--merge REF]...
#                              [--skip-install] [--skip-build]
#
#   WEB_REPO   existing website clone used to create the build worktree
#              (required unless --web-src points at a prepared checkout)
#   WEB_REF    commit, branch or tag to build (default: origin/main)
#   WEB_SRC    worktree path (default: web/.build/web-src)
#   OUT_DIR    output folder (default: web-dist-main/ at the repo root)
#   --merge    also merge REF into the worktree without committing (for
#              testing unmerged pull requests on top of WEB_REF); repeatable
#
# Never reads .env files or credentials: builds against the public production
# backend with every key empty, and refuses to build if a .env file exists in
# the checkout (the website's next.config.ts loads `.env` and
# `.env.production` at build time).

set -euo pipefail

WEB_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$WEB_DIR/.." && pwd)"

WEB_SRC="${WEB_SRC:-$WEB_DIR/.build/web-src}"
OUT_DIR="${OUT_DIR:-$REPO_ROOT/web-dist-main}"
WEB_REF_SET="${WEB_REF:+1}"
WEB_REF="${WEB_REF:-origin/main}"
SKIP_INSTALL=0
SKIP_BUILD=0
MERGES=()

while [[ $# -gt 0 ]]; do
  case "$1" in
    --web-src) WEB_SRC="$2"; shift 2 ;;
    --out) OUT_DIR="$2"; shift 2 ;;
    --merge) MERGES+=("$2"); shift 2 ;;
    --skip-install) SKIP_INSTALL=1; shift ;;
    --skip-build) SKIP_BUILD=1; shift ;;
    *) echo "Unknown argument: $1" >&2; exit 1 ;;
  esac
done

log() { printf '[build-web-main] %s\n' "$*"; }

if [[ ! -d "$WEB_SRC/.git" && ! -f "$WEB_SRC/.git" ]]; then
  if [[ -z "${WEB_REPO:-}" ]]; then
    echo "Set WEB_REPO to a 6529seize-frontend clone, or pass --web-src." >&2
    exit 1
  fi
  log "creating worktree of $WEB_REF"
  git -C "$WEB_REPO" fetch origin
  # LF checkout: the website's prebuild hashes source files
  # (memes-calendar check), so a core.autocrlf=true checkout fails it.
  git -C "$WEB_REPO" -c core.autocrlf=false worktree add --detach "$WEB_SRC" "$WEB_REF"
  if [[ ${#MERGES[@]} -gt 0 ]]; then
    # One (octopus) merge: a second `merge --no-commit` cannot start while the
    # first is uncommitted.
    log "merging ${MERGES[*]} (not committed)"
    git -C "$WEB_SRC" -c core.autocrlf=false merge --no-commit --no-ff "${MERGES[@]}"
  fi
else
  if [[ ${#MERGES[@]} -gt 0 ]]; then
    echo "--merge applies only when this script creates the worktree; merge by hand in $WEB_SRC." >&2
    exit 1
  fi
  # An existing checkout is built as it is; record what it is.
  [[ -n "$WEB_REF_SET" ]] || WEB_REF="existing checkout"
fi

if node -e "process.exit(require('fs').readFileSync(process.argv[1],'utf8').includes(String.fromCharCode(13))?0:1)" "$WEB_SRC/app/layout.tsx"; then
  echo "Website checkout has CRLF line endings; recreate it with core.autocrlf=false:" >&2
  echo "  git -C \"$WEB_SRC\" -c core.autocrlf=false rm --cached -r -q . && git -C \"$WEB_SRC\" -c core.autocrlf=false reset -q --hard HEAD" >&2
  exit 1
fi
for env_file in "$WEB_SRC"/.env*; do
  case "$(basename "$env_file")" in
    .env.sample|.envrc|'.env*') ;;
    *) echo "Refusing to build: $env_file exists (builds must not read local secrets)." >&2; exit 1 ;;
  esac
done

web_commit="$(git -C "$WEB_SRC" rev-parse HEAD)"
merge_heads=""
merge_head_file="$(cd "$WEB_SRC" && git rev-parse --path-format=absolute --git-path MERGE_HEAD)"
if [[ -f "$merge_head_file" ]]; then
  # Uncommitted merges of --merge refs (BUILD.json records them).
  merge_heads="$(tr -s '\r\n' ',,' < "$merge_head_file" | sed 's/,$//')"
fi

# Another checkout's `6529` wrapper or pnpm shim on PATH makes the website's
# own wrapper resolve the wrong pnpm (it then runs in that other checkout).
clean_path=""
IFS=':' read -r -a path_parts <<< "$PATH"
for part in "${path_parts[@]}"; do
  [[ -z "$part" || -e "$part/6529" ]] && continue
  clean_path="${clean_path:+$clean_path:}$part"
done
export PATH="$clean_path"

# No secrets: production's build adds server-only and analytics keys from CI
# secrets. The desktop build leaves every one of them unset.
for secret in ALCHEMY_API_KEY ETHEREUM_RPC_URL GIPHY_API_KEY STAGING_API_KEY \
  AWS_RUM_APP_ID AWS_RUM_REGION AWS_RUM_SAMPLE_RATE NEXT_PUBLIC_MIXPANEL_TOKEN \
  SENTRY_AUTH_TOKEN SENTRY_DSN DEV_MODE_AUTH_JWT USE_DEV_AUTH DEV_MODE_WALLET_ADDRESS; do
  unset "$secret"
done
# PORT and HOSTNAME are part of the website's public env schema: a value set
# at build time would be baked into the bundle.
unset PORT HOSTNAME VERSION

# The public build environment of the website's production build: the
# top-level `env:` block of .github/workflows/production-build-artifact.yml in
# this checkout (WEB_REF), so the bundle gets exactly the endpoints, feature
# flags, identity/waves move schedule and 6529 Network chain settings that
# production builds from the same commit. production-env.cjs parses it
# strictly, refuses secrets and GitHub expressions, and fails when the move
# schedule or chain settings are missing.
prod_workflow="$WEB_SRC/.github/workflows/production-build-artifact.yml"
prod_env="$(node "$WEB_DIR/production-env.cjs" "$prod_workflow")"
prod_keys=()
while IFS= read -r entry; do
  [[ -n "$entry" ]] || continue
  export "$entry"
  prod_keys+=("${entry%%=*}")
done <<< "$prod_env"
log "public build env from production-build-artifact.yml: ${prod_keys[*]}"

# Desktop-only values, set after production's. ASSETS_FROM_S3=false: the
# desktop window must load `_next/static` from the local server, not the CDN
# (the assembler fails otherwise). DESKTOP_APP_BUILD=true: the website's CSP
# connect-src then allows Tauri's IPC origins (website
# config/securityHeaders.ts; the assembler checks it).
desktop_env() { # <key> <value>: export, and log where production differs
  local entry
  while IFS= read -r entry; do
    if [[ "${entry%%=*}" == "$1" && "${entry#*=}" != "$2" ]]; then
      log "desktop value $1=$2 (production: ${entry#*=})"
    fi
  done <<< "$prod_env"
  export "$1=$2"
}
desktop_env NODE_ENV production
desktop_env ASSETS_FROM_S3 false
desktop_env DESKTOP_APP_BUILD true
desktop_env NEXT_TELEMETRY_DISABLED 1
desktop_env VERSION_BUILD_TIMESTAMP "$(git -C "$WEB_SRC" show -s --format=%cI HEAD)"

web6529() { (cd "$WEB_SRC" && bash bin/6529 "$@"); }

started=$(date +%s)
if [[ "$SKIP_INSTALL" != "1" ]]; then
  log "installing dependencies (6529 ci)"
  web6529 ci
fi

if [[ "$SKIP_BUILD" != "1" ]]; then
  log "clean"
  rm -rf "$WEB_SRC/.next"
  # The 6529 Network table this build carries, taken before prebuild and
  # recorded in .next with the build's BUILD_ID once next build finished
  # (wallet-tables.cjs): the assembler copies that record into BUILD.json and
  # refuses a record of another build or a checkout whose table changed since,
  # so a --skip-build reassembly names the table it carries.
  wallet_tables="$(node "$WEB_DIR/wallet-tables.cjs" hashes "$WEB_SRC")"
  # The website's build:ci minus museum:build-cardinality and postbuild (the
  # sitemap): neither changes what the server serves.
  log "prebuild (env schema, generated API client, help index)"
  web6529 run prebuild
  # The API docs site (/tools/api): exported into public/ before next build
  # whenever the website's own production build does it, so the bundle serves
  # the docs that 6529.io serves from the same commit.
  if grep -q 'run api-docs:bundle' "$prod_workflow"; then
    log "API docs (api-docs:bundle, as production-build-artifact.yml)"
    web6529 run api-docs:bundle
  fi
  log "next build"
  web6529 run base-build
  node "$WEB_DIR/wallet-tables.cjs" record "$WEB_SRC" "$wallet_tables"
fi

log "assembling $OUT_DIR"
node "$WEB_DIR/assemble-web-main.cjs" --web "$WEB_SRC" --out "$OUT_DIR" \
  --ref "$WEB_REF" --commit "$web_commit" ${merge_heads:+--merge-heads "$merge_heads"}

log "done in $(( $(date +%s) - started ))s"
