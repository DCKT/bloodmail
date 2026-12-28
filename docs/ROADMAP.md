# Bloodmail roadmap

Bloodmail is the Blood and AppKit implementation. See the [build and verification guide](../blood/README.md) for the offline demo, windowless tests and local release archives. The [port handoff](agents/handoffs/blood.md) records implementation coverage and remaining parity work.

## Bloodmail release work

- Verify live Gmail authorization, Keychain access, sync, notifications and delivery in an owner-run check.
- Check keyboard focus, signature IME, WebKit, selection, clipboard, dialogs and attachment interactions in a native window.
- Measure cold launch, physical key-to-frame latency, memory and broad searches on large mailboxes. The current navigation benchmark uses an offscreen canvas.
- Establish Developer ID signing, notarization and updates for Bloodmail. Local archives use an ad hoc signature. The original implementation’s M20 distribution work is a reference for this work.

## Rust reference milestones

The original Rust app remains in the repository as a reference. The user approved its daily-driver alpha on 2026-12-21. Its [design notes](DESIGN.md) and [real-inbox checklist](M1-check.md) describe that implementation. The numbered milestones and linked handoffs record work and verification at the time of each change.

| Milestone | Work |
|---|---|
| M0 | UI framework, HTML rendering, Gmail and keyboard spikes |
| [M1](M1.md) | Mailbox, thread reader, sanitized HTML and live sync |
| [M2](M2.md) | Mail actions, selection, labels, undo and [archive navigation fix](agents/handoffs/archive-navigation.md) |
| [M3](M3.md) | Plain-text composer, drafts, outbox and delayed send |
| [M4](M4.md) | Local and online search, mailbox views and command palette |
| [M5](M5.md) | Keyboard presets, help, account lifecycle, settings, performance and macOS bundle |
| [M6](M6.md) | Account switching and unified inbox |
| [M7](M7.md) | [Received attachments](agents/handoffs/m7a.md) and [attachment composition](agents/handoffs/m7b.md) |
| [M8](M8.md) | [Saved searches](agents/handoffs/m8.md) |
| [M9](M9.md) | [Per-sender plain-text signatures](agents/handoffs/m9.md) |
| [M10](M10.md) | [Vim composer navigation](agents/handoffs/m10.md) |
| [M11](M11.md) | [Local snooze](agents/handoffs/m11.md) |
| [M12](M12.md) | [Bold, italic and underline in the composer](agents/handoffs/m12.md) |
| M19 | Long jumps, large snooze sets and interrupted sends and drafts |
| M20 | Versioned local archives, owner-run signing and notarization and an automatic update design task |

The Rust alpha also added [appearance](agents/handoffs/appearance.md), [settings](agents/handoffs/settings-ui.md), [notifications](agents/handoffs/sync-notifications.md), [external images](agents/handoffs/external-images.md), [window controls](agents/handoffs/titlebar.md) and [default mail app support](agents/handoffs/inbox-spacing-default-mail.md). The [appearance review](M5.md#appearance-review) covers cancelling row spacing previews.

M13–M18 remain reserved. See the [contributor guide](../AGENTS.md) for repository rules and shared files needed by Bloodmail.

### Rust release checklist for M7–M12

These were the owner checks recorded for the Rust app.

- M7. Verify Quick Look, Downloads permissions, the file picker and delivery of a test attachment.
- M8. Check focus and online search with saved queries.
- M9. Check signature editing focus and delivered formatting.
- M10. Check native caret placement and scrolling during Vim navigation.
- M11. Verify that snoozed conversations return after waking from sleep.
- M12. Check native text selection and delivered formatting.
