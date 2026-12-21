//! Adversarial review repros, store level (public API only). Ported from
//! the reviewer's failing tests and adapted to the new op-state API.

use mail_core::Op;
use mail_core::ops::Kind;
use mail_core::store::{NewMessage, Store};

fn msg(id: &str, thread: &str, date: i64, labels: &[&str]) -> NewMessage {
    NewMessage {
        id: id.into(),
        thread_id: thread.into(),
        internal_date: date,
        snippet: format!("snip {id}"),
        subject: format!("subj {thread}"),
        from: "Ann <ann@x.com>".into(),
        to: "me@x.com".into(),
        cc: String::new(),
        date_header: String::new(),
        labels: labels.iter().map(|s| s.to_string()).collect(),
    }
}

fn open() -> (tempfile::TempDir, Store) {
    let d = tempfile::tempdir().unwrap();
    let s = Store::open(&d.path().join("mail.db")).unwrap();
    (d, s)
}

fn labels(s: &Store, t: &str, m: &str) -> Vec<String> {
    s.get_thread(t)
        .unwrap()
        .unwrap()
        .messages
        .iter()
        .find(|x| x.id == m)
        .unwrap()
        .labels
        .clone()
}

fn v(x: &[&str]) -> Vec<String> {
    let mut o: Vec<String> = x.iter().map(|s| s.to_string()).collect();
    o.sort();
    o
}

/// Simulates the sender for one row against a one-message "server".
/// Returns the server labels after the call.
fn send_next(s: &mut Store, server: &mut Vec<String>) -> String {
    let op = s.next_pending_op(0).unwrap().expect("a row to send");
    assert!(s.mark_pending_sent(op.id).unwrap());
    let kind = format!("{:?}", op.kind);
    match op.kind {
        // the undo inverse: the delta per message, as one batchModify
        Kind::ModifyMessages => {
            for _m in &op.messages {
                for l in &op.adds {
                    if !server.contains(l) {
                        server.push(l.clone());
                    }
                }
                server.retain(|l| !op.removes.contains(l));
            }
            server.sort();
            server.dedup();
            s.confirm_op(op.id, &op.thread, false, &[], None).unwrap();
        }
        k => {
            let l = op.label.clone();
            match k {
                Kind::Archive => server.retain(|x| x != "INBOX"),
                Kind::Star => server.push("STARRED".into()),
                Kind::AddLabel => server.push(l.unwrap()),
                _ => unimplemented!("{k:?}"),
            }
            server.sort();
            server.dedup();
            s.confirm_op(
                op.id,
                &op.thread,
                k.thread_scope(),
                &[("m1".into(), server.clone())],
                Some("50"),
            )
            .unwrap();
        }
    }
    kind
}

/// R2: an unsent op must not be dropped because an *intermediate* history
/// state shows its effect; the later record reverts it and the op is still
/// sent.
#[test]
fn r2_intermediate_history_state_drops_unsent_op() {
    let (_d, mut s) = open();
    s.upsert_thread("t", None, &[msg("m1", "t", 10, &["INBOX", "UNREAD"])])
        .unwrap();
    s.apply_ops(1, &[Op::Archive { thread: "t".into() }])
        .unwrap();
    assert_eq!(labels(&s, "t", "m1"), v(&["UNREAD"]));
    // next history pass: h1 someone archived, h2 moved back to the inbox
    s.apply_label_change("m1", &[], &["INBOX".into()]).unwrap();
    s.apply_label_change("m1", &["INBOX".into()], &[]).unwrap();
    assert_eq!(
        labels(&s, "t", "m1"),
        v(&["UNREAD"]),
        "pending archive shown as undone"
    );
    assert_eq!(
        s.pending_count().unwrap(),
        1,
        "pending archive was dropped, never sent"
    );
    // and it is still the row to send
    assert_eq!(
        s.next_pending_op(0).unwrap().map(|o| o.kind),
        Some(Kind::Archive)
    );
}

