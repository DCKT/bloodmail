# M4 A — local search

Read AGENTS.md, docs/ROADMAP.md, docs/DESIGN.md, docs/M4.md section A and crates/mail-core/README.md. Implement section A in crates/mail-core only. Preserve existing CLI and Store signatures, migrations, snapshots and write behavior. No app, network, schema or dependency changes. Follow AGENTS.md for synthetic data, offline environment and isolated build directories.

Test field scoping, phrase and minus syntax, malformed and literal punctuation, message-level conjunction, thread selection, label changes, date boundaries, attachment cache, negative-only queries, limits, ordering and snippets. Extend the ignored search_bench with representative operators. Update the crate README and write docs/agents/handoffs/m4a.md with files, behavior, checks, timings, deviations and limitations.

Run formatting, workspace Clippy with warnings denied and targeted mail-core tests in target/cx. The reviewer owns three full mail-core runs with the fake server, release benchmark and independent regression checks in target/oc. End with M4A DONE.
