#!/bin/sh
set -eu

if [ "$#" -gt 1 ]; then
    printf 'Usage: %s [BLOOD_GUI]\n' "$0" >&2
    exit 2
fi
repo_dir=$(CDPATH='' cd -P -- "$(dirname -- "$0")/.." && pwd -P)
exe=${1:-"$repo_dir/target/blood/rune-mail"}
work=$(mktemp -d /tmp/rune-mail-blood-navigation.XXXXXX)
trap 'rm -rf -- "$work"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
export RUNE_MAIL_OFFLINE=1 RUNE_MAIL_KEYS="$work/keys.toml"
export RUNE_MAIL_SETTINGS="$work/settings.toml"

for size in 511 100000; do
    export RUNE_MAIL_DB="$work/$size.db"
    "$repo_dir/blood/make-fixture.sh" "$RUNE_MAIL_DB" "$size"
    printf '\n%s synthetic threads\nScenario\tSamples\tMedian ns\tP95 ns\tMax ns\tPatched keys\n' "$size"
    "$exe" --bench-navigation "$RUNE_MAIL_DB"
done
