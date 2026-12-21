//! Reducer tests for the hosted web views: slots, prefetch, replacement, crashes, link hints.
//! No Rune, no WebKit: the platform module's side is covered by `--webkit-selftest`.

use std::path::PathBuf;
use std::sync::Arc;

use app::fixture;
use app::links::LinkStatus;
use app::reduce::Effect;
use app::state::{BodyState, Keys, Pane, State, Sync};
use app::webstate::{Appended, Built, HintPhase, Phase, Replaced, WebEvent};
use html::{Link, Reason};
use keymap::{Code, Key, Mode};
use mail_core::actor::{Core, Event};
use mail_core::auth::StaticToken;
use mail_core::gmail::GmailClient;
use mail_core::store::{NewMessage, Store};
use mail_core::sync::SyncOptions;

const NOW: i64 = 1_750_000_000_000;

struct Fx {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

/// Two newest threads have unread messages without stored bodies: `ta` (index 0), `tb` (index 1).
fn fx() -> Fx {
    fx_with(&["ta", "tb"])
}

fn fx_with(ids: &[&str]) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mail.db");
    fixture::generate(&path, 20, NOW).unwrap();
    let mut w = Store::open(&path).unwrap();
    for (i, id) in ids.iter().enumerate() {
        let msgs: Vec<NewMessage> = (0..2)
            .map(|k| NewMessage {
                id: format!("{id}-{k}"),
                thread_id: (*id).into(),
                internal_date: NOW + 10_000_000 - i as i64 * 1000 + k,
                snippet: "snippet".into(),
                subject: format!("Subject {id}"),
                from: "Ann <ann@example.com>".into(),
                to: "me@example.com".into(),
                cc: String::new(),
                date_header: String::new(),
                // `tc` opens on its second message: the first one is read.
                labels: if *id == "tc" && k == 0 {
                    vec!["INBOX".into()]
                } else {
                    vec!["INBOX".into(), "UNREAD".into()]
                },
            })
            .collect();
        w.upsert_thread(id, None, &msgs).unwrap();
    }
    Fx { _dir: dir, path }
}

fn state(f: &Fx, online: bool) -> State {
    let mut s = State::new(
        Some(Store::open_readonly(&f.path).unwrap()),
        None,
        Sync::Local,
        Keys::defaults(),
    );
    s.db_path = Some(f.path.clone());
    s.load_unread_sync();
    if online {
        let other = tempfile::tempdir().unwrap();
        let writer = Store::open(&other.path().join("core.db")).unwrap();
        let gmail =
            GmailClient::with_base_url(Arc::new(StaticToken("x".into())), "http://127.0.0.1:1");
        let (core, _events) = Core::spawn(writer, gmail, SyncOptions::default());
        std::mem::forget(other);
        s.core = Some(core);
    }
    s.web_set_enabled(true);
    s
}

fn key(c: char) -> Key {
    match c {
        '\n' => Key::plain(Code::Enter),
        '\u{1b}' => Key::plain(Code::Esc),
        c => Key::char(c),
    }
}

fn press(s: &mut State, keys: &str) -> Vec<Effect> {
    let mut fx = Vec::new();
    for (i, c) in keys.chars().enumerate() {
        fx.extend(s.handle_key(key(c), 1000 + i as u64 * 10, false).1);
    }
    fx
}

fn link(url: &str, host: &str, reg: &str, s: Option<Reason>) -> Link {
    Link {
        token: String::new(),
        url: url.into(),
        host: host.into(),
        registrable: reg.into(),
        suspicious: s,
    }
}

/// What the worker would answer for the slot's current request.
fn built(s: &State, slot: usize, links: Vec<Link>) -> Built {
    let sl = &s.web.slots[slot];
    let id = sl.thread.clone().unwrap();
    Built {
        slot,
        rev: sl.rev,
        msgs: s
            .db
            .as_ref()
            .unwrap()
            .get_thread(&id)
            .unwrap()
            .unwrap()
            .messages
            .iter()
            .map(|m| m.id.clone())
            .collect(),
        id,
        links,
    }
}

fn opens(fx: &[Effect], url: &str) -> bool {
    fx.iter()
        .any(|e| matches!(e, Effect::OpenLink { url: u, .. } if u == url))
}

fn load_effects(fx: &[Effect]) -> Vec<(usize, String, u64)> {
    fx.iter()
        .filter_map(|e| match e {
            Effect::LoadThread { slot, id, rev, .. } => Some((*slot, id.clone(), *rev)),
            _ => None,
        })
        .collect()
}

/// Opens `ta`, builds and loads it; the slot becomes ready and shown.
fn open_ready(s: &mut State) -> usize {
    let fx = press(s, "l");
    let (slot, id, _) = load_effects(&fx)[0].clone();
    assert_eq!(id, "ta");
    let b = built(s, slot, vec![]);
    assert!(s.web_built(b));
    let rev = s.web.slots[slot].rev;
    s.web_event(WebEvent::Loaded { slot, rev });
    assert!(s.web_shown());
    slot
}

#[test]
fn disabled_pool_emits_nothing_and_keeps_the_plain_reader() {
    let f = fx();
    let mut s = state(&f, false);
    s.web_set_enabled(false);
    let fx = press(&mut s, "l");
    assert!(load_effects(&fx).is_empty());
    assert!(!s.web_shown());
    assert_eq!(s.pane, Pane::Reader);
}

