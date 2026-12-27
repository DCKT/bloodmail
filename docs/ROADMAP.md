# rune-mail: roadmap

The user reported successful testing on 2026-12-21 and approved the daily-driver alpha baseline. Keep the [real-inbox checklist](M1-check.md) for future release checks. Historical reports in [handoffs](agents/handoffs) describe verification at the time of each change.

## Current milestone

The [performance follow-up](agents/handoffs/perf-followup.md) reduces work on [long jumps](M5.md#far-jumps-after-m12) and avoids rebuilding a single-account Inbox for [small sets of snoozes](M11.md#large-inboxes). The first comfortable-mode jump can still exceed 16 ms. Large snooze sets retain the background index.

[M12](M12.md) adds bold, italic and underline in the message body. See the [handoff](agents/handoffs/m12.md). Native text selection and delivered formatting still need a manual check.

## Local snooze

[M11](M11.md) adds local snooze. Use `B` in Inbox to choose a time and `gz` to open Snoozed. See the [handoff](agents/handoffs/m11.md). Check waking from sleep in a native window.

## Vim composer navigation

[M10](M10.md) adds Vim navigation in the composer body. See the [handoff](agents/handoffs/m10.md). Native caret placement and scrolling still need a manual check.

## Signatures

[M9](M9.md) adds optional plain-text signatures for each sender. See the [handoff](agents/handoffs/m9.md). Editing focus and delivered formatting need a manual check.

## Saved searches

[M8](M8.md) adds saved searches. Use `⌘S` in results and `⇧⌘S` in the mailbox or reader. See the [handoff](agents/handoffs/m8.md). Real-window focus and online search still need a manual check.

## Attachments

[M7A](M7.md) adds preview and save for received attachments in the reader. See the [handoff](agents/handoffs/m7a.md). Quick Look presentation and Downloads permissions still need a manual macOS check.

[M7B](M7.md) adds file selection, removal, forwarding and sending. The [handoff](agents/handoffs/m7b.md) covers the 20 MiB limit and migration of older drafts. Verify the native file picker and a test delivery on macOS.

## Alpha

| Milestone | Delivered |
|---|---|
| M0 | Rune, HTML rendering, Gmail and keyboard spikes |
| [M1](M1.md) | Mailbox, thread reader, sanitized HTML and live sync |
| [M2](M2.md) | Mail actions, selection, labels, undo and [archive navigation fix](agents/handoffs/archive-navigation.md) |
| [M3](M3.md) | Plain-text composer, drafts, outbox and delayed send |
| [M4](M4.md) | Local and online search, mailbox views and command palette |
| [M5](M5.md) | Keyboard presets, help, account lifecycle, settings, performance and macOS bundle |
| [M6](M6.md) | Account switching and unified inbox |

The alpha also includes [appearance](agents/handoffs/appearance.md), [settings](agents/handoffs/settings-ui.md), [notifications](agents/handoffs/sync-notifications.md), [external images](agents/handoffs/external-images.md), [window controls](agents/handoffs/titlebar.md) and [default mail app support](agents/handoffs/inbox-spacing-default-mail.md). The [appearance review](M5.md#appearance-review) covers cancelling row spacing previews.

## Later

Other platforms remain open.

## Known limits to revisit

- Cold launches and first jumps can exceed the design budgets under load. See the [M5 review](M5.md#slice-d-review-2026-12-21).
- M0: the S2 measuring script `target/app/spike-html/rerun.sh` was generated into a build folder and deleted while freeing disk; S2 is decided (C), recreate it from `crates/spike-html/SPIKE.md` only to re-measure.
- M2: undo window is 60 s, the toast shows 8 s.
- M3 supports ASCII addresses only. Interrupted sends or draft creates can require manual resolution. Older rows lack attempt markers.
- M12 imports matching rune-mail formatting. Other HTML drafts may lose styling, and inline assets become ordinary attachments.

## Open questions

- Send-undo delay: is 10 s the right default?

## How the work runs

See [AGENTS.md](../AGENTS.md) for the full rules and workflow. Short version:

- Implementer: the Codex terminal tab (OpenCode/GLM was used for M2 and is retired). Reviewer: Claude, with Opus subagents for adversarial review. The user runs real-account checks and decides milestones.
- Each slice: spec in `docs/Mn.md` → task file → implementer code + handoff → reviewer verification (scope, fmt, clippy, tests 3×, real DB untouched) → Opus review with reproducing tests → fix rounds until converged.
- Codex's sandbox blocks the local fake Gmail server the mail-core tests start; approving each run needs the user. Either the user allows loopback in Codex's sandbox settings, or test runs stay on the reviewer side.
- Disk: one target directory per agent cost ~45 GB. Use at most two (`target/cx` implementer, `target/oc` reviewer); `./target` itself holds the user's release build.
