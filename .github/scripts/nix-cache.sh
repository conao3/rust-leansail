#!/usr/bin/env bash
# Keep the store paths that this repository builds from source in a directory.
#   nix-cache.sh save DIR INSTALLABLE...  build INSTALLABLE... and export the paths built here
#   nix-cache.sh restore DIR              substitute what those paths refer to and import them
set -euo pipefail
mode=$1
dir=$2
shift 2

case $mode in
save)
  mkdir -p "$dir"
  mapfile -t outputs < <(nix build --no-link --print-out-paths "$@")
  # A path is "ultimate" when this machine built it instead of substituting it.
  nix path-info --recursive --json --json-format 1 "${outputs[@]}" |
    jq -r 'to_entries[] | select(.value.ultimate) | .key' | sort >"$dir/built"
  xargs nix-store --query --references <"$dir/built" | sort -u |
    comm -23 - "$dir/built" >"$dir/references"
  xargs nix-store --export <"$dir/built" | zstd -T0 -q -f -o "$dir/built.nar.zst"
  du -h "$dir/built.nar.zst"
  ;;
restore)
  xargs nix-store --realise <"$dir/references" >/dev/null
  zstd -dc "$dir/built.nar.zst" | nix-store --import
  ;;
*)
  echo "usage: nix-cache.sh save DIR INSTALLABLE... | restore DIR" >&2
  exit 2
  ;;
esac
