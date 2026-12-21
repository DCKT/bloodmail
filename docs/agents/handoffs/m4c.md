# M4 C online search

- The app runs cached search and Gmail search independently. It sends the original query to Gmail, keeps the local order and excerpts and appends distinct Gmail-only results with a `Gmail` label. The normal reader opens imported hits. The result selection survives an unchanged cache refresh and returning from the reader.
- The core keeps only the newest request and uses the existing Gmail limiter. It reads up to four pages, considers 50 distinct IDs and fetches at most three metadata records concurrently. It returns cached IDs and a generic success or failure signal for the request generation. Gmail failures can return partial results while cached search continues.
- Remote search only imports missing metadata. The writer rechecks cache membership and rejects imports that race with a delete or an uncached label delta. It rejects malformed metadata, including cross-thread message ID collisions. Cached rows retain their current labels and queued edits. Search completion and write notifications are delivered after commit.
- The app re-reads result summaries without loading bodies. Current labels can invalidate Gmail membership for simple label queries. Full and targeted cache refreshes preserve unchanged rows. Dismissal, replacement, authentication loss and offline sync state cancel an active Gmail request. A queued completion cannot restore dismissed or stale results.

## Files

- Mail core uses `src/actor.rs`, `src/actor/search.rs`, `src/{store/mod,store/search,sync,bin/rmail}.rs` and `tests/remote_search.rs`.
- The app uses `src/{search,reduce,keys,view}.rs`, `tests/{search,headless}.rs` and `scripts/search-remote.json`. The new Rune script injects a fixture completion offline, then verifies merge, the Gmail label, reader opening and selection on return.
- Both crate READMEs describe the search behavior. The checkout has no Git baseline for a scoped diff.

## Verification

The implementer used `CARGO_TARGET_DIR="$PWD/target/cx"`, `TMPDIR="$PWD/target/tmp/m4c"` and `CARGO_NET_OFFLINE=true`.

- `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` passed.
- `cargo test -p mail-core --test remote_search --test search` passed all four fake Gmail cases and all six cached search regressions. The fake cases cover pagination, deduplication, pending label changes, a cross-thread metadata collision, cancellation and retention of partial IDs after a failed page.
- `RUNE_MAIL_SKIP_WEBKIT=1 cargo test -p app` passed 156 tests outside the WebKit wrapper, including 24 windowless tests and 10 search reducer tests. One performance test was ignored. The three new reducer tests cover partial and stale results, selection across the reader, revalidation after cache changes and transitions to signed out or offline. The test linker reported a compact-unwind table size warning.

The reviewer runs the full mail-core and windowless WebKit gates. Only the user runs the real-window check. Implementation used fixtures and the loopback fake Gmail server.

## Limits

- Gmail membership reflects the capped search response. The app revalidates supported label constraints for simple queries and relies on Gmail for matching text and advanced operators. Resubmitting refreshes Gmail membership.
- A deletion or an uncached label delta can interrupt otherwise unrelated new imports during the same search. Already cached results stay available. A metadata write that committed just before cancellation remains useful in the cache.
- An individual app search still shows up to 200 local matches before the additional Gmail hits. Gmail response bodies and request URLs stay out of app events and search logging.
