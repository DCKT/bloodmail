# M4 C — online search

Start after B review. Read AGENTS.md, docs/ROADMAP.md, docs/DESIGN.md, docs/M4.md, the B handoff and the app and mail-core READMEs. Own crates/app, crates/mail-core and docs/agents/handoffs/m4c.md.

Implement section C with the existing GmailClient::list_threads query parameter, limiter and writer. Preserve the original query for Gmail, keep local hits available during failures, merge by thread ID and indicate server-only results. Keep responses associated with the active search. Limit fetches and stop scheduling stale requests. Keep search terms out of logs. Never use a real account.

Test pagination and duplicate hits, stale responses, failed requests, offline behavior, pending local label edits and reader opening using fake Gmail, reducer tests and windowless scripts. Update both READMEs. Run formatting, workspace Clippy with warnings denied and app tests. Reviewer verifies mail-core three times. Report files, commands, counts, deviations and limitations. End with M4C DONE.
