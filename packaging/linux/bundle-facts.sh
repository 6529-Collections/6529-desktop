#!/usr/bin/env bash
# Writes what an AppImage was assembled from on this machine and is not
# pinned by this repository: the WebKitGTK, GTK and GStreamer packages
# linuxdeploy copies into it, and the SHA-256 of the AppImage tools the Tauri
# CLI downloaded (linuxdeploy, its plugins, AppRun) into its cache.
#
#   packaging/linux/bundle-facts.sh <out file> [<GStreamer plugins left out>]
#
# The optional second file is libsoup2.sh plugins-dir's list of plugins kept
# out of the AppImage and the libraries each reaches; it is copied in.
#
# The tools come from moving URLs and are not verified by the Tauri CLI;
# comparing these records between builds shows when they change.
set -euo pipefail
out="$1"
left_out="${2:-}"
{
  echo "# packages (dpkg-query)"
  if command -v dpkg-query >/dev/null 2>&1; then
    for p in libwebkit2gtk-4.1-0 libjavascriptcoregtk-4.1-0 libgtk-3-0 libsoup-3.0-0 \
      libgstreamer1.0-0 gstreamer1.0-plugins-base gstreamer1.0-plugins-good \
      gstreamer1.0-plugins-bad gstreamer1.0-libav; do
      dpkg-query -W -f '${Package} ${Version}\n' "$p" 2>/dev/null || echo "$p (not installed)"
    done
  else
    echo "(no dpkg-query on this machine)"
  fi
  echo "# AppImage tools (Tauri CLI cache)"
  cache="${XDG_CACHE_HOME:-$HOME/.cache}/tauri"
  if [ -d "$cache" ]; then
    find "$cache" -maxdepth 1 -type f -print0 | sort -z | xargs -0 -r sha256sum | sed "s#  $cache/#  #"
  else
    echo "(no $cache)"
  fi
  if [ -n "$left_out" ]; then
    echo "# GStreamer plugins left out (libsoup 2, GUPnP, GSSDP, libnice)"
    if [ -s "$left_out" ]; then cat "$left_out"; else echo "(none)"; fi
  fi
} > "$out"
