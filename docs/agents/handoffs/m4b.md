# M4 B local search UI

- `/` opens the cached-search field from the list or reader. Field focus drives Insert mode. Enter submits, Escape cancels the prompt, and Vim `:search <query>` uses the same path. Loading, no local results, local results and error have distinct states. The results list labels the first 200 when it reaches the cap.
- One worker uses a separate read-only SQLite connection and keeps at most one waiting request. Search generations reject late results after resubmission or dismissal. Metadata and body arrivals coalesce into one follow-up when a search is running. Worker startup failures and query errors remain visible, and errors clear stale action targets.
- Search keeps its own selected thread and marked set. Result order drives counts, visual ranges, label or move, reader stepping and prefetch. A refresh preserves the selected ID where possible. If a picker target or the open thread disappears from results, further actions cannot target it. Replying from a result uses the result thread.
- An opened hit uses the normal reader. The preset's back key returns to the selected result and query. Escape from the result list restores the original inbox selection or reader. The inbox continues receiving updates in the background.

## Files

- `crates/app/src/{search,boot,lib}.rs` wires the worker into startup, effects and shutdown.
- `crates/app/src/{state,reduce,keys,view,webstate,compose,help}.rs` integrates search with key dispatch, rendering, list and reader navigation, triage, prefetch and reply.
- `crates/app/tests/search.rs` adds reducer coverage. `crates/app/tests/headless.rs` runs `crates/app/scripts/search-{vim,gmail}.json` against temporary fixtures offline. `crates/app/README.md` documents the behavior.

## Verification

Checks used `CARGO_TARGET_DIR="$PWD/target/cx"` and `TMPDIR="$PWD/target/tmp/m4b"`.

- `cargo fmt --all --check` passed.
- `CARGO_NET_OFFLINE=true cargo clippy --workspace --all-targets -- -D warnings` passed.
- `RUNE_MAIL_SKIP_WEBKIT=1 cargo test -p app` recorded 152 passing tests outside the WebKit wrapper, zero failures and one ignored performance test in `target/tmp/m4b/app.log`. The WebKit wrapper returned early. The test linker reported a compact-unwind table size warning.

The seven search reducer tests cover latest-query wins, dismissal, refresh and errors, selection and reader restoration, command syntax, counted and picker targets, and offline reply from a non-inbox hit. The 23 windowless tests include both new scripts. Vim checks input focus, Escape and reader restoration. Gmail checks empty results, opening a non-inbox hit and retaining the query on return.

## Limits

Search uses the M4 A local operator semantics and displays at most 200 matching threads. An executing SQL query may finish before the newest pending request starts. The queue holds only the latest pending request, and the reducer discards stale completions. The [reviewer verified](../../M4.md#slice-b-review-2026-12-20) the full app suite including windowless WebKit and three mail-core runs with the fake server. The user owns real-window and real-account checks. The reviewer compared the app files with a pre-implementation copy because the checkout has no Git baseline.