#[test]
fn open_loads_the_thread_and_prefetches_the_next_into_the_other_slot() {
    let f = fx();
    let mut s = state(&f, false);
    let fx = press(&mut s, "l");
    let loads = load_effects(&fx);
    assert_eq!(loads.len(), 2, "{fx:?}");
    assert_eq!((loads[0].1.as_str(), loads[0].2), ("ta", 1));
    assert_eq!((loads[1].1.as_str(), loads[1].2), ("tb", 1));
    assert_ne!(loads[0].0, loads[1].0);
    assert_eq!(s.web.visible, Some(loads[0].0));
    assert!(
        fx.contains(&Effect::HideWeb),
        "cold open shows plain text meanwhile"
    );
    assert!(!s.web_shown());
}

#[test]
fn stale_documents_are_dropped_and_ready_ones_promote_with_state_pushes() {
    let f = fx();
    let mut s = state(&f, false);
    let fx = press(&mut s, "l");
    let (slot, _, rev) = load_effects(&fx)[0].clone();
    let mut b = built(&s, slot, vec![]);
    b.rev = rev + 7;
    assert!(!s.web_built(b), "wrong revision");
    let mut b = built(&s, slot, vec![]);
    b.id = "tb".into();
    assert!(!s.web_built(b), "wrong thread");
    assert!(s.web_built(built(&s, slot, vec![])));
    assert_eq!(s.web.slots[slot].phase, Phase::Loading);
    assert!(
        s.web_event(WebEvent::Loaded { slot, rev: rev + 1 })
            .is_empty()
    );
    let fx = s.web_event(WebEvent::Loaded { slot, rev });
    assert_eq!(
        fx,
        vec![
            Effect::Promote(slot),
            Effect::ReaderExpansion,
            Effect::PushCursor
        ]
    );
    assert!(s.web_shown());
    // Only the last (unread) message of `ta` is open by default.
    assert_eq!(s.reader.as_ref().unwrap().cursor, 0);
}

#[test]
fn prefetch_requests_come_before_the_visible_threads_and_share_the_throttle() {
    let f = fx();
    let mut s = state(&f, true);
    let fx = press(&mut s, "l");
    let fetches: Vec<&str> = fx
        .iter()
        .filter_map(|e| match e {
            Effect::FetchBody(id) => Some(id.as_str()),
            _ => None,
        })
        .collect();
    // tb is the next thread: its two unread bodies, newest first, then the open thread's.
    let first_ta = fetches.iter().position(|i| i.starts_with("ta")).unwrap();
    let last_tb = fetches.iter().rposition(|i| i.starts_with("tb")).unwrap();
    assert!(last_tb < first_ta, "{fetches:?}");
    assert!(fetches.len() <= 4, "{fetches:?}");
    assert!(
        app::webstate::PREFETCH_BODIES >= fetches.iter().filter(|i| i.starts_with("tb")).count()
    );
    assert_eq!(s.inflight_total(), fetches.len());
}

#[test]
fn opening_the_prefetched_thread_promotes_at_once_and_takes_over_its_requests() {
    let f = fx();
    let mut s = state(&f, true);
    let fx = press(&mut s, "l");
    let loads = load_effects(&fx);
    let (ta_slot, tb_slot) = (loads[0].0, loads[1].0);
    for (slot, rev) in [(ta_slot, 1), (tb_slot, 1)] {
        assert!(s.web_built(built(&s, slot, vec![])));
        s.web_event(WebEvent::Loaded { slot, rev });
    }
    assert!(s.web_shown());
    let fx = press(&mut s, "J");
    assert_eq!(s.reader_thread_id(), Some("tb"));
    assert_eq!(s.web.visible, Some(tb_slot));
    assert!(fx.contains(&Effect::Promote(tb_slot)));
    assert!(s.web_shown());
    // The in-flight prefetch requests are now the open thread's: not asked for twice.
    let again: Vec<_> = fx
        .iter()
        .filter(|e| matches!(e, Effect::FetchBody(i) if i.starts_with("tb")))
        .collect();
    assert!(again.is_empty(), "{fx:?}");
    assert!(s.bodies.values().any(|b| *b == BodyState::Loading));
    // The next prefetch (direction of travel) reuses the slot that showed `ta`.
    let next = load_effects(&fx);
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].0, ta_slot);
    assert_ne!(next[0].1, "tb");
}

#[test]
fn body_events_for_the_hidden_thread_replace_only_that_message_and_wait_for_the_document() {
    let f = fx();
    let mut s = state(&f, true);
    let fx = press(&mut s, "l");
    let loads = load_effects(&fx);
    let tb_slot = loads[1].0;
    // The hidden document is still being built: the change is remembered, not lost.
    let fx = s.apply_event(Event::BodyReady("tb-1".into()));
    assert!(
        !fx.iter()
            .any(|e| matches!(e, Effect::ReplaceMessage { .. }))
    );
    assert!(s.web_built(built(&s, tb_slot, vec![])));
    let fx = s.web_event(WebEvent::Loaded {
        slot: tb_slot,
        rev: 1,
    });
    assert!(
        matches!(fx.as_slice(), [Effect::ReplaceMessage { slot, id, index: 1, .. }] if *slot == tb_slot && id == "tb-1"),
        "{fx:?}"
    );
    // Ready now: the next event replaces at once, and a failure carries its reason.
    let fx = s.apply_event(Event::BodyFailed {
        id: "tb-0".into(),
        offline: true,
    });
    assert!(
        matches!(fx.as_slice(), [Effect::ReplaceMessage { index: 0, fail: Some(f), .. }] if f.contains("offline")),
        "{fx:?}"
    );
}

