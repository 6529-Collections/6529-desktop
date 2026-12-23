#!/usr/bin/env bash
# Run from a clean checkout with RC10 history and a disposable build account.
set -euo pipefail
umask 077
passes=(standard)
if [[ $# == 1 && $1 == --extended ]]; then
  passes+=(extended)
elif [[ $# != 0 ]]; then
  echo "Usage: bash tests/linux-updater/run.sh [--extended]" >&2
  exit 2
fi
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)
[[ "$(uname -sm)" == "Linux x86_64" && $EUID != 0 ]] || {
  echo "Run this test as an ordinary Linux x86_64 user" >&2
  exit 1
}
legacy=f1e047764c9f5037f4c4f90a51c5043f51672cb5
current=$(git -C "$repo" rev-parse HEAD)
git -C "$repo" diff --exit-code HEAD --quiet || {
  echo "The rehearsal builds committed files. Commit your changes first." >&2
  exit 1
}
echo "Rehearsing $legacy to $current"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
cd "$work"
mkdir src legacy
git -C "$repo" archive "$current" | tar xf - -C src
git -C "$repo" archive "$legacy" | tar xf - -C legacy
python3 -IB src/crates/updater-6529/verify.py
bash "$here/build.sh" "$current"

# Each pass gets a fresh network with loopback only, a new PID namespace,
# a private display, a private bus and empty home directories.
etc=()
for item in passwd group hosts nsswitch.conf alternatives/awk fonts xdg localtime dbus-1 ld.so.cache os-release X11; do
  if [[ -e /etc/$item ]]; then etc+=(--ro-bind "/etc/$item" "/etc/$item"); fi
done
for mode in extract fuse; do
  device=()
  if [[ $mode == fuse ]]; then
    if [[ ! -r /dev/fuse || ! -w /dev/fuse ]]; then
      echo "::warning::FUSE untested. No writable FUSE device on this runner."
      [[ ${REQUIRE_FUSE:-1} == 0 ]] || exit 1
      continue
    fi
    device+=(--dev-bind /dev/fuse /dev/fuse)
  fi
  for pass in "${passes[@]}"; do
    flags=()
    if [[ $pass == extended ]]; then flags+=(--extended); fi
    echo "Testing $mode ($pass)"
    env -i PATH=/usr/bin:/bin HOME=/tmp/home LANG=C.UTF-8 \
      bwrap --unshare-all --die-with-parent --ro-bind /usr /usr \
      --symlink /usr/lib /lib --symlink /usr/lib64 /lib64 \
      --symlink /usr/bin /bin --symlink /usr/sbin /sbin "${etc[@]}" \
      --proc /proc --dev /dev "${device[@]}" --ro-bind /sys /sys \
      --tmpfs /tmp --tmpfs /run --tmpfs /var --ro-bind "$work/releases" /releases \
      --ro-bind "$here" /test --chdir /tmp -- \
      /bin/bash /test/display.sh "$mode" "${flags[@]}"
  done
done
