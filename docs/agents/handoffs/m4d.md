# M4 D mailbox views and command palette

- Both presets use their existing `gi`, `gs`, `gt`, `gd`, `ga` and `gl` bindings. The app opens Inbox, Starred, Sent, Drafts, All Mail, Spam, Trash and cached labels. Drafts retains its editor and recovery controls. The app reports unread threads in the active view and keeps mailbox context when returning from search or a reader.
- Counts, marked and visual ranges, actions and reader movement use the active result order. Refresh keeps selection by thread ID when possible, prunes marks that left the view and rejects stale row and picker actions.
- Non-Inbox views load ordered keys and unread membership in the background. The active generation owns the snapshot. Touched IDs reconcile committed changes that overlap the read, and windowed rows are fetched by ID. Inbox retains its existing label index and keyset pagination.
- ⌘K and Vim's `:` show fuzzy view, label and command suggestions. Labels use IDs to disambiguate their names. Arrow keys or Tab select a result. Fuzzy mail-changing commands require deliberate selection, repeated Enter is ignored and exact commands retain their existing behavior. The composer palette limits actions to the draft and Escape restores its previous field.
- `:view` and `:go` accept an exact mailbox name or label ID. Help lists the user's effective bindings.

## Files

- App state and dispatch in `crates/app/src/{boot,state,reduce,keys,search,compose,help,lib}.rs`.
- Palette model and UI in `crates/app/src/{palette,view}.rs`.
- Scoped Store reads in `crates/mail-core/src/store/{mod,listing}.rs`. The existing listing methods still accept label strings and now also accept typed scope values. Their implementations share SQL construction with the new scoped reads. Existing string arguments keep raw label semantics.
- Four reducer tests in `crates/app/tests/mailboxes.rs` and two scripts in `crates/app/scripts/mailbox-{vim,gmail}.json`, exercised by `crates/app/tests/headless.rs`. Both affected crate READMEs describe the feature.

## Verification

The implementer used `CARGO_TARGET_DIR="$PWD/target/cx"`, `TMPDIR="$PWD/target/tmp/m4d"` and `CARGO_NET_OFFLINE=true`.

- `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` passed.
- `RUNE_MAIL_SKIP_WEBKIT=1 cargo test -p app` passed 162 tests outside the WebKit wrapper, including four mailbox reducer tests and 26 windowless tests. The performance test was ignored. The test linker reported a compact-unwind table size warning.
- After the final virtual-row revision change, the targeted Gmail windowless test passed with the added repeated Inbox shortcut and reader tap.
- `cargo test -p mail-core --lib store::` passed 59 tests with the search benchmark ignored.
- Mailbox coverage includes both presets, empty and overlapping labels, label visibility, live selection and mark changes, unread counts, search return, direct and fuzzy commands, and composer isolation and focus.
- The full mail-core suite and windowless WebKit run are reviewer gates. The user owns the real-window check. All implementer app runs used offline fixtures. The checkout has no Git baseline for a scoped diff.

## Limits

All Mail and other non-Inbox views build one background snapshot on entry and full reload. It can scan the cache for broad views. Inbox keeps the current indexed path. Switching to a different mailbox starts at its first thread. There are no schema changes or saved searches.
