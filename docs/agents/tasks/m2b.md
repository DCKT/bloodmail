# Task: rune-mail M2 slice B (app: act on mail)

You implemented M2 slice A (mail-core write operations: `Op`, `GroupId`, `CoreHandle::apply`/`undo`, `Event::OpFailed`/`OpsPending`). Now wire it into the app. An Opus reviewer is reviewing slice A in parallel; its fixes will come to you afterwards as a separate task, so keep the slice A API as it is for now.

Read first, fully:
- docs/M2.md (slice B) and docs/DESIGN.md (keyboard model, performance budget).
- crates/app/README.md (module layout, state/reducers/effects, web reader, self-test, env vars, testing rules) and the code it describes: crates/app/src/{state.rs, reduce.rs, keys.rs, view.rs, reader.rs, surface.rs, webstate.rs, boot.rs, help.rs}, tests/{reduce.rs, headless.rs, web.rs}, scripts/.
- crates/keymap/README.md and presets (crates/keymap/presets/{vim,gmail}.toml): the actions `archive`, `trash`, `spam`, `star`, `toggle_read`, `mark_read`, `mark_unread`, `label`, `move`, `mark_thread`, `visual_select`, `undo` already exist and are bound (vim: `a`, `dd`, `s`, `t`, `u`, `V`/`v` + `[visual.list]`; gmail: `e`, `#`, `s`, `I`, `U`, `l`, `z`, `x` for mark_thread). Today the app answers them with "not available yet (M2)".

What to build (crates/app):
1. Actions on the selected thread (list) or the open thread (reader), with vim counts (`3a` = the selected thread and the next 2) and on a selection: `archive`, `trash`, `spam`, `star` (toggles: unstar if starred), `toggle_read`, `mark_read`, `mark_unread`, `label` (label picker, add), `move` (label picker, add + archive). Each user action = one `CoreHandle::apply(ops)` call = one undo group. Ignore key repeat for destructive actions (archive, trash, spam, move), as the app already does for others.
2. Spam: slice A has no spam op. Add `Op::Spam`/`Op::NotSpam` to mail-core (threads.modify add SPAM remove INBOX / the reverse), following the existing op pattern, with tests in crates/mail-core/tests/ops.rs. This is the only mail-core change allowed in this task.
3. Visual selection: vim `V`/`v` enters keymap Mode::Visual in the list; `j`/`k`/counts/`gg`/`G` extend the range from the anchor; an action applies to the range and returns to Normal; Esc cancels. Gmail `x` (mark_thread) toggles a thread in a marked set; actions apply to the marked set when it is non-empty. Selected/marked rows are visibly highlighted. Selection is by thread id (stable across ThreadsChanged).
4. After archive/trash/spam/move in the reader, open the next thread (auto-advance; the web reader's prefetch makes it instant); if none, go back to the list.
5. Undo: a toast in the status area for the last group ("Archived 3 · u to undo"; key per preset: vim `u`, gmail `z`), shown ~8 s; `undo` calls `CoreHandle::undo(last group)`; on `OpFailed` for that group show a notice ("Could not archive: <reason>"), drop the toast, and the thread reappears through the normal re-read. `OpsPending(n)` shows "n pending" in the status line when n > 0.
6. Label picker: a small overlay listing the account's labels (user labels; system ones that make sense: STARRED, IMPORTANT), fuzzy-filtered as you type (Insert mode while open; the mode follows focus as the app already does for the `:` command line), Enter applies, Esc cancels. Labels come from the read-only store.
7. Offline/no-core mode (RUNE_MAIL_OFFLINE=1, used by headless tests): there is no Core, so actions show "actions unavailable offline" and change nothing; visual selection and the picker still work for testing.

Tests:
- Reducer tests (tests/reduce.rs or a new tests/act.rs): each action builds the right ops for list, reader, counts, visual range, gmail marked set; toggles pick the right op from current state; auto-advance; toast + undo group; OpFailed handling; OpsPending in the status line; key repeat ignored for destructive actions. For anything that needs a real Core, follow the existing pattern: a Core with a Gmail client pointed at a refused port (127.0.0.1:1) and a fixture store in a temp dir: the optimistic local change must be visible immediately even though sending fails/retries.
- Headless Rune scripts (crates/app/scripts + tests/headless.rs): visual range highlight and Esc, gmail `x` marking, label picker filter/Enter/Esc, the "unavailable offline" notice, the toast rendering (if you can trigger it offline, otherwise reducer-only).
- Keep the WebKit self-test and all existing tests green.

Rules
- Edit only crates/app and crates/mail-core (spam op only, additive). Do not edit crates/html, crates/keymap (presets already have the bindings; if one is missing, say so in the handoff), crates/spike-html, docs/, root files.
- Build and test ONLY with `CARGO_TARGET_DIR=/Users/thomasdeconinck/Projects/perso/rune-mail/target/oc` (absolute path; run cargo from the project root). Never build into the default ./target: the user may be running ./target/release/rune-mail right now.
- NEVER touch the user's real data: never open ~/Library/Application Support/rune-mail, no Keychain, no real network. Run the app only headless (Rune's `--script`/`--tree`/`--snap` CLI, see crates/app/README.md) with `RUNE_MAIL_DB` pointing at a fixture you generate under the scratch folder (make-fixture, debug build or `--features tooling`), `RUNE_MAIL_OFFLINE=1` and a scratch `RUNE_MAIL_KEYS` file. Never launch the interactive window, never open a visible window, never activate the app, never touch the general pasteboard.
- No git commands that change anything. No cargo install, no global config changes.
- Temp files only under target/tmp/m2b/. Kill anything you start by PID; nothing left running at the end.
- Comments only where the why is non-obvious. Keep the reducers pure (effects out, no Rune/WebKit in state).

Done when
- Everything above is implemented and tested.
- `cargo fmt --all`, `CARGO_TARGET_DIR=/Users/thomasdeconinck/Projects/perso/rune-mail/target/oc cargo clippy --workspace --all-targets -- -D warnings`, `CARGO_TARGET_DIR=/Users/thomasdeconinck/Projects/perso/rune-mail/target/oc cargo test -p app` and `... cargo test -p mail-core` are all green (the app test suite includes the windowless WebKit self-test; it needs no window).
- crates/app/README.md documents the actions, visual mode, toast/undo, label picker.

Handoff: write a concise report to docs/agents/handoffs/m2b.md: what you built per item, files changed, the test list and counts, the exact commands and results, deviations and risks. Then print "M2B DONE" as your last line.
