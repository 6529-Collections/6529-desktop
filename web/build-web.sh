#!/usr/bin/env bash
# Rebuilds web-dist/: the 6529-core renderer as a standalone Next.js
# production server for 6529 Desktop. See web/README.md.
#
# Usage: web/build-web.sh [--core-src DIR] [--out DIR] [--skip-install]
#
#   CORE_REPO   existing 6529-core clone used to create the build worktree
#               (required unless --core-src points at a prepared checkout)
#   CORE_REF    commit to build (default: core_commit in web/SOURCE.json)
#   CORE_SRC    worktree path (default: web/.build/core-src)
#   OUT_DIR     output folder (default: web-dist/ at the repo root)
#
# Never reads .env files or credentials: builds against the public production
# backend with empty API keys.

set -euo pipefail

WEB_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$WEB_DIR/.." && pwd)"

CORE_SRC="${CORE_SRC:-$WEB_DIR/.build/core-src}"
OUT_DIR="${OUT_DIR:-$REPO_ROOT/web-dist}"
SKIP_INSTALL=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --core-src) CORE_SRC="$2"; shift 2 ;;
    --out) OUT_DIR="$2"; shift 2 ;;
    --skip-install) SKIP_INSTALL=1; shift ;;
    *) echo "Unknown argument: $1" >&2; exit 1 ;;
  esac
done

CORE_REF="${CORE_REF:-$(node -e 'process.stdout.write(require(require("path").resolve(process.argv[1])).core_commit)' "$WEB_DIR/SOURCE.json")}"

log() { printf '[build-web] %s\n' "$*"; }

if [[ ! -d "$CORE_SRC/.git" && ! -f "$CORE_SRC/.git" ]]; then
  if [[ -z "${CORE_REPO:-}" ]]; then
    echo "Set CORE_REPO to a 6529-core clone, or pass --core-src." >&2
    exit 1
  fi
  log "creating worktree of $CORE_REF"
  git -C "$CORE_REPO" fetch origin
  # LF checkout: the renderer's prebuild hashes source files (memes-calendar
  # manifest), so a CRLF checkout from core.autocrlf=true fails the build.
  git -C "$CORE_REPO" -c core.autocrlf=false worktree add --detach "$CORE_SRC" "$CORE_REF"
fi
if node -e "process.exit(require('fs').readFileSync(process.argv[1],'utf8').includes(String.fromCharCode(13))?0:1)" "$CORE_SRC/renderer/shared/memes-calendar/index.ts"; then
  echo "6529-core checkout has CRLF line endings; recreate it with core.autocrlf=false:" >&2
  echo "  git -C \"$CORE_SRC\" -c core.autocrlf=false rm --cached -r -q . && git -C \"$CORE_SRC\" -c core.autocrlf=false reset -q --hard HEAD" >&2
  exit 1
fi

actual_ref="$(git -C "$CORE_SRC" rev-parse HEAD)"
if [[ "$actual_ref" != "$CORE_REF"* ]]; then
  echo "6529-core checkout is at $actual_ref, expected $CORE_REF" >&2
  exit 1
fi
for env_file in .env .env.local renderer/.env renderer/.env.local; do
  if [[ -e "$CORE_SRC/$env_file" ]]; then
    echo "Refusing to build: $CORE_SRC/$env_file exists (builds must not read local secrets)." >&2
    exit 1
  fi
done

# Other repos' `6529` wrappers or pnpm shims on PATH break 6529-core's own
# wrapper; keep only real tool directories.
clean_path=""
IFS=':' read -r -a path_parts <<< "$PATH"
for part in "${path_parts[@]}"; do
  [[ -z "$part" || -e "$part/6529" ]] && continue
  clean_path="${clean_path:+$clean_path:}$part"
done
export PATH="$clean_path"

# The build environment `scripts/desktop-build-target.cjs dist-*-production`
# sets, minus electron-builder.
export APP_ENVIRONMENT=production
export BACKEND_TARGET=live
export CORE_SCHEME=core6529
export BASE_ENDPOINT=https://6529.io
export API_ENDPOINT=https://api.6529.io
export WS_ENDPOINT=wss://ws.6529.io
export STAGING_API_KEY=
export NEXT_PUBLIC_E2EE_DM_ENABLED=true
export NEXT_PUBLIC_FEATURE_SIGNED_MESSAGES=true
export NEXT_PUBLIC_FEATURE_APP_DEVICE_GRANTS=true
export ASSETS_FROM_S3=false
export NEXT_TELEMETRY_DISABLED=1
export ELECTRON_SKIP_BINARY_DOWNLOAD=1
case "$(uname -s)" in
  MINGW*|MSYS*|CYGWIN*) export DESKTOP_BUILD_PLATFORM=win32 ;;
  Darwin) export DESKTOP_BUILD_PLATFORM=darwin ;;
  *) export DESKTOP_BUILD_PLATFORM=linux ;;
esac

core6529() { (cd "$CORE_SRC" && bash bin/6529 "$@"); }

started=$(date +%s)
if [[ "$SKIP_INSTALL" != "1" ]]; then
  log "installing dependencies (6529 ci)"
  core6529 ci
fi

log "clean"
rm -rf "$CORE_SRC/renderer/out" "$CORE_SRC/renderer/.next" "$CORE_SRC/next.config.mjs" "$CORE_SRC/main"

log "env schema + baked public runtime"
core6529 run build-env-schema
log "next.config.mjs"
core6529 run build-next-config
# build-renderer minus `lint:quiet` (lint does not change the output).
log "renderer prebuild"
core6529 exec node scripts/run-renderer-pnpm.cjs run prebuild
log "renderer next build"
core6529 exec node scripts/run-renderer-pnpm.cjs run base-build
log "materialise renderer/out/node_modules"
core6529 run materialize-renderer-externals

log "assembling $OUT_DIR"
node "$WEB_DIR/assemble-web-dist.cjs" --core "$CORE_SRC" --out "$OUT_DIR"

log "done in $(( $(date +%s) - started ))s"
