#!/bin/sh
set -eu

repo_dir=$(CDPATH='' cd -P -- "$(dirname -- "$0")/.." && pwd -P)
exe="$repo_dir/target/blood/rune-mail"
work=$(mktemp -d /tmp/rune-mail-blood-demo.XXXXXX)
trap 'rm -rf -- "$work"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
export RUNE_MAIL_OFFLINE=1 RUNE_MAIL_DB="$work/mail.db"
export RUNE_MAIL_KEYS="$work/keys.toml" RUNE_MAIL_SETTINGS="$work/settings.toml"
"$repo_dir/blood/make-fixture.sh" "$RUNE_MAIL_DB"
"$exe" --fixture "$RUNE_MAIL_DB" --fixture-writes
