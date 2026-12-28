# Bloodmail application port

The workspace in `blood/` builds the GUI and CLI directly with Blood 0.0.25.
The earlier Rust bridge has been removed. The existing Rust workspace remains
the reference for the schema, behavior, visuals and real-account checks.

## Implementation

- `native/` implements the mailbox state, reader, composer, actions, settings
  and account selection. Objective-C binds AppKit, WebKit and the system
  services. The GUI starts a sibling `bloodmail-cli` worker for live mail.
- `mail/` implements SQLite storage and migrations, Gmail authorization and
  sync, queued actions, draft recovery, MIME parsing and delivery. The
  native network bridge uses macOS APIs.
- `html/` handles sanitization, isolated thread documents, inline images and
  link checks. `compose/` handles draft editing, formatting and attachments.
  `keymap/` provides Vim and Gmail presets, user overrides and commands.
- `cli/` provides the standalone `bloodmail-cli` entry point. The build, package,
  fixture and verification scripts live at the top level of `blood/`.
- The build stages `bloodmail`, `bloodmail-cli` and an ad hoc signed `Bloodmail.app`
  in `target/blood`.
  It uses the project logo and Swift icon renderer, then writes the ten PNG
  renditions directly into ICNS because `iconutil` rejected them in the sandbox.
  The bundle identifier is `dev.runemail.blood`. Finder startup uses a disposable
  copy of the bundled fixture. Explicit `--live` startup is required for
  account access.

## Verification

Run `./blood/build-app.sh --verify` to rebuild and test. The scripts compare
the six Blood migration definitions to the Rust SQL, generate a 511-thread
fixture and compare the bundle's windowless demo tree with a fresh fixture.
The offline CLI checks cover inbox, thread and search. Scripted checks exercise
navigation, reading, search, settings, saved queries, snooze, actions, undo,
drafts, replies, queuing and cancelling sends, links and attachment forwarding.
They also check held-send and held-create recovery, signature editing and
insertion, mailto prefill, and unified inbox routing for two fixture accounts
with duplicate thread IDs.
The package checks include plist validation, ad hoc signature verification and
a symbol check against the retired Rust bridge.

Verification passed 63 native Blood tests and 51 windowless fixture scripts.
The compiler check passed and lint reported zero findings. Shell syntax and
`git diff --check` also passed. The fixture verifies that a mailto request in
All accounts prompts for the sender and preserves the original prefill and
the chosen sender's signature.

On a generated 100,000-message fixture, the reviewer confirmed that the
bundled CLI returned the 50 newest subjects in order. With the filesystem
cache warm, four end-to-end runs of `subject:Fixture` took 33.2, 30.4, 27.1
and 29.6 ms. Four runs of `is:unread` took 15.8, 14.7, 24.4 and 19.6 ms.
An earlier run under different machine load measured 52–89 ms. These timings
include CLI startup. Cold startup and native UI timings remain open.

`./blood/build-app.sh --archive 19` produces a local ZIP and SHA-256 checksum
under `target/blood/archives/bloodmail-0.1.0-19-arm64/`. The workflow extracts
the ZIP and validates the bundle metadata, both arm64 binaries, the icon, the
disposable mailbox and the ad hoc signature before publishing the two files
together.

The Bloodmail rename passed `./blood/build-app.sh --verify` and
`./blood/build-app.sh --archive 20`, each with 69 native tests and 63
windowless fixture scripts. The archive contained `Bloodmail.app` and passed
metadata, signature and checksum verification.

## Navigation performance

`./blood/bench-navigation.sh` uses private synthetic databases and an
offscreen AppKit canvas. It runs the key reducer and the app's selection or
view update path after each key. The benchmark creates no window, injects
no system events and skips WebKit presentation. Offscreen AppKit can require
running outside the Codex sandbox. The timings exclude startup, mail writes
and physical key-to-display latency.

The before build used the same key sequences and offscreen canvas, with each
keypress rebuilding the mailbox views. Nearby movement had median costs of
96 ms at 511 threads and 138 ms at 100,000 threads. The optimized workload
also checks 140 consecutive `j` presses across viewport boundaries.

