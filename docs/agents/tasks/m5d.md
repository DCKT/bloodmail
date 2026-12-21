# M5 D — Performance

Read AGENTS.md, docs/ROADMAP.md, docs/DESIGN.md, docs/M5.md, the preceding handoff and crate READMEs. Implement section D. Own crates/app, local measurement scripts and the app README. Coordinate the release build directory with the reviewer to conserve disk space. Write docs/agents/handoffs/m5d.md.

Use absolute CARGO_TARGET_DIR and scratch TMPDIR per AGENTS.md, offline fixtures and no real data, Keychain or visible windows. Run formatting and workspace Clippy with warnings denied. Run app tests, measure a release build and document the fixture size, methods, before/after numbers and limitations. Report files, commands, results, risks and deviations in the handoff. End with M5D DONE.
