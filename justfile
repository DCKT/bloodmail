set shell := ["bash", "-euo", "pipefail", "-c"]

root := justfile_directory()
export CARGO_TARGET_DIR := env("CARGO_TARGET_DIR", root / "target/cx")
export TMPDIR := root / "target/tmp/just"

# List available commands
default:
    @just --list

# Build the production release
build: _prepare
    cargo build --locked --release -p app --bin rune-mail

# Clean development builds and keep release artifacts
clean: _prepare
    cargo clean --profile dev

# Build and open Bloodmail with your Gmail configuration (user only)
run: _build-blood
    "./target/blood/Bloodmail.app/Contents/MacOS/bloodmail" --live

# Open the Rust app with your Gmail configuration (user only)
rust: _prepare
    packaging/macos/package.sh --for-run
    "$CARGO_TARGET_DIR/run/rune-mail.app/Contents/MacOS/rune-mail"

# Open a visible offline demo with synthetic mail (user only)
demo: (_fixture "demo")

# Build and open Bloodmail with synthetic mail (user only)
blood: _build-blood
    RUNE_MAIL_OFFLINE=1 "./target/blood/Bloodmail.app/Contents/MacOS/bloodmail" --demo

# Verify the offline app in a windowless fixture
smoke: (_fixture "smoke")

# Run workspace tests against fixtures
test: _prepare
    #!/bin/bash
    set -euo pipefail
    fixture=$(mktemp -d "$TMPDIR/test.XXXXXX")
    trap 'rm -rf "$fixture"' EXIT
    unset RUNE_MAIL_SETTINGS
    export RUNE_MAIL_DB="$fixture/mail.db" RUNE_MAIL_OFFLINE=1 RUNE_MAIL_KEYS="$fixture/keys.toml"
    cargo test --locked --workspace

# Check formatting and lint the workspace
check: _prepare
    cargo fmt --all --check
    cargo clippy --locked --workspace --all-targets -- -D warnings

# Build and ad-hoc sign a local macOS app bundle
package: _prepare
    packaging/macos/package.sh

# Run the Gmail CLI with your configured mailbox (user only)
[positional-arguments]
rmail *args: _prepare
    cargo run --locked --release -p mail-core --bin rmail -- "$@"

[private]
_build-blood:
    mkdir -p "$TMPDIR"
    ./blood/build-app.sh

[private]
_prepare:
    #!/bin/bash
    set -euo pipefail
    repo=$(pwd -P)
    case "$CARGO_TARGET_DIR" in
      "$repo/target/cx"|"$repo/target/oc") ;;
      *) echo "Use an absolute CARGO_TARGET_DIR ending in this checkout's target/cx or target/oc" >&2; exit 1 ;;
    esac
    for path in "$repo/target" "$CARGO_TARGET_DIR" "$CARGO_TARGET_DIR/debug" "$CARGO_TARGET_DIR/release" "$repo/target/tmp" "$TMPDIR"; do
        if [[ -L "$path" ]]; then
            echo "Refusing a symlinked build or scratch directory: $path" >&2
            exit 1
        fi
    done
    mkdir -p "$CARGO_TARGET_DIR" "$TMPDIR"

[positional-arguments]
[private]
_fixture mode: _prepare
    #!/bin/bash
    set -euo pipefail
    fixture=$(mktemp -d "$TMPDIR/fixture.XXXXXX")
    trap 'rm -rf "$fixture"' EXIT
    unset RUNE_MAIL_SETTINGS
    export RUNE_MAIL_DB="$fixture/mail.db" RUNE_MAIL_OFFLINE=1 RUNE_MAIL_KEYS="$fixture/keys.toml"
    cargo build --locked -p app --bin rune-mail --bin make-fixture
    "$CARGO_TARGET_DIR/debug/make-fixture" "$RUNE_MAIL_DB" --threads 12
    if [[ "$1" == smoke ]]; then
        /usr/bin/grep -aFq 'rune-first-pixels' "$CARGO_TARGET_DIR/debug/rune-mail" || {
            echo "Windowless tooling is unavailable in this build" >&2
            exit 1
        }
        "$CARGO_TARGET_DIR/debug/rune-mail" --tree "$fixture/tree.json" --size 1180x720
        /usr/bin/grep -Fq 'Welcome to rune-mail' "$fixture/tree.json"
        echo "Windowless fixture smoke passed."
    elif [[ "$1" == demo ]]; then
        "$CARGO_TARGET_DIR/debug/rune-mail"
    else
        exit 2
    fi
