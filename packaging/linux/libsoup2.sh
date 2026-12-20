#!/usr/bin/env bash
# WebKitGTK 4.1 uses libsoup 3, and libsoup aborts a process that loads both
# libsoup 2 and 3 ("libsoup3 symbols detected"). On Ubuntu 22.04 (GStreamer
# 1.20) two GStreamer plugins can bring libsoup 2.4:
# - webrtc (webrtcbin; and nice where installed) links it through libnice ->
#   GUPnP-IGD -> GUPnP -> GSSDP, which ldd shows;
# - soup (souphttpsrc, libgstsoup.so) loads libsoup at run time with dlopen,
#   which ldd does not show (ext/soup/gstsouploader.c): libsoup 3 or 2,
#   whichever the process has loaded, else libsoup 3, else libsoup 2. In
#   WebKit's processes libsoup 3 is always loaded, so it would take 3; it
#   can still pick libsoup 2 in a process without either (the plugin
#   scanner), and WebKit never uses it (it streams through its own source
#   element), so it is left out by name.
# Linux has no calls, so none of them is needed.
#
#   packaging/linux/libsoup2.sh plugins-dir <out dir>
#       Copies the build machine's GStreamer plugins into <out dir>, leaving
#       out the soup plugin by name and every plugin whose libraries (ldd,
#       so dependencies of dependencies too) include libsoup-2.4, GUPnP,
#       GUPnP-IGD, GSSDP or libnice; prints each one left out and why (also
#       written to <out dir>.left-out.txt), and prints the path for
#       GSTREAMER_PLUGINS_DIR (read by linuxdeploy's GStreamer plugin, which
#       Tauri runs for bundleMediaFramework). On Ubuntu 22.04 with base,
#       good, bad and libav (CI): libgstwebrtc.so by the ldd walk and
#       libgstsoup.so by name; libgstnice.so too where gstreamer1.0-nice is
#       installed.
#   packaging/linux/libsoup2.sh check <AppImage root>
#       Fails when any file in the unpacked AppImage is libsoup-2.4, GUPnP,
#       GUPnP-IGD, GSSDP or the soup plugin, or links one of them.
#   packaging/linux/libsoup2.sh strip <AppImage>
#       The fallback when linuxdeploy brought them in anyway: unpacks the
#       AppImage, deletes those libraries and every file that links a deleted
#       one (repeated until nothing changes), and packs it again with the
#       same runtime and compression (needs squashfs-tools). Run `check`
#       afterwards.
set -euo pipefail

# Files that must not be in the AppImage (file names and sonames): the
# libsoup 2 libraries, and the soup plugin, which can load libsoup 2 itself.
BANNED='libsoup-2\.4\.so|libgupnp-1\.2\.so|libgupnp-igd-1\.0\.so|libgssdp-1\.2\.so|libgstsoup\.so'

needed() { # <ELF file>: its NEEDED sonames, one per line
  readelf -d "$1" 2>/dev/null | sed -n 's/.*(NEEDED).*\[\(.*\)\]$/\1/p'
}
is_elf() { # <file>
  [ "$(head -c 4 "$1" 2>/dev/null | od -An -c | tr -d ' ')" = '177ELF' ]
}

