# Shared by the builder and packaging. A stamp detects changes to local build
# outputs. It does not replace source, release or signature verification.
engine_stamp() { # <dir> <exe suffix> <commit> <version> <universal>
  local name file hash
  printf 'commit=%s\nversion=%s\n' "$3" "$4"
  if [ "$5" = 1 ]; then printf 'archs=arm64 x86_64\n'; fi
  for name in "c6529$2" "client-signer$2"; do
    file="$1/$name"
    [ -f "$file" ] && [ -x "$file" ] && [ ! -L "$file" ] || return 1
    if command -v sha256sum >/dev/null 2>&1; then
      hash="$(sha256sum -b < "$file")" || return 1
    else
      hash="$(shasum -a 256 -b < "$file")" || return 1
    fi
    hash="${hash%% *}"
    [[ "$hash" =~ ^[0-9a-f]{64}$ ]] || return 1
    printf 'sha256.%s=%s\n' "$name" "$hash"
  done
}

engine_stamp_matches() { # <dir> <exe suffix> <commit> <version> <require universal>
  local stamp="$1/ENGINE.built" universal="$5" expected
  [ -f "$stamp" ] && [ ! -L "$stamp" ] || return 1
  # A universal build can also supply a native package on either Mac.
  if grep -Fqx 'archs=arm64 x86_64' "$stamp"; then universal=1; fi
  expected="$(engine_stamp "$1" "$2" "$3" "$4" "$universal")" || return 1
  printf '%s\n' "$expected" | cmp -s "$stamp" -
}
