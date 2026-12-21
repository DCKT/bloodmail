# Task: M3 slice B (app: composer, send with undo, drafts view)

Start only after M3 slice A has been reviewed and its fixes landed (see docs/ROADMAP.md).

Read first: AGENTS.md (rules, commands), docs/M3.md slice B (the spec), docs/agents/handoffs/m3a.md (the mail-core API: `Draft`, `DraftKind`, `Mailbox`, `SendId`, `Draft::reply/reply_all/forward`, `CoreHandle::save_draft/delete_draft/send/cancel_send/set_send_delay`, `Store::list_drafts/list_outbox/draft_conflict/draft_failure`, events `DraftsChanged/SendQueued/Sent/SendFailed`), crates/mail-core/README.md, crates/app/README.md, crates/keymap/README.md ("Wiring"), and the existing app code: `crates/app/src/{state.rs, reduce.rs, keys.rs, view.rs}` (the label picker in M2 is the model for an Insert-mode overlay whose mode follows focus), `tests/act.rs`, `tests/headless.rs`.

Build:
1. Bindings from the presets: `compose`, `reply`, `reply_all`, `forward`, `send`, `save_draft`, `go_drafts` (vim `c`/`r`/`R`/`f`, gmail `c`/`r`/`a`/`f`, `⌘↩` send; `:w` save, `:wq` send in vim). Check `crates/keymap/presets/*.toml`; if a binding is missing, report it instead of editing crates/keymap.
2. Composer replacing the reader pane: To / Cc / Bcc / Subject fields and a plain-text body editor; Insert mode while a field is focused, Esc to Normal inside the composer, Tab / Shift-Tab between fields; reply and forward prefilled from the builders; quoted text below the cursor.
3. Autosave: `save_draft` debounced 500 ms while typing; closing the composer keeps the draft; discard (`dd` / `#` in the composer's Normal mode, with confirmation) deletes it.
4. Send: `send` → toast "Sending in 10 s · u to undo" (vim `u`, gmail `z`), countdown from `SendQueued.send_at`; undo calls `cancel_send` and reopens the draft; `SendFailed` shows a notice and reopens the draft; restore countdowns from `Store::list_outbox()` at startup.
5. Address completion in To/Cc/Bcc from addresses seen in the store (fuzzy, most frequent first; add a read-only store query in crates/mail-core if needed, additive only).
6. Drafts view (`gd`): list newest first, open to continue, delete; conflicts (`draft_conflict`) and failures (`draft_failure`) visible on the row.
7. Offline mode (`RUNE_MAIL_OFFLINE=1`): composing and local drafts work; send shows "sending unavailable offline".

Scope: crates/app; additive read-only queries in crates/mail-core if needed. Tests: reducer tests with a core on a refused port (as in `tests/act.rs`), headless scripts for the composer and drafts view, no real account.

Done when (with `CARGO_TARGET_DIR=$PWD/target/cx`): fmt, workspace clippy -D warnings, `cargo test -p app` and `cargo test -p mail-core` green (3× for mail-core; if your sandbox blocks loopback, say so), crates/app/README.md updated.

Handoff: docs/agents/handoffs/m3b.md (per item what was built, files, tests and counts, commands and results, deviations and risks). Last line of output: `M3B DONE`.