case "${1:-}" in
  plugins-dir)
    out="$2"
    src="$(pkg-config --variable=pluginsdir gstreamer-1.0 2>/dev/null || true)"
    [ -d "$src" ] || src="/usr/lib/$(uname -m)-linux-gnu/gstreamer-1.0"
    [ -d "$src" ] || { echo "[packaging] error: no GStreamer plugin folder ($src)" >&2; exit 1; }
    rm -rf "$out"
    mkdir -p "$out"
    # The list of plugins left out, and the libraries each reaches, also
    # written beside <out dir> for the build's records.
    list="$out.left-out.txt"
    : > "$list"
    for f in "$src"/*; do
      [ -f "$f" ] || continue
      if [ "$(basename "$f")" = libgstsoup.so ]; then
        echo "libgstsoup.so (loads libsoup at run time with dlopen, 2 or 3; WebKit does not use it)" >> "$list"
        continue
      fi
      reach="$( { needed "$f"; ldd "$f" 2>/dev/null | awk '{print $1}'; } \
        | grep -E "$BANNED|libnice\.so" | sort -u | tr '\n' ' ' || true)"
      if [ -n "$reach" ]; then
        printf '%s (reaches %s)\n' "$(basename "$f")" "${reach% }" >> "$list"
        continue
      fi
      cp -p "$f" "$out/"
    done
    echo "[packaging] GStreamer plugins: $(find "$out" -maxdepth 1 -type f | wc -l) bundled from $src, $(wc -l < "$list") left out:" >&2
    sed 's/^/[packaging]   left out: /' "$list" >&2
    printf '%s\n' "$out"
    ;;
  check)
    root="$2"
    bad=0
    while IFS= read -r -d '' f; do
      rel="${f#"$root"/}"
      if basename "$f" | grep -qE "^($BANNED)"; then
        echo "[packaging] bundled, and must not be: $rel" >&2
        bad=1
        continue
      fi
      is_elf "$f" || continue
      hit="$(needed "$f" | grep -E "^($BANNED)" | tr '\n' ' ' || true)"
      if [ -n "$hit" ]; then
        echo "[packaging] $rel links ${hit% }" >&2
        bad=1
      fi
    done < <(find "$root" -type f \( -name '*.so*' -o -perm -u+x \) -print0)
    [ $bad -eq 0 ] || exit 1
    ;;
  strip)
    app="$(cd "$(dirname "$2")" && pwd)/$(basename "$2")"
    command -v mksquashfs >/dev/null 2>&1 && command -v unsquashfs >/dev/null 2>&1 \
      || { echo "[packaging] error: the fallback needs squashfs-tools (mksquashfs, unsquashfs)" >&2; exit 1; }
    offset="$("$app" --appimage-offset)"
    comp="$(unsquashfs -s -o "$offset" "$app" 2>/dev/null | sed -n 's/^Compression //p' | head -n 1)"
    [ -n "$comp" ] || { echo "[packaging] error: could not read the AppImage's squashfs" >&2; exit 1; }
    tmp="$(mktemp -d "${TMPDIR:-/tmp}/appimage-strip.XXXXXX")"
    (cd "$tmp" && "$app" --appimage-extract >/dev/null)
    root="$tmp/squashfs-root"
    gone=""
    while IFS= read -r -d '' f; do
      echo "[packaging] fallback: deleting $(basename "$f")" >&2
      gone="$gone $(basename "$f")"
      rm -f "$f"
    done < <(find "$root" \( -type f -o -type l \) -print0 | while IFS= read -r -d '' p; do
      basename "$p" | grep -qE "^($BANNED)" && printf '%s\0' "$p"
    done)
    # Everything that links a deleted file goes too, until nothing changes.
    changed=1
    while [ $changed -eq 1 ]; do
      changed=0
      while IFS= read -r -d '' f; do
        is_elf "$f" || continue
        for lib in $(needed "$f"); do
          case " $gone " in
            *" $lib "*)
              echo "[packaging] fallback: deleting ${f#"$root"/} (links $lib)" >&2
              gone="$gone $(basename "$f")"
              rm -f "$f"
              changed=1
              break
              ;;
          esac
        done
      done < <(find "$root" -type f \( -name '*.so*' -o -perm -u+x \) -print0)
    done
    mksquashfs "$root" "$tmp/fs.sqfs" -root-owned -noappend -comp "$comp" -quiet
    head -c "$offset" "$app" > "$tmp/new.AppImage"
    cat "$tmp/fs.sqfs" >> "$tmp/new.AppImage"
    chmod 755 "$tmp/new.AppImage"
    mv "$tmp/new.AppImage" "$app"
    rm -rf "$tmp"
    echo "[packaging] fallback: packed $(basename "$app") again ($comp) without:$gone" >&2
    ;;
  *)
    echo "usage: libsoup2.sh plugins-dir <out dir> | check <AppImage root> | strip <AppImage>" >&2
    exit 2
    ;;
esac
