#!/usr/bin/env bash
# Build fresh images from two source snapshots. The caller owns this temporary tree.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(pwd)
source_dir="$work/src"
signer="$source_dir/packaging/signing/releases_feed.py"
python3 -I "$signer" openssl
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$work/target}"
export DESKTOP_UPDATE_CHANNEL=test
export DESKTOP_UPDATE_FEED_URL=http://127.0.0.1:42871/desktop-releases.json
export CARGO_INCREMENTAL=0

download() {
  curl --fail --silent --show-error --location --proto '=https' --retry 2 --max-time 180 "$1" -o "$2"
  printf '%s  %s\n' "$3" "$2" | sha256sum -c -
}

download https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64 \
  runtime 2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d
version=$(sed -n 's/^version=//p' src/packaging/node.pin)
checksum=$(sed -n 's/^sha256\.linux-x64\.tar\.gz=//p' src/packaging/node.pin)
node=node-v$version-linux-x64
download "https://nodejs.org/dist/v$version/$node.tar.gz" node.tar.gz "$checksum"

# Keep the Linux resource paths, icon, launch arguments and dev identity.
# The sample site needs the server and Node. It does not run Core.
app="$work/Desktop.AppDir"
resources="$app/usr/lib/6529 Desktop"
mkdir -p "$app/usr/bin" "$resources/node" releases sign
tar xf node.tar.gz --strip-components=1 -C "$resources/node" "$node/bin/node"
test "$("$resources/node/bin/node" --version)" = "v$version"
cp -a src/dev/fake-web "$resources/web"
cp "$here/site.html" "$resources/web/bridge-selftest.html"
sed -i 's/^    res\.writeHead(200, .*\.end(page);$/    return sendFile(res, "bridge-selftest.html");/' "$resources/web/server.js"
grep -Fq 'return sendFile(res, "bridge-selftest.html")' "$resources/web/server.js"
"$resources/node/bin/node" --check "$resources/web/server.js"
cp src/src-tauri/icons/128x128.png "$app/desktop-6529.png"
cat > "$app/desktop-6529.desktop" <<'ENTRY'
[Desktop Entry]
Type=Application
Name=6529 Desktop Rehearsal
Exec=desktop-6529 %U
Icon=desktop-6529
Categories=Network;
MimeType=x-scheme-handler/localcore6529;
ENTRY
cat > "$app/AppRun" <<'RUN'
#!/bin/sh
set -eu
printf '%s\t%s\t%s\t%s\n' "$$" "$APPIMAGE" "$APPDIR" "$#" >> "$HOME/starts"
# Emulate a linuxdeploy hook. A restart must keep the host paths and
# drop the previous image's paths before this script runs again.
if [ -n "${DESKTOP_TEST_SEARCH:-}" ]; then
  [ "$DESKTOP_TEST_SEARCH" = "/kept/start:/kept/end" ] || exit 71
fi
export DESKTOP_TEST_SEARCH="/kept/start:$APPDIR//usr/lib:/kept/end"
exec "$APPDIR/usr/bin/desktop-6529" "$@"
RUN
chmod 755 "$app/AppRun"

feed() { python3 -I "$signer" "$@" --rehearsal; }
sign_next() {
  local dir=$1 signature
  feed cosign-test "$dir" --test-key
  feed digest "$dir" >/dev/null
  signature=$(feed sign-test "$dir")
  feed attach "$dir" "$signature" --test-key
  feed verify "$dir" --test-key >/dev/null
}

revocation_lists() {
  local version=$1
  cp -a releases/feed2 releases/feedwithdrawn
  feed withdraw releases/feedwithdrawn "$version" --test-key
  sign_next releases/feedwithdrawn
  cp -a releases/feed2 releases/feedunsafe
  feed set releases/feedunsafe --unsafe "$version=Rehearsal" --allow-newest-unsafe --test-key
  sign_next releases/feedunsafe
}

for n in 0 1 2 3; do
  v=0.0.900-rehearsal.$n
  release="$work/releases/$v"
  name="6529-Desktop_${v}_linux-x86_64.AppImage"
  mkdir "$release"
  (
    # Linux RC10 shipped with the feed only. Keep that feature selection.
    if [[ $n == 0 ]]; then
      cd legacy/src-tauri
      features=update-feed,selftest
    else
      cd src/src-tauri
      features=rehearsal,selftest
    fi
    sed -i "s/^  \"version\": .*/  \"version\": \"$v\",/" tauri.conf.json
    sed -i "/^name = \"desktop-6529\"$/{n;s/^version = .*/version = \"$v\"/;}" Cargo.toml Cargo.lock
    umask 022
    cargo build --release --locked --features "$features"
  )
  cp "$CARGO_TARGET_DIR/release/desktop-6529" "$app/usr/bin/"
  mksquashfs "$app" image.sqfs -processors 2 -comp zstd -Xcompression-level 3 -noappend -no-progress -quiet
  cat runtime image.sqfs > "$release/$name"
  chmod 755 "$release/$name"
  "$release/$name" --appimage-version
  sha256sum "$release/$name" "$app/usr/bin/desktop-6529"
  sha256sum "$app/usr/bin/desktop-6529" | cut -d " " -f 1 > "releases/host$n.sha256"
  [[ $n != 0 ]] || continue

  printf '{"commit":"%s","identity":"dev","version":"%s"}\n' "${1:?expected current commit}" "$v" > "$release/release.json"
  (cd "$release" && sha256sum "$name" release.json > SHA256SUMS)
  echo "Local Desktop rehearsal $v" > notes
  feed add sign "$release" "$v" --notes-file notes --test-key
  sign_next sign
  cp -a sign "releases/feed$n"
  if [[ $n == 2 ]]; then revocation_lists "$v"; fi
done
