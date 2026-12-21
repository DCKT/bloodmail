# M6 Multi-account Gmail handoff

The desktop app has a keyboard and mouse account picker. It keeps the original
database at its existing path, opens additional accounts in separate databases
and saves the last active choice by atomic replacement. OAuth presents Google's
account chooser. Credential writes follow verified mailbox ownership. The CLI
checks existing ownership before saving a credential.

## Files

- `crates/app/src/account.rs`, `account_catalog.rs`, `boot.rs` and `lib.rs` handle
  discovery, authorization, persisted selection and activation under the catalog
  and SQLite writer locks.
- `palette.rs`, `reduce.rs`, `compose.rs` and `view.rs` provide the picker, active
  address and draft transition guards.
- `search.rs`, `web/mod.rs`, `webstate.rs`, `reader.rs`, `surface.rs` and
  `selftest.rs` rebind readers on activation, clear old pages, reject stale
  completions and scope reader memoization and scroll state to the active mailbox.
- `crates/mail-core/src/auth.rs`, `sync.rs` and `bin/rmail.rs` add Google's
  account chooser and enforce the mailbox owner before credential or sync updates.
- `crates/app/tests/headless.rs` and `crates/app/scripts/account-switch.json` verify
  the two-account keyboard workflow with identical message IDs and different bodies.
- [M6](../../M6.md), the [roadmap](../../ROADMAP.md) and the crate and project READMEs
  describe the account model and how to use it.

## Verification

Workspace format and Clippy passed. HTML passed 63 tests and keymap passed 50.
The focused app account suite passed all six tests. The sandbox denied the
mail-core loopback authorization unit test with EPERM. The reviewer ran the
full mail-core suite three times with loopback access, with 196 passing each
time. The sandboxed WebKit run timed out. With helper process access,
189 app tests passed, including windowless WebKit. The performance test
remained ignored. After the final list scroll adjustment the reviewer reran
formatting, Clippy and the headless account-switch regression. All passed.

The original database, Keychain and real Gmail accounts were outside the
implementation runs. The two-real-account workflow remains a user check.
Only the active account runs a writer. Queued work resumes when its account
becomes active again. No schema migration was needed.
