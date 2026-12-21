# M7B · Send attachments

Read AGENTS.md, [M7](../../M7.md), M3, DESIGN and the affected crate READMEs. Implement the composer, file snapshot and MIME changes in app and mail-core, with keymap changes as needed. Preserve the received-file picker and the existing uncertain-send recovery rules. Keep filenames and content out of logs. Test with temporary fixtures and fake Gmail only.

Cover adding and removing files, failures, limits, stale results, MIME round trips, forwarding versus replies, legacy drafts and persistence through undo and retry. Verify formatting, workspace Clippy with warnings denied, keymap, HTML, app and three runs of mail-core across implementation and review.

Update crate READMEs and record behavior, files, tests, results and manual checks in docs/agents/handoffs/m7b.md. End with M7B DONE.
