# M4 D — views and command palette

Start after C review. Read AGENTS.md, docs/ROADMAP.md, docs/DESIGN.md, docs/M4.md, the C handoff and the app, keymap and mail-core READMEs. Own crates/app, additive mail-core read queries if necessary, and docs/agents/handoffs/m4d.md.

Implement section D. Wire existing navigation actions in both presets. Make spam and trash reachable from the palette. Keep Drafts recovery controls and the existing direct command line. Use the user's bindings in help. Scope actions and unread counts to the active view. Preserve keyboard focus on cancellation and prevent palette actions from changing the inbox underneath an editor.

Test both presets, views including empty labels, overlapping label names, selection after changes, unread counts, direct commands and composer isolation. Include reducer and windowless scripts. Update affected READMEs. Run formatting, workspace Clippy with warnings denied and app tests. Reviewer verifies mail-core three times if changed. Report files, commands, counts and limitations. End with M4D DONE.