/// R3: undo of an older *sent* group must not erase a newer, still-pending
/// group on the same thread (locally at once, and on Gmail once the
/// inverse lands).
#[test]
fn r3_undo_older_group_clobbers_newer_group() {
    let (_d, mut s) = open();
    s.upsert_thread("t", None, &[msg("m1", "t", 10, &["INBOX"])])
        .unwrap();
    let mut server = v(&["INBOX"]);
    s.apply_ops(1, &[Op::Archive { thread: "t".into() }])
        .unwrap();
    send_next(&mut s, &mut server); // archive confirmed
    s.apply_ops(
        2,
        &[Op::AddLabel {
            thread: "t".into(),
            label: "Label_1".into(),
        }],
    )
    .unwrap();
    assert_eq!(labels(&s, "t", "m1"), v(&["Label_1"]));
    s.undo_ops(1, 3).unwrap();
    let local_after_undo = labels(&s, "t", "m1");
    // drain the queue against the fake server
    while s.next_pending_op(0).unwrap().is_some() {
        send_next(&mut s, &mut server);
    }
    s.confirm_sync_pass(Some("600")).unwrap();
    assert_eq!(
        local_after_undo,
        v(&["INBOX", "Label_1"]),
        "undo of the archive hid the later pending label"
    );
    assert_eq!(
        server,
        v(&["INBOX", "Label_1"]),
        "undo of the archive removed Label_1 on Gmail"
    );
}

/// R4: vim-style `u u` (undo G2 then G1 before either inverse is sent):
/// both inverses land, local agrees with Gmail, and no row is stuck.
#[test]
fn r4_two_undos_in_a_row_diverge() {
    let (_d, mut s) = open();
    s.upsert_thread("t", None, &[msg("m1", "t", 10, &["INBOX"])])
        .unwrap();
    let mut server = v(&["INBOX"]);
    s.apply_ops(1, &[Op::Star { thread: "t".into() }]).unwrap();
    send_next(&mut s, &mut server);
    s.apply_ops(
        2,
        &[Op::AddLabel {
            thread: "t".into(),
            label: "Label_1".into(),
        }],
    )
    .unwrap();
    send_next(&mut s, &mut server);
    assert_eq!(server, v(&["INBOX", "Label_1", "STARRED"]));
    s.undo_ops(2, 3).unwrap(); // u
    s.undo_ops(1, 4).unwrap(); // u again, no inverse sent yet
    let mut sent = Vec::new();
    while s.next_pending_op(0).unwrap().is_some() {
        sent.push(send_next(&mut s, &mut server));
    }
    // a later sync pass writes the server truth and covers the confirms
    s.upsert_thread("t", None, &[msg("m1", "t", 10, &[server[0].as_str()])])
        .unwrap();
    s.confirm_sync_pass(Some("700")).unwrap();
    assert_eq!(
        server,
        v(&["INBOX"]),
        "both undos should leave Gmail at the original labels"
    );
    assert_eq!(labels(&s, "t", "m1"), server, "local diverges from Gmail");
    assert_eq!(s.pending_count().unwrap(), 0, "inverse row stuck forever");
    assert_eq!(sent.len(), 2, "both inverses were sent");
}

/// R5: an undo whose result differs from the recorded labels (a concurrent
/// remote change) converges: the walk does not re-apply confirmed rows over
/// the server truth.
#[test]
fn r5_undo_converges_when_the_server_moved() {
    let (_d, mut s) = open();
    s.upsert_thread("t", None, &[msg("m1", "t", 10, &["INBOX", "UNREAD"])])
        .unwrap();
    let mut server = v(&["INBOX", "UNREAD"]);
    s.apply_ops(1, &[Op::Archive { thread: "t".into() }])
        .unwrap();
    send_next(&mut s, &mut server); // server: [UNREAD]
    server.retain(|l| l != "UNREAD"); // read on the phone meanwhile
    s.undo_ops(1, 2).unwrap();
    send_next(&mut s, &mut server); // inverse: add INBOX -> server [INBOX]
    // two sync passes bring the server truth
    for _ in 0..2 {
        s.upsert_thread("t", None, &[msg("m1", "t", 10, &["INBOX"])])
            .unwrap();
    }
    s.confirm_sync_pass(Some("800")).unwrap();
    assert_eq!(
        labels(&s, "t", "m1"),
        server,
        "local keeps showing UNREAD, Gmail says read"
    );
    assert_eq!(s.pending_count().unwrap(), 0);
}