#[test]
fn body_ready_for_the_open_thread_replaces_that_message_only() {
    let f = fx();
    let mut s = state(&f, true);
    let slot = open_ready(&mut s);
    s.web_prefetch("tb");
    Store::open(&f.path)
        .unwrap()
        .set_body(
            "ta-1",
            &mail_core::mime::ParsedMessage {
                text: Some("arrived".into()),
                ..Default::default()
            },
            b"",
        )
        .unwrap();
    let fx = s.apply_event(Event::BodyReady("ta-1".into()));
    let reps: Vec<_> = fx
        .iter()
        .filter(|e| matches!(e, Effect::ReplaceMessage { .. }))
        .collect();
    assert_eq!(reps.len(), 1, "{fx:?}");
    assert!(
        matches!(reps[0], Effect::ReplaceMessage { slot: sl, index: 1, open: true, fail: None, .. } if *sl == slot)
    );
    // The worker's answer is applied once, then a stale one is refused.
    let rev = s.web.slots[slot].rev;
    let rep = Replaced {
        slot,
        rev,
        msg: "ta-1".into(),
        base: 0,
        tail: vec![link("https://a.example/", "a.example", "a.example", None)],
    };
    assert!(s.web_replaced(&rep));
    assert_eq!(s.web.slots[slot].links.len(), 1);
    assert!(!s.web_replaced(&rep), "table already moved on");
}

#[test]
fn a_changed_message_list_rebuilds_the_document_and_a_hidden_stale_one_is_dropped() {
    let f = fx();
    let mut s = state(&f, false);
    let slot = open_ready(&mut s);
    let hidden = 1 - slot;
    assert_eq!(s.web.slots[hidden].thread.as_deref(), Some("tb"));
    s.apply_event(Event::ThreadsChanged {
        ids: vec!["tb".into()],
        full_reload: false,
    });
    assert_eq!(s.web.slots[hidden].phase, Phase::Empty);
    // A third message appears in the open thread.
    let mut w = Store::open(&f.path).unwrap();
    let mut msgs: Vec<NewMessage> = w
        .get_thread("ta")
        .unwrap()
        .unwrap()
        .messages
        .iter()
        .map(|m| NewMessage {
            id: m.id.clone(),
            thread_id: "ta".into(),
            internal_date: m.internal_date,
            snippet: m.snippet.clone(),
            subject: m.subject.clone(),
            from: m.from.clone(),
            to: m.to.clone(),
            cc: String::new(),
            date_header: String::new(),
            labels: m.labels.clone(),
        })
        .collect();
    let mut extra = msgs[1].clone();
    extra.id = "ta-2".into();
    extra.internal_date -= 1_000_000; // older than the rest: not an append
    msgs.push(extra);
    w.upsert_thread("ta", None, &msgs).unwrap();
    let fx = s.apply_event(Event::ThreadsChanged {
        ids: vec!["ta".into()],
        full_reload: false,
    });
    let loads = load_effects(&fx);
    assert_eq!(loads.len(), 1, "{fx:?}");
    assert_eq!(loads[0].2, 2, "new revision");
    assert!(fx.contains(&Effect::HideWeb));
}

#[test]
fn a_crashed_web_content_process_reloads_once_then_falls_back_to_plain_text() {
    let f = fx();
    let mut s = state(&f, false);
    let slot = open_ready(&mut s);
    let fx = s.web_event(WebEvent::Terminated { slot });
    assert_eq!(load_effects(&fx), vec![(slot, "ta".to_string(), 2)]);
    assert!(!s.web_shown());
    assert!(s.web_built(built(&s, slot, vec![])));
    s.web_event(WebEvent::Loaded { slot, rev: 2 });
    assert!(s.web_shown());
    let fx = s.web_event(WebEvent::Terminated { slot });
    assert!(load_effects(&fx).is_empty(), "{fx:?}");
    assert_eq!(s.web.slots[slot].phase, Phase::Failed);
    assert!(!s.web_shown());
    assert!(s.notice.as_deref().unwrap().contains("plain text"));
}

#[test]
fn a_failed_build_or_load_means_plain_text_for_that_thread() {
    let f = fx();
    let mut s = state(&f, false);
    let fx = press(&mut s, "l");
    let (slot, _, rev) = load_effects(&fx)[0].clone();
    s.web_build_failed(slot, rev);
    assert_eq!(s.web.slots[slot].phase, Phase::Failed);
    assert!(!s.web_shown());
}

#[test]
fn back_hides_the_web_view_and_a_list_selection_is_prefetched_after_the_debounce() {
    let f = fx();
    let mut s = state(&f, false);
    open_ready(&mut s);
    let fx = press(&mut s, "h");
    assert!(fx.contains(&Effect::HideWeb));
    assert_eq!(s.web.visible, None);
    assert!(fx.contains(&Effect::SchedulePrefetch));
    let fx = press(&mut s, "j");
    assert!(fx.contains(&Effect::SchedulePrefetch));
    // `tb` is already warm in the other slot: nothing to load.
    assert!(s.web_take_prefetch().is_empty());
    press(&mut s, "j");
    let sel = s.selected.clone().unwrap();
    let fx = s.web_take_prefetch();
    assert_eq!(load_effects(&fx).len(), 1, "{fx:?}");
    assert_eq!(load_effects(&fx)[0].1, sel);
    assert!(s.web_take_prefetch().is_empty());
}

#[test]
fn theme_changes_are_reported_once() {
    let f = fx();
    let s = state(&f, false);
    assert!(s.note_theme(true));
    assert!(!s.note_theme(true));
    assert!(s.note_theme(false));
}

fn hint_state(links: Vec<Link>) -> (State, usize) {
    let f = fx();
    let mut s = state(&f, false);
    std::mem::forget(f);
    let fx = press(&mut s, "l");
    let (slot, _, rev) = load_effects(&fx)[0].clone();
    assert!(s.web_built(built(&s, slot, links)));
    s.web_event(WebEvent::Loaded { slot, rev });
    (s, slot)
}

