# M4 B — local search UI

Start after A review. Read AGENTS.md, docs/ROADMAP.md, docs/DESIGN.md, docs/M4.md, the A handoff and the app, keymap and mail-core READMEs. Own crates/app and docs/agents/handoffs/m4b.md.

Implement section B with the existing search action and Store::search on a background read-only connection. Keep the query and list selection across reader visits. Distinguish cancellation, empty results and errors. A stale completion must never replace a newer search or reopen a dismissed view. Avoid blocking the UI, including on repeated input. Search actions and counted selections must only target result IDs. Preserve the reader, composer, list and draft shortcuts.

Use temporary fixtures for both presets. Test returning from the reader, latest query winning, Escape, commands, empty results, action targeting and offline use. Include reducer and Rune script coverage. Update the app README. Run workspace formatting, Clippy with warnings denied and app tests per AGENTS.md. Report files, commands, counts and limitations. End with M4B DONE.