/// R1: an op that was a no-op on Gmail must not override a later remote
/// change, and must never be re-sent after a restart.
#[test]
fn r1_noop_op_is_not_a_zombie() {
    let (_d, mut s) = open();
    // not in the inbox (e.g. archiving from a label view / search)
    s.upsert_thread("t", None, &[msg("m1", "t", 10, &["Label_1"])])
        .unwrap();
    let mut server = v(&["Label_1"]);
    s.apply_ops(1, &[Op::Archive { thread: "t".into() }])
        .unwrap();
    send_next(&mut s, &mut server);
    // Gmail made no change: no history record ever names this thread.
    assert_eq!(s.pending_count().unwrap(), 1);
    // days later, the thread is moved to the inbox from the phone
    s.apply_label_change("m1", &["INBOX".into()], &[]).unwrap();
    assert_eq!(
        labels(&s, "t", "m1"),
        v(&["INBOX", "Label_1"]),
        "remote move to inbox hidden"
    );
    // restart: the confirmed row is never re-sent
    s.clear_pending_inflight().unwrap();
    assert_eq!(
        s.next_pending_op(0).unwrap().map(|o| o.kind),
        None,
        "restart re-sent a confirmed op"
    );
}

/// R9: rows of a thread deleted remotely never linger.
#[test]
fn r9_deleted_thread_leaves_pending_rows_forever() {
    let (_d, mut s) = open();
    s.upsert_thread("t", None, &[msg("m1", "t", 10, &["INBOX"])])
        .unwrap();
    let mut server = v(&["INBOX"]);
    s.apply_ops(1, &[Op::Archive { thread: "t".into() }])
        .unwrap();
    send_next(&mut s, &mut server);
    s.delete_thread("t").unwrap();
    assert_eq!(s.pending_count().unwrap(), 0);
}

/// R7: Unread on a thread whose last message is in TRASH marks the hidden
/// message: the thread does not become unread anywhere.
#[test]
fn r7_unread_targets_a_trashed_last_message() {
    let (_d, mut s) = open();
    s.upsert_thread(
        "t",
        None,
        &[
            msg("m1", "t", 10, &["INBOX"]),
            msg("m2", "t", 20, &["TRASH"]),
        ],
    )
    .unwrap();
    s.apply_ops(1, &[Op::Unread { thread: "t".into() }])
        .unwrap();
    let t = s.get_thread("t").unwrap().unwrap();
    assert_eq!(
        s.next_pending_op(0).unwrap().unwrap().target,
        Some("m1".into()),
        "the trashed message was the target"
    );
    assert_eq!(
        t.summary.unread_count, 1,
        "mark unread had no visible effect"
    );
}

/// R7b: Star on a thread whose last message is the user's draft.
#[test]
fn r7b_star_targets_a_draft() {
    let (_d, mut s) = open();
    s.upsert_thread(
        "t",
        None,
        &[
            msg("m1", "t", 10, &["INBOX"]),
            msg("d1", "t", 20, &["DRAFT"]),
        ],
    )
    .unwrap();
    s.apply_ops(1, &[Op::Star { thread: "t".into() }]).unwrap();
    let target = s.next_pending_op(0).unwrap().unwrap().target;
    assert_eq!(target.as_deref(), Some("m1"), "starred the draft");
}