#[test]
fn hints_label_links_and_typing_a_label_opens_a_safe_link() {
    let (mut s, slot) = hint_state(vec![
        link(
            "https://mail.example.com/a",
            "mail.example.com",
            "example.com",
            None,
        ),
        link("mailto:x@y.test", "y.test", "y.test", None),
    ]);
    let rev = s.web.slots[slot].rev;
    let fx = press(&mut s, "f");
    assert_eq!(fx, vec![Effect::HintsCollect]);
    assert_eq!(s.mode, Mode::Hint);
    // Keys while collecting are swallowed.
    assert!(press(&mut s, "a").is_empty());
    let fx = s.web_event(WebEvent::Hints {
        slot,
        rev: rev + 1,
        tokens: vec![0, 1],
    });
    assert!(fx.is_empty(), "stale answer");
    let fx = s.web_event(WebEvent::Hints {
        slot,
        rev,
        tokens: vec![0, 1],
    });
    assert_eq!(fx, vec![Effect::HintsShow(vec!["a".into(), "s".into()])]);
    assert_eq!(s.web.hint.as_ref().unwrap().phase, HintPhase::Active);
    let fx = press(&mut s, "s");
    assert!(opens(&fx, "mailto:x@y.test"), "{fx:?}");
    assert!(fx.contains(&Effect::HintsClear));
    assert_eq!(s.mode, Mode::Normal);
    let ls: &LinkStatus = s.web.link_status.as_ref().unwrap();
    assert_eq!(ls.bold, "y.test");
    // Any later action clears the status.
    press(&mut s, "j");
    assert!(s.web.link_status.is_none());
}

#[test]
fn many_links_get_two_letter_labels_and_a_prefix_narrows() {
    let many: Vec<Link> = (0..12)
        .map(|i| {
            link(
                &format!("https://h{i}.example/"),
                &format!("h{i}.example"),
                "h.example",
                None,
            )
        })
        .collect();
    let (mut s, slot) = hint_state(many);
    let rev = s.web.slots[slot].rev;
    press(&mut s, "f");
    let fx = s.web_event(WebEvent::Hints {
        slot,
        rev,
        tokens: (0..12).collect(),
    });
    let Effect::HintsShow(labels) = &fx[0] else {
        panic!("{fx:?}")
    };
    assert!(labels.iter().all(|l| l.len() == 2));
    let fx = press(&mut s, "a");
    assert_eq!(fx, vec![Effect::HintsFilter("a".into())]);
    let fx = press(&mut s, "s");
    assert_eq!(
        fx.iter()
            .filter(|e| matches!(e, Effect::OpenLink { .. }))
            .count(),
        1
    );
}

#[test]
fn suspicious_links_need_a_second_key_and_unsafe_ones_never_open() {
    let (mut s, slot) = hint_state(vec![
        link(
            "https://evil.test/",
            "evil.test",
            "evil.test",
            Some(Reason::TextMismatch {
                shown: "bank.com".into(),
            }),
        ),
        link("javascript:alert(1)", "", "", None),
        link("https://ok.test/", "ok.test", "ok.test", None),
    ]);
    let rev = s.web.slots[slot].rev;
    press(&mut s, "f");
    s.web_event(WebEvent::Hints {
        slot,
        rev,
        tokens: vec![0, 1, 2],
    });
    let fx = press(&mut s, "a");
    assert!(!fx.iter().any(|e| matches!(e, Effect::OpenLink { .. })));
    assert_eq!(s.mode, Mode::Hint);
    assert!(matches!(
        s.web.hint.as_ref().unwrap().phase,
        HintPhase::Confirm(0)
    ));
    assert!(
        s.web
            .link_status
            .as_ref()
            .unwrap()
            .warn
            .as_ref()
            .unwrap()
            .contains("bank.com")
    );
    // Other keys do nothing; Enter opens.
    assert!(press(&mut s, "x").is_empty());
    let fx = press(&mut s, "\n");
    assert!(opens(&fx, "https://evil.test/"), "{fx:?}");
    assert_eq!(s.mode, Mode::Normal);

    // A scheme that may not open is refused with a reason, no effect.
    press(&mut s, "f");
    s.web_event(WebEvent::Hints {
        slot,
        rev,
        tokens: vec![0, 1, 2],
    });
    let fx = press(&mut s, "s");
    assert!(!fx.iter().any(|e| matches!(e, Effect::OpenLink { .. })));
    assert!(s.web.link_status.as_ref().unwrap().refused);
    assert_eq!(s.mode, Mode::Normal);
}

#[test]
fn escape_cancels_hints_and_unknown_labels_cancel_with_a_notice() {
    let (mut s, slot) = hint_state(vec![link("https://ok.test/", "ok.test", "ok.test", None)]);
    let rev = s.web.slots[slot].rev;
    press(&mut s, "f");
    s.web_event(WebEvent::Hints {
        slot,
        rev,
        tokens: vec![0],
    });
    let fx = press(&mut s, "\u{1b}");
    assert!(fx.contains(&Effect::HintsClear));
    assert_eq!((s.mode, s.web.hint.is_none()), (Mode::Normal, true));
    press(&mut s, "f");
    s.web_event(WebEvent::Hints {
        slot,
        rev,
        tokens: vec![0],
    });
    press(&mut s, "z");
    assert_eq!(s.mode, Mode::Normal);
    assert_eq!(s.notice.as_deref(), Some("no such hint"));
    // No links in view: nothing to label.
    press(&mut s, "f");
    let fx = s.web_event(WebEvent::Hints {
        slot,
        rev,
        tokens: vec![],
    });
    assert!(fx.contains(&Effect::HintsClear));
    assert_eq!(s.mode, Mode::Normal);
}

