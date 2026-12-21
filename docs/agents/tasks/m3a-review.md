# Review brief: M3 slice A (mail-core drafts, MIME, send with undo)

For the reviewer. Same setup as docs/agents/tasks/m2-review.md (work in a copy, `CARGO_TARGET_DIR=$PWD/target/oc`, AGENTS.md rules).

First verify: `cargo test -p mail-core` 3× green (the implementer reported 164 passed per run, runs 4–6; run 3 failed once in the M2 flaky test, see m2a-finish.md), clippy and fmt clean, `cargo check -p app`, migration v4 appended with v1–v3 snapshots unchanged.

Read: docs/M3.md slice A, docs/agents/tasks/m3a.md, docs/agents/handoffs/m3a.md (API, persistence, declared limits), crates/mail-core/src/{compose.rs, actor/drafts.rs, store/drafts.rs}, tests/drafts.rs.

Check:
1. Builders: reply-all recipients (own addresses and aliases removed, dedupe, Reply-To), subject prefixes (Re/Fwd, localized ones, no doubling), quoting, In-Reply-To/References/threadId, forward header block.
2. MIME: header injection (CR/LF in names, subjects, addresses), RFC 2047 for non-ASCII, quoted-printable, line length ≤ 998, Message-ID/Date; golden files. The declared "ASCII addresses only" limit: what happens with an IDN or UTF-8 local part (error, not silent corruption).
3. Draft sync: debounce, create/update/delete, edits during an in-flight create (revisions), remote edits and deletions, local-wins conflict recording, 404 on delete, retry/backoff reuse from M2.
4. Outbox: send moves atomically, cancel before `send_at`, late cancel, restart before and after `send_at`, retries, permanent failure back to drafts with `SendFailed`, duplicate-send risk after a crash post-acceptance (is the Message-ID reused, can it be avoided, e.g. by checking sent mail by Message-ID before resending).
5. Events order and the app contract (`DraftsChanged`, `SendQueued`, `Sent`, `SendFailed`); quota costs for drafts.* and messages.send.

Report as in m2-review.md.
