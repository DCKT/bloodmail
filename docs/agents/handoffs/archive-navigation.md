# Archive navigation after delayed inbox hints

A read notification can arrive after an archive has already committed.
The old reducer patched the read row, then read the current database count.
The archived row could remain selectable after the total had already fallen.
A second archive could then advance into that stale neighbour.

- `crates/app/src/reduce.rs` keeps incremental inbox patches when the row
  changes and the window rank account for the new total. A changed number
  of rows below the loaded window, or an end past the new total, triggers
  a fresh bounded read before repairing the selection. Full reloads use
  the same read. Indexed views and unified accounts retain their own paths.
- `crates/mail-core/src/store/listing.rs` reads the count, first-row rank
  and current page in one SQLite snapshot. The top window stays at zero.
  Other windows follow the previous first cursor and fill from above at
  the tail. The read seeks from the nearer end.
- `crates/app/tests/act.rs` commits a read and an archive before delivering
  the older hint. The original code retained the archived selection. The
  regression covers a five-thread mailbox and the first page of 250.
  Reviewer coverage in `tests/reduce.rs` exercises the tail and middle.

Verification used offline fixtures in target/tmp/archive-navigation with
target/cx. The new regression failed before the fix. Formatting, diff checks,
scoped Clippy and the app act and reduce integration tests passed (26 and
35 tests). The original intermittent reader test also passed 30 consecutive
runs. The debug linker reported its existing compact unwind warning.

Equal and opposite membership changes can leave the total unchanged. The
incremental path still relies on the corresponding notifications for those
changes and for unread and marked IDs outside the window.