/// R10: a history delta carrying part of a *sent* op's own effect must not
/// corrupt the undo: the log delta was recorded at apply time.
#[test]
fn r10_partial_own_effect_corrupts_undo_base() {
    let (_d, mut s) = open();
    s.upsert_thread(
        "t",
        None,
        &[
            msg("m1", "t", 10, &["INBOX", "UNREAD"]),
            msg("m2", "t", 20, &["INBOX"]),
        ],
    )
    .unwrap();
    s.apply_ops(1, &[Op::Archive { thread: "t".into() }])
        .unwrap();
    let id = s.next_pending_op(0).unwrap().unwrap().id;
    s.mark_pending_sent(id).unwrap(); // in flight
    // a sync pass sees m1's change only (m2's record not visible yet)
    s.apply_label_change("m1", &[], &["INBOX".into()]).unwrap();
    s.undo_ops(1, 2).unwrap();
    assert_eq!(
        labels(&s, "t", "m1"),
        v(&["INBOX", "UNREAD"]),
        "undo lost m1's INBOX"
    );
    assert_eq!(labels(&s, "t", "m2"), v(&["INBOX"]));
}

/// A1's store half: a confirmed row drops at the first pass whose history
/// id covers its confirmation, and never before.
#[test]
fn r1_confirmed_row_drops_at_a_covering_pass_only() {
    let (_d, mut s) = open();
    s.upsert_thread("t", None, &[msg("m1", "t", 10, &["Label_1"])])
        .unwrap();
    let mut server = v(&["Label_1"]);
    s.apply_ops(1, &[Op::Archive { thread: "t".into() }])
        .unwrap();
    send_next(&mut s, &mut server); // confirm id 50
    s.confirm_sync_pass(Some("49")).unwrap();
    assert_eq!(
        s.pending_count().unwrap(),
        1,
        "the pass predates the confirm"
    );
    s.confirm_sync_pass(Some("50")).unwrap();
    assert_eq!(s.pending_count().unwrap(), 0);
}
fn archived() -> (tempfile::TempDir, Store) {
    let (d, mut s) = open();
    s.upsert_thread("t", None, &[msg("m1", "t", 10, &["INBOX", "UNREAD"])])
        .unwrap();
    s.apply_ops(1, &[Op::Archive { thread: "t".into() }])
        .unwrap();
    (d, s)
}
#[test]
fn undo_after_sync_drains_the_confirmed_row() {
    let (_d, mut s) = archived();
    let mut server = v(&["INBOX", "UNREAD"]);
    send_next(&mut s, &mut server);
    s.confirm_sync_pass(Some("51")).unwrap();
    assert!(s.undo_ops(1, 2).unwrap().ok);
    send_next(&mut s, &mut server);
    assert_eq!(server, v(&["INBOX", "UNREAD"]));
}
#[test]
fn failed_inverse_restores_the_confirmed_archive() {
    let (_d, mut s) = archived();
    let mut server = v(&["INBOX", "UNREAD"]);
    send_next(&mut s, &mut server);
    s.undo_ops(1, 2).unwrap();
    let op = s.next_pending_op(0).unwrap().unwrap();
    s.fail_op(op.id, "t").unwrap();
    assert_eq!(labels(&s, "t", "m1"), server);
}
#[test]
fn failure_after_noop_rebase_restores_current_server_labels() {
    let (_d, mut s) = archived();
    s.apply_label_change("m1", &["STARRED".into()], &["INBOX".into()])
        .unwrap();
    let op = s.next_pending_op(0).unwrap().unwrap();
    s.fail_op(op.id, "t").unwrap();
    assert_eq!(labels(&s, "t", "m1"), v(&["STARRED", "UNREAD"]));
}
#[test]
fn failure_after_cancelling_earlier_row_preserves_its_revert() {
    let (_d, mut s) = archived();
    s.apply_ops(2, &[Op::Read { thread: "t".into() }]).unwrap();
    s.undo_ops(1, 3).unwrap();
    let op = s.next_pending_op(0).unwrap().unwrap();
    s.fail_op(op.id, "t").unwrap();
    assert_eq!(labels(&s, "t", "m1"), v(&["INBOX", "UNREAD"]));
}
#[test]
fn picked_then_undone_cannot_mark_new_operation() {
    let (_d, mut s) = open();
    s.upsert_thread("t", None, &[msg("m1", "t", 10, &["INBOX", "UNREAD"])])
        .unwrap();
    s.apply_ops(1, &[Op::Trash { thread: "t".into() }]).unwrap();
    let picked = s.next_pending_op(0).unwrap().unwrap();
    assert!(s.undo_ops(1, 2).unwrap().ok);
    s.apply_ops(3, &[Op::Read { thread: "t".into() }]).unwrap();
    assert!(!s.mark_pending_sent(picked.id).unwrap());
}

