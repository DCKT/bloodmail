#!/bin/sh
set -eu

repo_dir=$(CDPATH='' cd -P -- "$(dirname -- "$0")/.." && pwd -P)
version=0.0.25
installer_sha256=274a4dcb8b763c0f565110f77aa764f26b1d46dd071cbed569ecf195ede8adb3

mkdir -p "$repo_dir/target/tmp"
scratch=$(mktemp -d "$repo_dir/target/tmp/blood-setup.XXXXXX")
trap 'rm -rf -- "$scratch"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

curl -q -fsSL --proto '=https' --max-time 60 \
    "https://raw.githubusercontent.com/anomalyco/blood/v$version/tools/install/install.sh" \
    -o "$scratch/install.sh"
printf '%s  %s\n' "$installer_sha256" "$scratch/install.sh" | shasum -a 256 -c -

TMPDIR="$scratch" sh "$scratch/install.sh" --repo anomalyco/blood --version "$version" \
    --root "$repo_dir/target/blood" --no-default
