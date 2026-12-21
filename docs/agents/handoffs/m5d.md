# M5 D release performance

The inbox uses stable virtual slot keys. Changing a SQLite page no longer makes Rune recompute all 100,000 retained keys. Each rendered row keeps its thread ID and actions use that ID. Selection reveal addresses the slot for the current thread. A cache update reconciles the scroll position against an unchanged visible row and reveals a moved selection if it was previously visible. Folder and search results retain their existing keyed virtual lists.

## Measurements

Apple silicon, local synthetic fixture with 100,000 inbox threads plus 2,000 sent threads, approximately 665 MiB. The same cloned database was used for both release binaries. The harness took five independent offscreen launches per density and captured one scripted Rune CPU trace per density and binary.

| Measurement | Comfortable before → after | Compact before → after |
|---|---:|---:|
| First GPU-readable pixels, median | 36.40 → 35.93 ms | 34.42 → 31.42 ms |
| App state initialization, median | 7.77 → 7.04 ms | 7.05 → 6.59 ms |
| Ordinary motion, frame CPU p95 | 2.41 → 2.35 ms | 2.19 → 2.04 ms |
| Bottom jump, maximum frame CPU | 29.07 → 11.63 ms | 16.74 → 8.72 ms |
| Counted jump, maximum frame CPU | 44.52 → 13.20 ms | 19.56 → 8.39 ms |
| Scripted peak resident size | 83.7 → 78.3 MiB | 79.8 → 76.3 MiB |

Startup values use the Rune headless clock through offscreen readback and exclude some process-launch overhead. A cold baseline launch took 412 ms including 373 ms for state initialization. A run during overlapping build and test jobs produced a far-jump outlier above 400 ms. A later harness verification during app tests measured comfortable jump maxima of 22.76 and 28.92 ms. Physical key-to-pixel timing and guaranteed cold-start and far-jump bounds remain unverified.

A separate reducer-only baseline measured first G at 3.07 ms and a warm repeat at 2.25 ms. A warm counted 20,000-row jump took 0.51 ms. The remainder of the measured slow frames came from frame processing outside that reducer timer. Full reload with a synchronous unread recount took 43.47 ms in the reducer benchmark.

## Files and verification

- `crates/app/src/{keys,reduce,state,view}.rs` shares the inbox slot and anchor logic.
- `crates/app/tests/reduce.rs` tests insertion, a moved visible selection, and a selection scrolled away from before its rank changes.
- `crates/app/scripts/performance.json` and `crates/app/tools/measure.py` reproduce the two-density benchmark and assert the selected thread is visible after each motion. The app README includes commands.
- Formatting, workspace Clippy, release builds and the targeted anchor test passed with `CARGO_TARGET_DIR="$PWD/target/cx"` and scratch directories under `target/tmp/m5d`. `RUNE_MAIL_SKIP_WEBKIT=1 cargo test -p app` passed 178 tests outside the WebKit wrapper, including 31 windowless cases and 33 reducer tests. The performance test was ignored in this run and passed separately in the release baseline. The reviewer owns real windowless WebKit verification.