#[test]
fn mixed_group_undo_only_sends_inverses_for_confirmed_effects() {
    let (_d, mut s) = open();
    s.upsert_thread(
        "t",
        None,
        &[msg("m1", "t", 10, &["INBOX", "UNREAD", "STARRED"])],
    )
    .unwrap();
    s.apply_ops(
        1,
        &[
            Op::Archive { thread: "t".into() },
            Op::Read { thread: "t".into() },
        ],
    )
    .unwrap();
    let mut server = v(&["INBOX", "UNREAD", "STARRED"]);
    send_next(&mut s, &mut server);
    s.confirm_sync_pass(Some("51")).unwrap();

    assert!(s.undo_ops(1, 2).unwrap().ok);
    let inverse = s.next_pending_op(0).unwrap().unwrap();
    assert_eq!(inverse.kind, Kind::ModifyMessages);
    assert_eq!(inverse.adds, ["INBOX"]);
    assert!(inverse.removes.is_empty());
    assert_eq!(labels(&s, "t", "m1"), v(&["INBOX", "STARRED", "UNREAD"]));
    send_next(&mut s, &mut server);
    assert_eq!(server, labels(&s, "t", "m1"));
}

#[test]
fn a_moot_op_cannot_be_undone_after_it_leaves_the_queue() {
    let (_d, mut s) = archived();
    let op = s.next_pending_op(0).unwrap().unwrap();
    s.moot_op(op.id).unwrap();

    assert!(!s.undoable(1));
    assert!(!s.undo_ops(1, 2).unwrap().ok);
    assert_eq!(s.pending_count().unwrap(), 0);
}

#[test]
fn a_failed_inflight_original_discards_its_speculative_inverse() {
    let (_d, mut s) = archived();
    let original = s.next_pending_op(0).unwrap().unwrap();
    assert!(s.mark_pending_sent(original.id).unwrap());
    assert!(s.undo_ops(1, 2).unwrap().ok);
    s.apply_label_change("m1", &["STARRED".into()], &["INBOX".into()])
        .unwrap();
    s.fail_op(original.id, "t").unwrap();

    assert_eq!(s.pending_count().unwrap(), 0);
    assert_eq!(labels(&s, "t", "m1"), v(&["STARRED", "UNREAD"]));
}

#[test]
fn cancelling_confirmed_deltas_preserves_a_later_remote_label_change() {
    let (_d, mut s) = open();
    s.upsert_thread("t", None, &[msg("m1", "t", 10, &["INBOX"])])
        .unwrap();
    s.apply_ops(
        1,
        &[
            Op::Archive { thread: "t".into() },
            Op::MoveToInbox { thread: "t".into() },
        ],
    )
    .unwrap();
    for _ in 0..2 {
        let op = s.next_pending_op(0).unwrap().unwrap();
        s.mark_pending_sent(op.id).unwrap();
        s.confirm_op(op.id, "t", false, &[], None).unwrap();
    }
    s.confirm_sync_pass(Some("51")).unwrap();
    s.apply_label_change("m1", &[], &["INBOX".into()]).unwrap();

    s.undo_ops(1, 2).unwrap();
    assert_eq!(s.pending_count().unwrap(), 0);
    assert!(labels(&s, "t", "m1").is_empty());
}
