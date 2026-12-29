# Working on Bloodmail

Bloodmail is a keyboard-first Gmail client for macOS. The active implementation lives in `blood/` and uses Blood, AppKit, WebKit and SQLite. The original Rust implementation in `crates/` is the reference for compatibility.

## Start here

1. Read the [Bloodmail guide](blood/README.md) for build requirements, offline verification and user workflows.
2. Check the [roadmap](docs/ROADMAP.md) and [Bloodmail handoff](docs/agents/handoffs/blood.md) for release checks, coverage and open work.
3. For historical context, see the [Rust design](docs/DESIGN.md), the numbered milestones and the [Rust workspace](crates/). The [task files](docs/agents/tasks/) describe the original Rust work.

## Layout

| Path | Responsibility |
|---|---|
| `blood/native/` | App state, keyboard dispatch, AppKit views, WebKit reader and native services |
| `blood/mail/` | SQLite store, migrations, Gmail authorization and sync, drafts, outbox and MIME |
| `blood/cli/` | `bloodmail-cli` commands and the GUI’s background worker |
| `blood/keymap/`, `blood/compose/`, `blood/html/` | Presets and overrides, composition and attachments, HTML sanitization and rendering |
| `blood/fixtures/`, `blood/verify-app.sh`, `blood/verify-fixture.py` | Synthetic mailbox, offline CLI and windowless UI checks |

Keep the keypress path local and network work in the background. Measure release builds against the [performance targets](docs/DESIGN.md#performance-budget). Distinguish offscreen navigation timings from physical key-to-frame latency.

## Hard rules

- Never touch the user's real mailbox under `~/Library/Application Support/rune-mail/`, the Keychain or the real Gmail account. The user runs live checks. Use disposable fixtures with `RUNE_MAIL_OFFLINE=1` and temporary paths for `RUNE_MAIL_DB`, `RUNE_MAIL_KEYS` and `RUNE_MAIL_SETTINGS`. Keep `--live`, account commands and interactive demos for the user.
- No visible windows, no bringing windows to the front, no synthetic input events, no general clipboard (tests use a private `NSPasteboard`).
- No git commands that change anything (commit, add, stash, checkout, reset) unless the user asks. No global installs or config changes. Network only for crates.io / reading docs.
- Schema migrations are append-only. Preserve shipped SQL in `blood/mail/migrations.blood` and the Rust store and its pinned `src/schema_vN.snapshot` files. The user’s database may already be at any shipped version.
- Stop only processes you started, by PID. Leave nothing running.
- Treat the user's mail content and addresses as private. Report counts only.

## Bloodmail verification

Use the pinned compiler under `target/blood/toolchains/`. The user can install it locally with `./blood/setup.sh`. With the compiler installed, run `./blood/build-app.sh --verify` from the repository root. This runs native tests, compiler checks, lint, packaging and offline verification. Use `./blood/verify-app.sh` to check an existing bundle. The `just blood` recipe opens a visible demo. The user runs `just run` for live Bloodmail and `just rust` for the live Rust app.

Bloodmail still uses these repository files. Preserve them or update their consumers when relocating the Rust workspace.

- Packaging reads `LICENSE`, `logo.png`, `packaging/macos/Info.plist` and `packaging/macos/icon.swift`.
- Verification compares the six shipped SQL migrations with `crates/mail-core/src/store/mod.rs`. The HTML tests load `crates/spike-html/fixtures/10-hostile.html`. Both `--verify` and `--archive` run these checks.

## Rust reference checks

For Rust work, use the toolchain pinned in `rust-toolchain.toml`. Always set an absolute `CARGO_TARGET_DIR` and a scratch `TMPDIR`. Keep the user's release build under `./target/release/` untouched.

```sh
export CARGO_TARGET_DIR=$PWD/target/cx      # implementer; reviewer uses $PWD/target/oc
export TMPDIR="$PWD/target/tmp/rust-check"
mkdir -p "$TMPDIR"
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p keymap
cargo test -p html
cargo test -p mail-core            # fake Gmail server on 127.0.0.1 + temp SQLite; run 3x to catch flakes
cargo test -p app                  # includes the windowless WebKit self-test (~25 s); RUNE_MAIL_SKIP_WEBKIT=1 skips it
```

- For headless UI runs, use `--script`, `--tree` and `--snap` with the `tooling` feature. Generate the fixture database with `make-fixture`. See the [Rust app guide](crates/app/README.md).
- Disk is tight on this machine (a full target dir is 8–18 GB). Use at most two target dirs (`target/cx`, `target/oc`); delete others you created.
- Codex's sandbox blocks the loopback listener the mail-core tests need. Do not work around it; say so in your handoff and leave the test runs to the reviewer (or the user allows it).

## Workflow

Follow the task’s scope and verification criteria. For a milestone slice, record changes, files, test counts, commands, results, deviations and risks in `docs/agents/handoffs/<task>.md`. End the implementer report with the requested `<TASK> DONE` marker. The reviewer checks scope, runs the relevant suites and investigates regressions with reproducing tests. Resolve blockers and major issues before updating the milestone, roadmap and affected guides. The user decides milestones and runs real-account checks.
