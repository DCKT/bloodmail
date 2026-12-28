# M1–M3 real-window check for the Rust app

This owner-run checklist covers the original Rust app. For Bloodmail, use the [Bloodmail guide](../blood/README.md) and see the [roadmap](ROADMAP.md#bloodmail-release-work) for the remaining live and native checks.

Run the Rust app on your real inbox and mark each line pass or fail with a brief observation. From the repository root, open the packaged Rust app with `just run`. The first release build takes a few minutes. Quit with `:q` or ⌘Q.

| # | Do | Expect |
|---|---|---|
| 1 | Launch | Inbox with your real threads in < 1 s; status line shows sync state and unread count |
| 2 | `j`/`k`, `5j`, `gg`, `G` | Selection moves instantly, no stutter |
| 3 | `l` (or Enter) on an HTML newsletter | Renders like in Gmail; no white/black flash; background matches the app |
| 4 | `j`/`k`/`C-d`/`G` in the reader, then `}`/`{`, `za`, `zR` | Page scrolls; message cursor moves; messages fold |
| 5 | Click inside the email, then press `j` | Keys still go to the app (page scrolls, nothing typed) |
| 6 | `?` and `:` while an email is open | Help overlay / command line draw above the email |
| 7 | `f` | Labels sit on the visible links; typing one shows the link's host (registrable domain bold) and opens a safe link in your browser; Esc cancels |
| 8 | Right-click a link | Short menu; "Copy Link" pastes the real URL (not `rm-link:…`) |
| 9 | Select text with a link, ⌘C, paste into Notes | Text and a real link; nothing you couldn't see in the email |
| 10 | `J`/`K` through several threads | Next thread appears immediately (prefetched); lands on the first unread message |
| 11 | `h` back to the list, resize the window, `l` | Email laid out at the new size |
| 12 | Switch macOS appearance (light/dark) with an email open | App and email follow; no mismatched background |
| 13 | Leave the window focused for a minute | New mail appears without input |

## Act and write

These steps use the Vim preset and change your Gmail account. Use a disposable thread and a new plain-text draft addressed only to yourself. A missed undo can deliver the test message. Leave existing drafts alone, especially drafts with attachments or formatting.

| # | Do | Expect |
|---|---|---|
| 14 | Select the disposable thread, press `s`, then `u` | The star changes immediately and returns to its original state after sync |
| 15 | Press `a` on that thread, then `u` | The thread leaves the inbox and returns. Gmail agrees after sync |
| 16 | Press `c`, enter your own address, Tab through Cc and Bcc, add a unique subject and two lines of text. Pause for a second, press Esc twice, then `gd` and Enter on the new draft | The draft reopens with the same fields and line breaks |
| 17 | Verify the only recipient is yourself. Press ⌘↩ and immediately press `u` | The countdown clears, the draft reopens and no sent copy appears after 10 seconds |
| 18 | Press Esc, then `dd`. Cancel with Esc, then repeat and confirm with Enter | Cancel keeps the text. Confirm removes only the test draft from Drafts after sync |
