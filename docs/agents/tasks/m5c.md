# M5 C — Settings

Read AGENTS.md, docs/ROADMAP.md, docs/DESIGN.md, docs/M5.md, the preceding handoff and crate READMEs. Implement section C. Own crates/app, the app entry in Cargo.lock if needed and the app README. Reuse existing workspace dependencies and mail-core APIs. Write docs/agents/handoffs/m5c.md.

Use absolute CARGO_TARGET_DIR and scratch TMPDIR per AGENTS.md, offline fixtures and no real data, Keychain or visible windows. Run formatting and workspace Clippy with warnings denied. Run keymap and app tests, including windowless settings coverage. Verify sync window and send-delay wiring without a real account. Report files, commands, results, risks and deviations in the handoff. End with M5C DONE.
