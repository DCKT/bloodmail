# Archive navigation after delayed mailbox events

Read AGENTS.md, M2 and the app README. Investigate the intermittent wrong neighbor in the reader archive test from M7B review. Reproduce deterministically on offline fixtures by delivering an earlier event after a later archive has committed.

Fix the app's inbox row reconciliation and selection. Preserve windowed paging, normal incremental update performance, search and unified mailbox behavior. Test small and paged inboxes, including subsequent delivery of the archive event. Run formatting, workspace Clippy and the app suite, and document results in the handoff.
