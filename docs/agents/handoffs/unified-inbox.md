# M6 Unified inbox handoff

The desktop starts in **All accounts** when multiple credentials are available.
It merges standard Gmail folders by date, labels rows by account and shows the
full address in the reader. The account picker supports switching to one
mailbox and returning to the combined view. Search spans the active scope.
New messages and Drafts use an account picker. Replies and forwards use their
source mailbox. Triage and undo carry the account alongside the Gmail ID or
local operation group.

## Files

- `crates/app/src/unified.rs`, `account.rs`, `boot.rs` and `state.rs` manage
  mailbox sessions, qualified thread IDs, background indexing and event routing.
- `reduce.rs`, `search.rs`, `compose.rs`, `keys.rs` and `settings_panel.rs` route
  commands and settings to the appropriate sync actors.
- `build.rs`, `web/mod.rs` and `webstate.rs` bind each WebKit document to its
  original mailbox and verify store ownership before reading qualified IDs.
- `view.rs`, `reader.rs`, `compose_view.rs` and `palette.rs` display mailbox identity
  and expose the account filter and sender and Drafts choices.
- The windowless `unified-accounts` scene uses fake credentials and temporary
  database files. `crates/app/tests/headless.rs` and
  `crates/app/scripts/unified-accounts.json` cover matching Gmail IDs, matching
  email local parts, default unified view, reader, search and filter transitions.

## Verification

Workspace format and Clippy passed. The sandboxed app suite passed 189 tests
with three test threads. The performance benchmark was ignored and the native
windowless WebKit self-test was skipped in this run because it needs loopback
access. The suite included all 35 headless tests, including the unified inbox
regression. The reviewer independently checked cross-account HTML, forwarding,
mark-as-read, archive, undo and multi-account navigation against fixtures.

The reviewer added six routing tests in `crates/app/src/account/unified_tests.rs`.
The final review passed 196 tests including the windowless WebKit self-test
and Reply All routing. The performance benchmark remained ignored. Workspace
formatting and Clippy passed with the new tests.

The live two-Gmail-account check is pending. No schema migration was needed.
