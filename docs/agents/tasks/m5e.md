# M5 E — macOS bundle

Read AGENTS.md, docs/ROADMAP.md, docs/DESIGN.md, docs/M5.md, the preceding handoff and crate READMEs. Implement section E. Own local packaging scripts, original icon source and packaging documentation. Keep packaging separate from app runtime and the database. Write docs/agents/handoffs/m5e.md.

Use absolute CARGO_TARGET_DIR and scratch TMPDIR per AGENTS.md, offline fixtures and no real data, Keychain or visible windows. Run formatting and workspace Clippy with warnings denied. Build and verify a local release bundle. Check plist keys, icon sizes, Mach-O, signature and runtime dependencies. Do not install, launch, register login items or use external signing credentials. Report files, commands, results, risks and deviations in the handoff. End with M5E DONE.
