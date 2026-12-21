# M5 A — keyboard presets and help

Read AGENTS.md, docs/ROADMAP.md, docs/DESIGN.md, docs/M5.md, the M4D handoff, crates/app/README.md and crates/keymap/README.md. Own crates/app and docs/agents/handoffs/m5a.md. Keep the keymap defaults, dependencies and schema unchanged.

Implement section A. Audit the existing Gmail preset against the documented bindings and report gaps. Add session preset switching in the mail palette, fix stale help guidance and availability, show effective bindings beyond Normal mode, and provide keyboard scrolling for help. Keep mail, composer and recovery state isolated. Preserve direct colon commands and the current behavior of Gmail colon in the reader. Include reducer and windowless tests with overrides. Update the app README.

Follow AGENTS.md for fixture-only testing, target/cx and scratch TMPDIR. Run cargo fmt --all --check, cargo clippy --workspace --all-targets -- -D warnings, cargo test -p keymap and cargo test -p app. Record scope, commands, results, risks and deviations in the handoff. End with M5A DONE.
