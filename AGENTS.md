# Working on rune-mail (for any agent, fresh context)

rune-mail is a keyboard-first Gmail client for macOS: Rust, native UI drawn with [Rune](https://github.com/anomalyco/rune) (pinned git rev), local SQLite copy of the mailbox, HTML mail in a sandboxed WKWebView.

## Start here

1. [docs/ROADMAP.md](docs/ROADMAP.md): current status, the ordered next steps, each linked to a ready task file.
2. [docs/DESIGN.md](docs/DESIGN.md): decisions, architecture, keyboard model, performance budget.
3. The spec of the milestone you work on: `docs/M1.md`, `docs/M2.md`, `docs/M3.md` (later milestones are outlined in the roadmap).
4. The README of each crate you touch: they hold the contracts (events, wiring rules, self-test).

## Layout

| Path | What |
|---|---|
| `crates/keymap` | Modal key engine (vim and gmail presets in `presets/*.toml`, `keys.toml` overrides, `:` commands). No UI dependency |
| `crates/mail-core` | Gmail client, OAuth + Keychain, sync, SQLite store (migrations + pinned schema snapshots), write-op queue, drafts and outbox, the `rmail` CLI. Single-writer actor `Core::spawn_with`; events are re-read hints sent after commit, `Stopped` is last |
| `crates/html` | Email HTML sanitizer, CSS scrubber, link checks, thread document builder |
| `crates/app` | The Rune app (`rune-mail` binary): state/reduce/view, WebKit reader pool (`src/web/`), headless scripts in `scripts/`, fixture DB builder |
| `crates/spike-html` | M0 HTML spike, kept for its self-test |
| `docs/agents/tasks/` | Task files: what was asked of implementers (past) and ready-to-send next tasks |
| `docs/agents/handoffs/` | Implementer reports, one per task |

## Hard rules

- Never touch the user's real data: `~/Library/Application Support/rune-mail/` (the real `mail.db`), the Keychain, or the real Gmail account. Never run `rmail` or `rune-mail` against the real account. Tests use temp dirs and the local fake Gmail server (`crates/mail-core/tests/fake/`).
- Only the user runs the app on their real inbox (see [docs/M1-check.md](docs/M1-check.md)); agents use `RUNE_MAIL_DB=<temp file>` and `RUNE_MAIL_OFFLINE=1`.
- No visible windows, no bringing windows to the front, no synthetic input events, no general clipboard (tests use a private `NSPasteboard`).
- No git commands that change anything (commit, add, stash, checkout, reset) unless the user asks. No global installs or config changes. Network only for crates.io / reading docs.
- Schema migrations are append-only. Never edit an existing migration or its `src/schema_vN.snapshot`; add `vN+1` with a new pinned snapshot. The user's database may already be at any shipped version.
- Stop only processes you started, by PID. Leave nothing running.
- Treat the user's mail content and addresses as private: show counts, not content, if you must inspect anything.

## Build and test

Toolchain 1.99.1 comes from `rust-toolchain.toml` (Rune pins it). Always set an absolute `CARGO_TARGET_DIR` and a scratch `TMPDIR`; never build into `./target` itself, which holds the user's release build (`./target/release/rune-mail`).

```sh
export CARGO_TARGET_DIR=$PWD/target/cx      # implementer; reviewer uses $PWD/target/oc
export TMPDIR=$PWD/target/tmp/<task>; mkdir -p $TMPDIR
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p keymap
cargo test -p html
cargo test -p mail-core            # fake Gmail server on 127.0.0.1 + temp SQLite; run 3x to catch flakes
cargo test -p app                  # includes the windowless WebKit self-test (~25 s); RUNE_MAIL_SKIP_WEBKIT=1 skips it
```

- App env vars: `RUNE_MAIL_DB` (database path), `RUNE_MAIL_OFFLINE=1` (no network, no Keychain), `RUNE_MAIL_KEYS` (keys.toml), `RUNE_MAIL_SKIP_WEBKIT=1`.
- Headless UI runs: Rune's `--script`, `--tree`, `--snap` flags with the `tooling` feature (see `crates/app/README.md`); fixture DB via the `make-fixture` bin.
- Disk is tight on this machine (a full target dir is 8–18 GB). Use at most two target dirs (`target/cx`, `target/oc`); delete others you created.
- Codex's sandbox blocks the loopback listener the mail-core tests need. Do not work around it; say so in your handoff and leave the test runs to the reviewer (or the user allows it).

## Workflow

- Roles: one implementer (the Codex terminal tab), one reviewer (Claude, with Opus subagents for adversarial review). The user decides milestones and runs real-account checks.
- Each slice: spec in `docs/Mn.md` → task file in `docs/agents/tasks/` → implementer writes code + handoff in `docs/agents/handoffs/<task>.md`, ending its terminal output with `<TASK> DONE` → reviewer verifies (diff scope matches the task, fmt, clippy, tests 3×, real DB mtime unchanged) → Opus adversarial review with reproducing tests → fix task → repeat until no blocker or major remains.
- A task file states: what to read first, exact scope (which crates may change), rules (this file), done criteria (commands that must be green), and the handoff contents (what changed, files, tests and counts, commands and results, deviations and risks).
- After a slice converges: update its `docs/Mn.md` with review notes, the status table in `docs/ROADMAP.md`, and crate READMEs.

## Conventions

- Rust edition 2024, workspace members `crates/*`. Comments only where the why is non-obvious.
- UI never waits on the network: the app reads the local store; writes go through `CoreHandle` (optimistic local apply, queued send).
- Performance budget (DESIGN.md): key to frame < 8 ms, cold start < 200 ms, local search < 50 ms at 100k messages. Measure release builds.