| Scenario, milliseconds | 511 before | 511 after | 100,000 before | 100,000 after |
|---|---:|---:|---:|---:|
| Nearby median | 96 | 0.0039 | 138 | 0.0040 |
| Jump to last / first | 116 / 262 | 21 / 21 | 85 / 115 | 37 / 24 |
| Open reader / back | 65 / 245 | 13 / 28 | 30 / 97 | 26 / 20 |
| 140 separate j presses, median / P95 / max | — | 0.021 / 14 / 44 | — | 0.023 / 11 / 56 |

The optimized renderer patched 16 of 16 nearby keys and 132 of 140 consecutive
`j` keys for both sizes. Queueing offscreen mutations can exercise a different
AppKit path from an active window. The jump and reader rows report one sample
per action, and occasional viewport updates still exceeded 16 ms. Final
`./blood/build-app.sh --verify` passed 65 native tests and 51 fixture scripts
with a clean compiler check and lint.

The reviewer separately exercised the writable reader path with 20,000
unread fixture threads. The script opened nine threads while moving down the
list, then verified selection 9/20,000 and 19,991 unread threads in both
SQLite and the UI tree. Elapsed time dropped from 52.32 s to 0.55 s, including
startup and final tree inspection.

## Held navigation keys

The AppKit event IDs now explicitly match the Blood decoder. A held key had
arrived with the attachment event ID, so the first press moved the selection
and subsequent repeats did not. The native regression test checks the
ordinary and repeat key IDs through the same mapping used by AppKit. The
offscreen benchmark uses that mapping to verify all 140 steps in each
direction, starting with a regular key down and continuing with repeat events.

`./blood/build-app.sh --verify` passed 66 native tests and 51 windowless
fixture scripts with a clean compiler check and lint. The held-key benchmark
passed at 511 and 100,000 threads with a median of 0.016–0.017 ms per step and
a 95th percentile of 3.1–3.3 ms. Physical key repeat still needs a native
window check.

## Settings panel

Bloodmail uses Appearance, Mail and Signature tabs.
Appearance previews update the mailbox while the panel is open. Mail and
signature edits stay staged until Save. Cancel restores the original
appearance and mailbox position. The signature editor uses the current
individual mailbox and shows an unavailable state in All accounts. The
default email app row describes Bloodmail’s lack of mailto registration.

The windowless fixture checks tab and row navigation, numeric entry and
limits, both tab resets, appearance preview and cancellation, saving to
disk, applying for the session, retaining malformed settings on save failure
and per-account signature staging, cancellation and clearing.

Detached AppKit snapshots cover the three tabs at 1180 × 720 in Light and
520 × 440 in Dark. At 1180 × 720 the dialog bounds were within 1.5 points of
the original layout. A detached native harness also checked modal accessibility,
click-away hit testing, exact list offset restoration, signature staging and
400 × 300 content scrolling. Native window focus, signature IME and scroll
gestures remain manual checks.

`./blood/build-app.sh --verify` passed 69 native tests and 63 windowless
fixture scripts with a clean compiler check and lint. The offline CLI,
bundle signature and bundled demo checks passed. The navigation benchmark
also passed with both 511 and 100,000 synthetic threads.

## Remaining work

The AppKit layout and tree contract differ from the original implementation.
Compare native windows side by side to check visual parity. Check keyboard focus, IME,
selection, reader navigation, native dialogs, clipboard and attachment handling
on a Mac. Compare palette completion and keyboard-only dialogs with the
Rust reference. The Bloodmail bundle has no system mailto registration. The app handles
an explicit `--mailto` argument and reader mailto links. Distribution signing,
notarization and automatic updates still need a separate workflow.
Verify Gmail authorization, Keychain access, sync, notifications and delivery
separately. Check large-mailbox latency and memory against the performance
budget, including cold launch, physical key-to-frame latency and broad FTS
queries. The Blood test runs used only synthetic data and offline mode.
The sandbox blocks the loopback listener needed by the Rust fake Gmail tests.
