#!/usr/bin/env bash
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
consumer=$(cd "${1:?usage: scripts/check-consumer.sh <path to a consumer repository> [cargo check args]}" && pwd)
shift
copy=$(mktemp -d)
trap 'rm -rf "$copy"' EXIT

(cd "$consumer" && git ls-files --cached --others --exclude-standard | while IFS= read -r file; do
  if [ -f "$file" ]; then printf '%s\n' "$file"; fi
done | tar -cf - -T -) | tar -xf - -C "$copy"

patches=()
while IFS=$'\t' read -r name version manifest; do
  find "$copy" -name Cargo.toml -exec env NAME="$name" VERSION="$version" \
    perl -pi -e 's/^(\Q$ENV{NAME}\E\s*=[^"]*")\d[^"]*"/$1$ENV{VERSION}"/' {} +
  patches+=(--config "patch.crates-io.$name.path=\"$(dirname "$manifest")\"")
done < <(cargo metadata --manifest-path "$root/Cargo.toml" --no-deps --format-version 1 |
  jq -r '.packages[] | select(.publish == null) | [.name, .version, .manifest_path] | @tsv')

cd "$copy"
cargo check --workspace --all-targets "${patches[@]}" "$@"
