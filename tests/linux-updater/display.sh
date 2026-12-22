#!/usr/bin/env bash
# Executed only inside run.sh's temporary namespace.
set -euo pipefail
[[ -f /test/drive.py && -d /releases && $HOME == /tmp/home && ! -e /etc/machine-id ]]
umask 077
mkdir -p "$HOME" /tmp/runtime /var/lib/dbus
dbus-uuidgen --ensure=/var/lib/dbus/machine-id
ln -s /var/lib/dbus/machine-id /etc/machine-id
ln -s /proc/mounts /etc/mtab
export XDG_RUNTIME_DIR=/tmp/runtime
export GDK_BACKEND=x11 WEBKIT_DISABLE_COMPOSITING_MODE=1 WEBKIT_DISABLE_DMABUF_RENDERER=1
export LIBGL_ALWAYS_SOFTWARE=1 LP_NUM_THREADS=2 GSETTINGS_BACKEND=memory GIO_USE_VFS=local
args=()
if [[ $1 == fuse ]]; then
  # Allow FUSE mounts only in another temporary user and mount namespace.
  args=(unshare --user --map-current-user --mount --keep-caps
    setpriv "--bounding-set=-all,+sys_admin" "--inh-caps=-all,+sys_admin" "--ambient-caps=-all,+sys_admin")
fi
exec xvfb-run -a -s "-screen 0 1366x850x24 -nolisten tcp -noreset" \
  dbus-run-session -- "${args[@]}" python3 -I -u /test/drive.py "$1" /releases "${@:2}"
