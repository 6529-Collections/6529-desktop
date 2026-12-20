#!/usr/bin/env bash
# Swaps the web bundle's sharp native packages for another platform's.
#
#   packaging/sharp-platform.sh <web dir> <platform>[,<platform>...] <node binary> <cache dir>
#
# The web bundle is built on Windows x64 and carries @img/sharp-win32-x64 (the
# only native code in it: sharp's .node addon and libvips, used by Next.js image
# optimisation). For <platform> (a key in packaging/sharp.pin, e.g.
# darwin-arm64) this removes every @img/sharp-* platform package from
# the bundle's node_modules/@img (renderer/out/node_modules for the fork
# layout, node_modules for WEB_LAYOUT=website), fetches the pinned packages with
# `npm pack`, checks each tarball's sha512 against sharp.pin, unpacks them in
# place and loads sharp once with <node binary> to prove the addon works.
# Run it on a staged copy of the bundle, never on the original.
#
# Several platforms (a comma list: darwin-arm64,darwin-x64 for the universal
# macOS app) install every listed platform's packages side by side; sharp
# picks the one for process.arch at run time. Each is then loaded with
# `arch -<cpu> <node binary>` where this Mac can run that CPU's code (x86_64 on
# Apple silicon needs Rosetta 2); the others are reported as not loaded here.
# <node binary> must hold every listed CPU (build-macos.sh lipos a universal
# node).
set -euo pipefail
. "$(dirname "$0")/lib.sh"

[ $# -eq 4 ] || die "usage: sharp-platform.sh <web dir> <platform>[,<platform>...] <node binary> <cache dir>"
web="$1"; platforms="$2"; node_bin="$3"; cache="$4"
runtime="$(web_runtime_dir "$web")"
img="$runtime/node_modules/@img"
[ -d "$img" ] || die "no @img folder in $web"
check_sharp_version "$web"
specs=""
keep="" # the package folders the bundle may hold native addons in (extended regex)
for platform in ${platforms//,/ }; do
  case "$platform" in
    "" | *[!a-z0-9-]*) die "bad platform '$platform' (a key in packaging/sharp.pin)" ;;
  esac
  p_specs="$(sed -n "s/^$platform=//p" "$pkg_dir/sharp.pin" | tr -d '\r')"
  [ -n "$p_specs" ] || die "sharp.pin has no packages for $platform"
  specs="${specs:+$specs
}$p_specs"
  keep="${keep:+$keep|}@img/sharp-$platform/"
done

for old in "$img"/sharp-*; do
  [ -e "$old" ] && rm -rf "$old"
done

mkdir -p "$cache"
cache="$(cd "$cache" && pwd)"
printf '%s\n' "$specs" | while read -r spec integrity; do
  name="${spec%@*}"          # @img/sharp-darwin-arm64
  short="${name#@img/}"      # sharp-darwin-arm64
  version="${spec##*@}"
  tgz="$cache/img-$short-$version.tgz"
  if [ ! -f "$tgz" ]; then
    log "npm pack $spec"
    (cd "$cache" && npm pack --silent "$spec" >/dev/null && mv "img-$short-$version.tgz" "$tgz" 2>/dev/null || true)
    [ -f "$tgz" ] || die "npm pack did not produce img-$short-$version.tgz"
  fi
  have="sha512-$("$node_bin" -e 'const c=require("crypto"),f=require("fs");process.stdout.write(c.createHash("sha512").update(f.readFileSync(process.argv[1])).digest("base64"))' "$tgz")"
  [ "$have" = "$integrity" ] || die "$spec: tarball $have does not match sharp.pin"
  mkdir -p "$img/$short"
  tar -xzf "$tgz" -C "$img/$short" --strip-components 1
  log "installed $spec (integrity verified)"
done

# Load sharp from the bundle and encode one pixel; the arguments run node.
load_sharp() {
  (
    cd "$runtime"
    "$@" -e '
      const sharp = require("./node_modules/sharp");
      sharp({ create: { width: 1, height: 1, channels: 3, background: "#000" } })
        .png().toBuffer()
        .then(b => { console.log("[packaging] sharp " + sharp.versions.sharp + " works on " + process.platform + "-" + process.arch + " (" + b.length + " byte png)"); })
        .catch(e => { console.error(e); process.exit(1); });'
  )
}
case "$platforms" in
  *,*)
    [ "$(uname -s)" = Darwin ] || die "several platforms are for the universal macOS app: run this on a Mac"
    loaded=0
    for platform in ${platforms//,/ }; do
      case "$platform" in
        darwin-arm64) cpu=arm64 ;;
        darwin-x64) cpu=x86_64 ;;
        *) die "several platforms are for the universal macOS app only (got $platform)" ;;
      esac
      if arch "-$cpu" /usr/bin/true 2>/dev/null; then
        load_sharp arch "-$cpu" "$node_bin" || die "sharp for $platform does not load ($cpu)"
        loaded=$((loaded + 1))
      else
        log "sharp for $platform: not loaded here (this Mac cannot run $cpu code; Rosetta 2 runs x86_64 on Apple silicon)"
      fi
    done
    [ $loaded -gt 0 ] || die "sharp was loaded for none of $platforms"
    ;;
  *) load_sharp "$node_bin" ;;
esac
if find "$web" -name '*.node' | grep -v -E "$keep" | grep -q .; then
  find "$web" -name '*.node' >&2
  die "native addons for another platform are left in the bundle"
fi
