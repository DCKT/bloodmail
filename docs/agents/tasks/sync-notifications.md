# Background sync, macOS notifications and read on open

Read AGENTS.md, ROADMAP, DESIGN, M1, M2 and M5 and relevant crate READMEs. Follow the project safety and build rules. Scope includes app, mail-core, manifests and relevant docs.

- Refresh Gmail roughly every 15 seconds while running, including when inactive. Preserve focus refresh and avoid overlapping metadata requests or defeating retries.
- Add opt-in native macOS notifications for new unread Inbox messages while inactive. Use counts only. Avoid alerts on backfill, duplicate events and local changes. Keep offline, tests and bare binaries free of permission prompts or notifications.
- Explicitly opening an unread conversation marks it read through existing optimistic writes. Selection and refresh must not cause writes.
- Add focused regression tests and update docs. Run fmt, workspace Clippy with warnings denied, offline app and relevant core tests within AGENTS limits. Document changes, checks, counts, limitations and manual checks in docs/agents/handoffs/sync-notifications.md. End with SYNC-NOTIFICATIONS DONE.
