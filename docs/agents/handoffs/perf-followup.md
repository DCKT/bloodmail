# M5 and M11 performance follow-up

## Implementation

- `crates/app/src/view.rs` reduces Rune overscan for fixed-height rows so far jumps shape fewer off-screen rows in either density.
- `crates/app/src/reduce.rs` keeps single-account Inbox paging on the existing keyset queries with up to 128 local deadlines. It checks which hidden IDs still belong to Inbox, adjusts ranks in date and ID order, and filters bounded overlap from jumps, page extensions and refreshes. Each extension adds at most one page and retains at most five. Repeated refreshes preserve the anchor and discard excess rows. Counted and visual actions skip hidden IDs.
- `crates/app/src/snooze.rs` and `reduce.rs` remove the selected row locally after a successful sidecar update. They reconcile selection, unread counts, marks and any existing index. Sparse Snoozed views read just the named IDs. Unified Inbox and dense deadline sets retain the existing mailbox index. Scope changes re-read the sidecar and reassess the threshold.
- `crates/app/src/boot.rs` reloads the filtered initial window and starts the ordinary unread worker for sparse offline Inbox. Late unread snapshots respect current deadlines.

## Verification

- Implementer used `target/cx`, scratch paths and offline mode. App check passed during implementation. Ran `cargo fmt -p app` and `git diff --check`.
- At reviewer request, the reviewer ran tests and final lint checks in `target/oc` to conserve disk space. Reviewer reported formatting and workspace Clippy passed and all seven focused snooze tests passed. Three added tests cover tied-date jumps, repeated reloads and bounded paging, late unread snapshots, deleted or archived IDs, crossing the threshold in unified mode, switching back and waking during an index load.
- Reviewer owns full regression runs and release timings. Reviewer reported 100k synthetic first snooze, Snoozed and Inbox return passed 50 ms checkpoints, and paging worked with 128 and 377 deadlines.

## Trade-offs

The 128-entry cutoff bounds extra synchronous reads. Larger sets still need an initial background index and keep that path until the next mailbox scope reset. General sync reconciliation and wake on indexed views retain the existing index patch cost. Reduced overscan trades some off-screen preparation for less work per jump. First-frame timings vary and a cold jump can still exceed 16 ms. No schema, Gmail, keymap or dependency changes.
