# M4 A local search

- Kept the public `Store::search`, `SearchHit` and CLI signatures. `store/search.rs` parses text, quotes, leading minus and the supported Gmail-style filters into quoted FTS terms and parameterized SQLite predicates. Malformed or incomplete supported filters fail closed.
- The query uses a consistent read snapshot. Text, current labels, attachment cache and exact UTC timestamp predicates apply to one message before grouping. Results use the newest matching message per thread and its excerpt. Actual message time and sequence break ties independently of FTS key collisions. Spam and trash are excluded unless positively requested.
- Reused the existing FTS table and key order. Selective positive labels use indexed thread-label membership to find candidates and still verify the exact message label. Positive attachments do one bounded candidate scan of cached bodies. Empty candidates skip FTS entirely. Filter-only and negative-only queries use the selected message's cached preview.
- Added six read-only integration tests in `crates/mail-core/tests/search.rs`. Extended the synthetic 108,000-message `search_bench` in `src/store/mod.rs` to print warm medians and maxima for text, operators, negative-only and empty filter combinations. The crate README describes local syntax and Gmail differences.

With `target/cx`, `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` passed. `cargo test -p mail-core --lib --test search -- --skip idle_socket_does_not_block_valid_redirect` passed 86 library tests and six search regressions, with the benchmark ignored and the OAuth listener filtered. The reviewer owns fake-server runs and the final full benchmark.

In a reviewer release run on a warm 100,227-message synthetic snapshot, the 50-hit broad text and scoped searches took about 1.2–8 ms. A rare starred filter took 0.08 ms. Rare cached attachments took 42.7 ms alone and 43.4 ms combined with broad text. Empty starred took about 4 µs. No-hit attachment scans measured 57–66 ms under concurrent builds, exceeding the 50 ms target. The attachment cache has no search index in the existing schema, so proving an empty result can require scanning all cached body records. Negative-only or unusually broad queries may also need to scan a large fraction of the existing index.

No migrations, snapshot files, network paths or dependencies changed. Local phrases use FTS tokenization. Dates use UTC, and attachment results reflect downloaded metadata. The final warm benchmark numbers are recorded by the reviewer once its run completes.

## Reviewer checks

Three full mail-core runs passed 191 tests each, plus five independent fixture checks. Formatting and workspace Clippy passed. The final standalone release benchmark ran 18 queries five times each after warm-up on 108,000 synthetic messages. The maximum was 37.60 ms rounded to two decimals. [Review notes](../../M4.md#slice-a-review-2026-12-20) include the slower concurrent-build case.
