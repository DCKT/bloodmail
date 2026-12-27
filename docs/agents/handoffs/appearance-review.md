# Appearance review · Density preview cancellation

Opening Settings by keyboard or mouse captures the mailbox scroll offset with
Rune's pre-commit read. The panel stores the listing epoch, count, selected ID,
selected index and viewport height alongside the offset. After a density
preview, Cancel restores the offset if those values match. This works even
when the user toggles back to the original density before cancelling.
Applying a preview or cancelling after a mismatch reveals the current selection.

Rune carries measured row heights across renders. Restoring the offset by
itself still left a compact row below the viewport after previewing comfortable
spacing. Each density now has its own virtual row stack key. The scroll
viewport retains its stable key.

Changed app settings_panel.rs, keys.rs, reduce.rs, view.rs and README.md.
The reviewer owns the headless test and script and the full app suite.

## Implementer verification

- Formatting, diff checks and workspace Clippy with all targets and warnings
  denied passed.
- The settings panel unit test passed for toggling back and for stale selection,
  count and listing generation.
- The bidirectional spacing-preview headless test passed on 500 synthetic
  threads with keyboard and mouse controls at 1180 × 720.
- Four additional offline fixture runs covered toggling back and the last
  thread, starting in each density. Cancel restored the row to y = 636 in
  compact and y = 622 in comfortable in each case.

Used target/cx and target/tmp/appearance-implementation. The linker issued
the existing debug compact unwind warning. No visible window, production
mailbox or user settings were used. Rune reports offsets at f32 precision.