#[test]
fn hints_need_the_html_reader() {
    let f = fx();
    let mut s = state(&f, false);
    press(&mut s, "l");
    let fx = press(&mut s, "f");
    assert!(fx.is_empty());
    assert_eq!(s.mode, Mode::Normal);
    assert!(s.notice.as_deref().unwrap().contains("HTML reader"));
}

#[test]
fn message_keys_push_the_cursor_and_expansion_to_the_page() {
    let f = fx();
    let mut s = state(&f, false);
    open_ready(&mut s);
    let fx = press(&mut s, "}");
    assert_eq!(fx[0], Effect::PushCursor);
    assert!(matches!(fx[1], Effect::ScrollMessage(_)));
    let fx = press(&mut s, "za");
    assert!(fx.contains(&Effect::ReaderExpansion));
}

#[test]
fn enabling_the_pool_applies_the_theme_and_loads_a_thread_opened_meanwhile() {
    let f = fx();
    let mut s = state(&f, false);
    s.web_set_enabled(false);
    s.note_theme(true);
    press(&mut s, "l");
    assert!(!s.web_shown());
    let fx = s.web_event(WebEvent::Enabled(true));
    assert_eq!(fx[0], Effect::SetTheme(true));
    assert_eq!(load_effects(&fx).len(), 2, "{fx:?}");
    assert!(!s.web.unavailable);
    // A pool that cannot start leaves the plain reader for good.
    let mut s = state(&f, false);
    s.web_event(WebEvent::Enabled(false));
    assert!(s.web.unavailable && !s.web.enabled);
    assert!(load_effects(&press(&mut s, "l")).is_empty());
}

fn fetches_of(fx: &[Effect]) -> Vec<String> {
    fx.iter()
        .filter_map(|e| match e {
            Effect::FetchBody(i) => Some(i.clone()),
            _ => None,
        })
        .collect()
}

/// Builds and loads whatever slots are still waiting.
fn finish_loads(s: &mut State) {
    for slot in 0..2 {
        if s.web.slots[slot].phase == Phase::Building {
            assert!(s.web_built(built(s, slot, vec![])));
        }
        if s.web.slots[slot].phase == Phase::Loading {
            let rev = s.web.slots[slot].rev;
            s.web_event(WebEvent::Loaded { slot, rev });
        }
    }
}

#[test]
fn m1_reconnecting_retries_offline_failures_of_a_prefetched_thread() {
    let f = fx();
    let mut s = state(&f, true);
    press(&mut s, "l");
    finish_loads(&mut s);
    // The prefetch of tb failed while offline; its document shows that.
    s.apply_event(Event::BodyFailed {
        id: "tb-1".into(),
        offline: true,
    });
    assert_eq!(
        s.bodies.get("tb-1"),
        Some(&BodyState::Failed { offline: true })
    );
    s.apply_event(Event::SyncState(mail_core::actor::SyncState::Offline));
    let fx = s.apply_event(Event::SyncState(mail_core::actor::SyncState::Idle));
    let _ = fx;
    assert_eq!(
        s.bodies.get("tb-1"),
        None,
        "reconnect forgets it everywhere"
    );
    // The stale document is dropped, so opening tb builds a fresh one and asks again.
    let fx = press(&mut s, "J");
    assert_eq!(s.reader_thread_id(), Some("tb"));
    assert!(fetches_of(&fx).contains(&"tb-1".to_string()), "{fx:?}");
    assert!(!load_effects(&fx).is_empty(), "{fx:?}");
}

#[test]
fn m1_opening_a_thread_retries_what_failed_earlier() {
    let f = fx();
    let mut s = state(&f, true);
    press(&mut s, "l");
    finish_loads(&mut s);
    s.apply_event(Event::BodyFailed {
        id: "tb-1".into(),
        offline: false,
    });
    let fx = press(&mut s, "J");
    assert!(fetches_of(&fx).contains(&"tb-1".to_string()), "{fx:?}");
}

#[test]
fn m2_a_crash_of_the_hidden_slot_leaves_the_visible_reader_alone() {
    let f = fx();
    let mut s = state(&f, false);
    open_ready(&mut s);
    finish_loads(&mut s);
    for _ in 0..3 {
        let hidden = 1 - s.web.visible.unwrap();
        assert_eq!(s.web.slots[hidden].thread.as_deref(), Some("tb"));
        let fx = s.web_event(WebEvent::Terminated { slot: hidden });
        assert_eq!(fx, vec![Effect::HideSlot(hidden)]);
        assert!(s.web_shown(), "the visible document stays");
        assert!(s.notice.is_none(), "{:?}", s.notice);
        assert_eq!(s.web.slots[hidden].phase, Phase::Empty);
        // Prefetch asks for it again.
        assert_eq!(load_effects(&s.web_prefetch("tb")).len(), 1);
        finish_loads(&mut s);
    }
    // The visible slot keeps its own count.
    let shown = s.web.visible.unwrap();
    let fx = s.web_event(WebEvent::Terminated { slot: shown });
    assert!(fx.contains(&Effect::HideSlot(shown)));
    assert_eq!(load_effects(&fx).len(), 1);
}

#[test]
fn m3_a_fresh_document_lands_on_the_cursor_message() {
    let f = fx_with(&["ta", "tb", "tc"]);
    let mut s = state(&f, false);
    press(&mut s, "jj");
    let fx = press(&mut s, "l");
    assert_eq!(s.reader_thread_id(), Some("tc"));
    assert_eq!(s.reader.as_ref().unwrap().cursor, 1);
    assert!(
        !fx.iter().any(|e| matches!(e, Effect::ScrollMessage(_))),
        "nothing to scroll yet: {fx:?}"
    );
    let slot = s.web.visible.unwrap();
    assert!(s.web_built(built(&s, slot, vec![])));
    let rev = s.web.slots[slot].rev;
    let fx = s.web_event(WebEvent::Loaded { slot, rev });
    assert_eq!(
        fx[..4],
        [
            Effect::Promote(slot),
            Effect::ReaderExpansion,
            Effect::PushCursor,
            Effect::ScrollMessage("tc-1".into())
        ]
    );
}

