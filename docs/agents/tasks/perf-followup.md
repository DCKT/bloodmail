# M5 / M11 performance follow-up

Read AGENTS.md, ROADMAP, DESIGN performance budgets, M5, M11 and app README. Follow AGENTS.md throughout. Scope is crates/app and docs/agents/handoffs/perf-followup.md.

Reduce comfortable-mode far-jump frame cost (16 ms goal) and avoid expensive mailbox rebuilds when snoozing in large inboxes. Preserve ordering, counts, selection, wake, mailbox isolation, virtual scrolling, both densities and existing keyboard behavior. Avoid synchronous full scans. Add focused regression tests. Use only synthetic offline data, scratch paths, target/cx. No commit.

Run fmt, app Clippy with warnings denied and focused tests. Reviewer runs the full suite and release measurements on 100k synthetic threads. Record changes, files, commands, results, risks and deviations in handoff. End with PERF-FOLLOWUP DONE.
