# M6 — Multi-account Gmail

Read [AGENTS.md](../../../AGENTS.md), the [roadmap](../../ROADMAP.md), [design](../../DESIGN.md),
[M5 account lifecycle](../../M5.md) and [M6](../../M6.md). Read the app and mail-core
READMEs. Own the account lifecycle, account picker, startup and worker wiring,
the CLI login safety check, relevant tests and documentation.

Support adding another verified Gmail account and switching by keyboard or
click. Preserve the existing mailbox at its current path. Bind the active
reader, writer, draft/outbox and credential lookups to the selected mailbox, and
discard stale asynchronous work on switch. Keep account switching available
when the selected account is disconnected. Persist the selection across launches.
Use one active sync actor at a time.

Use scratch stores and fake credentials. Follow the build rules in AGENTS.md.
Run workspace formatting and Clippy, app tests including the windowless WebKit
test, and applicable mail-core unit tests. Leave loopback integration runs to
the reviewer when the sandbox blocks them. Record tests, results and remaining
manual checks in the handoff. End with MULTI-ACCOUNT DONE.