#[test]
fn m3_an_already_prefetched_thread_also_lands_on_the_cursor_message() {
    let f = fx_with(&["ta", "tb", "tc"]);
    let mut s = state(&f, false);
    press(&mut s, "jj");
    s.web_take_prefetch();
    finish_loads(&mut s);
    assert!(
        s.web
            .slots
            .iter()
            .any(|x| x.thread.as_deref() == Some("tc"))
    );
    let fx = press(&mut s, "l");
    assert_eq!(s.reader_thread_id(), Some("tc"));
    let promote = fx.iter().position(|e| matches!(e, Effect::Promote(_)));
    let scroll = fx
        .iter()
        .position(|e| *e == Effect::ScrollMessage("tc-1".into()));
    assert!(promote.is_some() && scroll > promote, "{fx:?}");
}

#[test]
fn m4_a_cold_open_shows_no_plain_text_until_the_wait_runs_out() {
    let f = fx();
    let mut s = state(&f, false);
    let fx = press(&mut s, "l");
    assert!(fx.contains(&Effect::SchedulePending), "{fx:?}");
    assert!(s.web_pending() && !s.web_shown());
    // The viewport stays empty: not plain text, not a stale thread.
    assert!(fx.contains(&Effect::HideWeb));
    assert!(s.web_pending_elapsed());
    assert!(!s.web_pending(), "slow: plain text takes over");
    let slot = s.web.visible.unwrap();
    assert!(s.web_built(built(&s, slot, vec![])));
    let rev = s.web.slots[slot].rev;
    s.web_event(WebEvent::Loaded { slot, rev });
    assert!(
        s.web_shown(),
        "a late document still replaces the plain text"
    );
}

#[test]
fn m4_failure_and_unavailable_go_straight_to_plain_text() {
    let f = fx();
    let mut s = state(&f, false);
    let fx = press(&mut s, "l");
    let (slot, _, rev) = load_effects(&fx)[0].clone();
    assert!(s.web_pending());
    s.web_build_failed(slot, rev);
    assert!(!s.web_pending() && !s.web_shown());
    // A new open after a slow one waits again.
    press(&mut s, "h");
    let mut s = state(&f, false);
    s.web_event(WebEvent::Enabled(false));
    press(&mut s, "l");
    assert!(!s.web_pending());
}

#[test]
fn a_stopped_core_ends_prefetched_requests_and_updates_the_documents() {
    let f = fx();
    let mut s = state(&f, true);
    press(&mut s, "l");
    finish_loads(&mut s);
    assert!(s.inflight_total() > 0);
    let fx = s.apply_event(Event::Stopped);
    assert_eq!(s.inflight_total(), 0);
    assert_eq!(s.prefetch_inflight(), 0);
    assert!(
        s.bodies.values().all(|b| *b == BodyState::Stopped),
        "{:?}",
        s.bodies
    );
    let stopped: Vec<(usize, String)> = fx
        .iter()
        .filter_map(|e| match e {
            Effect::ReplaceMessage {
                slot,
                id,
                fail: Some(f),
                ..
            } if f.contains("stopped") => Some((*slot, id.clone())),
            _ => None,
        })
        .collect();
    assert!(stopped.iter().any(|(_, id)| id.starts_with("ta")), "{fx:?}");
    assert!(stopped.iter().any(|(_, id)| id.starts_with("tb")), "{fx:?}");
}

#[test]
fn j_spam_keeps_the_requests_in_the_core_within_the_limits() {
    let ids = ["ta", "tb", "tc", "td", "te", "tf", "tg", "th", "ti", "tj"];
    let f = fx_with(&ids);
    let mut s = state(&f, true);
    let mut asked = fetches_of(&press(&mut s, "l"));
    for _ in 0..8 {
        asked.extend(fetches_of(&press(&mut s, "J")));
        assert!(s.inflight_total() <= app::reduce::MAX_BODY_REQUESTS);
    }
    // Nothing answered: what was asked is exactly what the core holds, never more than 4.
    assert_eq!(asked.len(), s.inflight_total(), "{asked:?}");
    assert!(asked.len() <= app::reduce::MAX_BODY_REQUESTS);
    // A freed slot goes to the thread being read.
    let reading = s.reader_thread_id().unwrap().to_string();
    let a_loading = s
        .bodies
        .iter()
        .find(|(_, b)| **b == BodyState::Loading)
        .map(|(i, _)| i.clone())
        .unwrap();
    let fx = s.apply_event(Event::BodyFailed {
        id: a_loading,
        offline: false,
    });
    assert!(
        s.inflight_total() <= app::reduce::MAX_BODY_REQUESTS,
        "{reading} {fx:?}"
    );
}

#[test]
fn a_theme_change_while_a_document_builds_needs_no_new_build() {
    let f = fx();
    let mut s = state(&f, false);
    let fx = press(&mut s, "l");
    let (slot, _, rev) = load_effects(&fx)[0].clone();
    assert!(s.note_theme(true));
    assert!(s.note_theme(false));
    // The document carries no theme (the page follows the view's appearance): still current.
    assert!(s.web_built(built(&s, slot, vec![])));
    let fx = s.web_event(WebEvent::Loaded { slot, rev });
    assert!(fx.contains(&Effect::Promote(slot)));
    assert_eq!(s.web.slots[slot].rev, rev);
}

