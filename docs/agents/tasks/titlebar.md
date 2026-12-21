# Integrate the macOS window controls

Remove the separate system title bar from rune-mail. Keep the native close, minimize and zoom buttons, a place to drag the window and the macOS double-click action.

Read AGENTS.md, docs/DESIGN.md, crates/app/README.md and the pinned Rune titlebar and chrome contracts. Limit implementation to crates/app. Check that the buttons clear mail, search, drafts and signed-out content, that Settings stays usable at narrow widths, and that fullscreen can reclaim space.

Use an offline fixture and headless checks only. Run formatting, Clippy and the app suite. Record changed files, results and remaining native-window checks in docs/agents/handoffs/titlebar.md.
