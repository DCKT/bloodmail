# M6 — Unified inbox

Read [AGENTS.md](../../../AGENTS.md), the [roadmap](../../ROADMAP.md), [design](../../DESIGN.md)
and [M6](../../M6.md). Build an All accounts default view over connected Gmail
accounts. Keep Gmail's Inbox and All Mail meanings. Merge each folder in date
order, retain an individual account filter, and mark the owner of each row and
the opened conversation.

Use a separate connection and sync actor for each account in the unified view.
Scope thread, body and action routing by both account and Gmail ID. Search the
connected accounts and require a sender for new drafts. Route replies and
forwards to the original message's account. Keep account-specific labels and
Drafts separate when applying actions.

Use the offline tooling scene and scratch stores to exercise colliding IDs,
keyboard navigation, visible account labels, search and filter transitions.
Run workspace format and Clippy, app tests and windowless WebKit where loopback
is permitted. Keep real accounts and credentials outside all runs.