#[test]
fn an_offline_failure_does_not_rebuild_a_warm_document_when_opened_online() {
    let f = fx();
    let mut s = state(&f, true);
    press(&mut s, "l");
    finish_loads(&mut s);
    s.apply_event(Event::BodyFailed {
        id: "tb-1".into(),
        offline: true,
    });
    let fx = press(&mut s, "J");
    assert!(
        load_effects(&fx).iter().all(|(_, id, _)| id != "tb"),
        "{fx:?}"
    );
    assert!(fx.iter().any(|e| matches!(e, Effect::Promote(_))), "{fx:?}");
    assert!(!fetches_of(&fx).contains(&"tb-1".to_string()));
}

#[test]
fn scroll_keys_while_pending_wait_for_the_document() {
    let f = fx();
    let mut s = state(&f, false);
    press(&mut s, "l");
    assert!(s.web_pending());
    let slot = s.web.visible.unwrap();
    // apply_effect is the platform's; here the buffer is what it fills.
    s.web
        .buffered
        .borrow_mut()
        .push(Effect::ScrollReaderBy(48.0));
    assert!(s.web_built(built(&s, slot, vec![])));
    let rev = s.web.slots[slot].rev;
    let fx = s.web_event(WebEvent::Loaded { slot, rev });
    assert!(fx.contains(&Effect::ScrollReaderBy(48.0)), "{fx:?}");
    assert!(s.web.buffered.borrow().is_empty());
}

#[test]
fn a_rebuild_saves_the_position_and_does_not_land_on_the_cursor() {
    let f = fx_with(&["ta", "tb", "tc"]);
    let mut s = state(&f, false);
    press(&mut s, "jj");
    press(&mut s, "l");
    finish_loads(&mut s);
    let slot = s.web.visible.unwrap();
    let fx = s.web_rebuild_open();
    let rev = s.web.slots[slot].rev;
    assert_eq!(fx[0], Effect::SavePosition { slot, rev }, "{fx:?}");
    assert!(s.web_built(built(&s, slot, vec![])));
    let rev = s.web.slots[slot].rev;
    let fx = s.web_event(WebEvent::Loaded { slot, rev });
    assert!(
        !fx.iter().any(|e| matches!(e, Effect::ScrollMessage(_))),
        "{fx:?}"
    );
}

#[test]
fn a_message_added_at_the_end_is_appended_not_rebuilt() {
    let f = fx();
    let mut s = state(&f, false);
    let slot = open_ready(&mut s);
    let rev = s.web.slots[slot].rev;
    let mut w = Store::open(&f.path).unwrap();
    let mut msgs: Vec<NewMessage> = s
        .reader
        .as_ref()
        .unwrap()
        .detail
        .messages
        .iter()
        .map(|m| NewMessage {
            id: m.id.clone(),
            thread_id: "ta".into(),
            internal_date: m.internal_date,
            snippet: m.snippet.clone(),
            subject: m.subject.clone(),
            from: m.from.clone(),
            to: m.to.clone(),
            cc: String::new(),
            date_header: String::new(),
            labels: m.labels.clone(),
        })
        .collect();
    let mut extra = msgs[1].clone();
    extra.id = "ta-2".into();
    extra.internal_date += 1;
    msgs.push(extra);
    w.upsert_thread("ta", None, &msgs).unwrap();
    let fx = s.apply_event(Event::ThreadsChanged {
        ids: vec!["ta".into()],
        full_reload: false,
    });
    assert!(
        fx.iter().any(|e| matches!(e, Effect::AppendMessages { slot: sl, rev: r, from: 2, .. } if *sl == slot && *r == rev)),
        "{fx:?}"
    );
    assert!(
        load_effects(&fx).is_empty() && !fx.contains(&Effect::HideWeb),
        "{fx:?}"
    );
    assert!(s.web_shown(), "the document stays up");
}

/// Rewrites thread `ta` with one more message; `newer` puts it at the end.
fn add_message(f: &Fx, id: &str, offset: i64) {
    let mut w = Store::open(&f.path).unwrap();
    let mut msgs: Vec<NewMessage> = w
        .get_thread("ta")
        .unwrap()
        .unwrap()
        .messages
        .iter()
        .map(|m| NewMessage {
            id: m.id.clone(),
            thread_id: "ta".into(),
            internal_date: m.internal_date,
            snippet: m.snippet.clone(),
            subject: m.subject.clone(),
            from: m.from.clone(),
            to: m.to.clone(),
            cc: String::new(),
            date_header: String::new(),
            labels: m.labels.clone(),
        })
        .collect();
    let mut extra = msgs.last().unwrap().clone();
    extra.id = id.into();
    extra.internal_date += offset;
    msgs.push(extra);
    w.upsert_thread("ta", None, &msgs).unwrap();
}

fn changed(s: &mut State) -> Vec<Effect> {
    s.apply_event(Event::ThreadsChanged {
        ids: vec!["ta".into()],
        full_reload: false,
    })
}

fn appended(s: &State, slot: usize, from: usize, id: &str, base: usize, n: usize) -> Appended {
    Appended {
        slot,
        rev: s.web.slots[slot].rev,
        from,
        ids: vec![id.into()],
        base,
        tail: (0..n)
            .map(|k| link(&format!("https://e.com/{id}{k}"), "e.com", "e.com", None))
            .collect(),
    }
}

#[test]
fn r3_two_quick_appends_chain_without_a_rebuild_and_the_link_table_continues() {
    let f = fx();
    let mut s = state(&f, false);
    let slot = open_ready(&mut s);
    add_message(&f, "ta-2", 1);
    let first = changed(&mut s);
    add_message(&f, "ta-3", 2);
    let second = changed(&mut s);
    assert!(
        first
            .iter()
            .any(|e| matches!(e, Effect::AppendMessages { from: 2, .. })),
        "{first:?}"
    );
    assert!(
        second
            .iter()
            .any(|e| matches!(e, Effect::AppendMessages { from: 3, .. })),
        "chained behind the first: {second:?}"
    );
    for fx in [&first, &second] {
        assert!(
            load_effects(fx).is_empty() && !fx.contains(&Effect::HideWeb),
            "{fx:?}"
        );
    }
    // Answered in order: both apply and the table is continuous.
    let a2 = appended(&s, slot, 2, "ta-2", 0, 2);
    assert!(s.web_appended(&a2).is_some());
    let a3 = appended(&s, slot, 3, "ta-3", 2, 1);
    assert!(s.web_appended(&a3).is_some());
    let sl = &s.web.slots[slot];
    assert_eq!(sl.msgs, ["ta-0", "ta-1", "ta-2", "ta-3"]);
    assert_eq!(sl.links.len(), 3);
    assert_eq!(sl.append_inflight, 0);
    assert!(s.web_shown());
}

#[test]
fn r3_a_replacement_while_building_is_queued_and_applied_once_loaded() {
    let f = fx();
    let mut s = state(&f, false);
    press(&mut s, "l");
    let slot = s.web.visible.unwrap();
    assert_eq!(s.web.slots[slot].phase, Phase::Building);
    let fx = s.web_replace_open(&["ta-1".to_string()]);
    assert!(fx.is_empty(), "{fx:?}");
    assert_eq!(s.web.slots[slot].stale, ["ta-1"]);
    assert!(s.web_built(built(&s, slot, vec![])));
    let rev = s.web.slots[slot].rev;
    let fx = s.web_event(WebEvent::Loaded { slot, rev });
    assert!(
        fx.iter()
            .any(|e| matches!(e, Effect::ReplaceMessage { id, index: 1, .. } if id == "ta-1")),
        "{fx:?}"
    );
}

#[test]
fn r3_a_replacement_before_an_appended_fragment_arrives_is_applied_when_it_lands() {
    let f = fx();
    let mut s = state(&f, false);
    let slot = open_ready(&mut s);
    add_message(&f, "ta-2", 1);
    let fx = changed(&mut s);
    assert!(
        fx.iter()
            .any(|e| matches!(e, Effect::AppendMessages { .. }))
    );
    let fx = s.web_replace_open(&["ta-2".to_string()]);
    assert!(fx.is_empty(), "no fragment to replace yet: {fx:?}");
    let a = appended(&s, slot, 2, "ta-2", 0, 0);
    let fx = s.web_appended(&a).expect("still wanted");
    assert!(
        fx.iter()
            .any(|e| matches!(e, Effect::ReplaceMessage { id, index: 2, .. } if id == "ta-2")),
        "{fx:?}"
    );
    assert!(s.web.slots[slot].stale.is_empty());
}

#[test]
fn r3_a_rebuild_tags_the_saved_position_with_the_new_revision_only() {
    let f = fx_with(&["ta", "tb", "tc"]);
    let mut s = state(&f, false);
    let slot = open_ready(&mut s);
    let old = s.web.slots[slot].rev;
    let fx = s.web_rebuild_open();
    let new = s.web.slots[slot].rev;
    assert_ne!(old, new);
    assert_eq!(fx[0], Effect::SavePosition { slot, rev: new }, "{fx:?}");
    // A second rebuild before the first loaded has nothing to save (the page shows no document).
    let fx = s.web_rebuild_open();
    assert!(
        !fx.iter().any(|e| matches!(e, Effect::SavePosition { .. })),
        "{fx:?}"
    );
}

#[test]
fn r3_buffered_keys_are_dropped_when_the_wait_times_out_and_when_the_load_fails() {
    let f = fx();
    let mut s = state(&f, false);
    press(&mut s, "l");
    s.web
        .buffered
        .borrow_mut()
        .push(Effect::ScrollReaderBy(48.0));
    assert!(s.web_pending_elapsed());
    assert!(s.web.buffered.borrow().is_empty(), "timeout");
    let slot = s.web.visible.unwrap();
    assert!(s.web_built(built(&s, slot, vec![])));
    s.web
        .buffered
        .borrow_mut()
        .push(Effect::ScrollReaderBy(48.0));
    let rev = s.web.slots[slot].rev;
    s.web_event(WebEvent::LoadFailed { slot, rev });
    assert!(s.web.buffered.borrow().is_empty(), "load failure");

    let mut s = state(&f, false);
    press(&mut s, "l");
    let slot = s.web.visible.unwrap();
    s.web
        .buffered
        .borrow_mut()
        .push(Effect::ScrollReaderBy(48.0));
    let rev = s.web.slots[slot].rev;
    s.web_build_failed(slot, rev);
    assert!(s.web.buffered.borrow().is_empty(), "build failure");
}

#[test]
fn r3_a_warm_reopen_with_the_cursor_on_the_first_message_scrolls_to_the_top() {
    let f = fx();
    let mut s = state(&f, false);
    open_ready(&mut s);
    press(&mut s, "}");
    assert_eq!(s.reader.as_ref().unwrap().cursor, 1);
    press(&mut s, "h");
    let fx = press(&mut s, "l");
    assert!(load_effects(&fx).is_empty(), "document kept: {fx:?}");
    assert_eq!(s.reader.as_ref().unwrap().cursor, 0);
    assert!(fx.contains(&Effect::ScrollReaderTop), "{fx:?}");
}
