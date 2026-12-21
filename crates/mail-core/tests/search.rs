use mail_core::gmail::Label;
use mail_core::mime::ParsedMessage;
use mail_core::store::{NewMessage, SearchHit, Store};

struct Fixture {
    _dir: tempfile::TempDir,
    writer: Store,
    reader: Store,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("mail.db");
        let writer = Store::open(&db).unwrap();
        let reader = Store::open_readonly(&db).unwrap();
        Self {
            _dir: dir,
            writer,
            reader,
        }
    }

    fn put(&mut self, message: NewMessage) {
        self.writer
            .upsert_thread(&message.thread_id, None, std::slice::from_ref(&message))
            .unwrap();
    }

    fn search(&self, query: &str) -> Vec<SearchHit> {
        self.reader.search(query, 50).unwrap()
    }

    fn ids(&self, query: &str) -> Vec<String> {
        self.search(query)
            .into_iter()
            .map(|hit| hit.thread.id)
            .collect()
    }
}

fn message(id: &str, thread: &str, date: i64, subject: &str, labels: &[&str]) -> NewMessage {
    NewMessage {
        id: id.into(),
        thread_id: thread.into(),
        internal_date: date,
        snippet: format!("preview of {id}"),
        subject: subject.into(),
        from: "Alice <alice@example.org>".into(),
        to: "Bob <bob@example.org>".into(),
        cc: "Carol <carol@example.org>".into(),
        date_header: String::new(),
        labels: labels.iter().map(|label| (*label).into()).collect(),
    }
}

#[test]
fn searches_fields_phrases_and_last_word_prefix() {
    let mut f = Fixture::new();
    f.put(message("m1", "t1", 1, "Quarterly invoice", &["INBOX"]));
    let mut second = message("m2", "t2", 2, "Quarterly budget invoice", &["INBOX"]);
    second.from = "Bob <bob@example.org>".into();
    second.to = "Alice <alice@example.org>".into();
    f.put(second);
    f.put(message("m3", "t3", 3, "Quarterly invoiced", &["INBOX"]));

    assert_eq!(f.ids("from:alice to:carol subject:inv"), ["t3", "t1"]);
    assert_eq!(f.ids("to:bob from:alice"), ["t3", "t1"]);
    assert_eq!(f.ids("to:alice@example.org from:bob@example.org"), ["t2"]);
    assert_eq!(f.ids(r#"subject:"quarterly invoice""#), ["t1"]);
    assert_eq!(f.ids(r#"subject:"quarterly invo""#), Vec::<String>::new());
    assert_eq!(f.ids("subject:quarterly subject:invo"), ["t3", "t2", "t1"]);
    assert_eq!(f.ids("quarterly -subject:invoiced"), ["t2", "t1"]);
}

#[test]
fn matches_every_clause_on_one_message_and_uses_its_date_and_snippet() {
    let mut f = Fixture::new();
    let mut later = message("later", "t1", 40, "unrelated reply", &["INBOX", "STARRED"]);
    later.from = "David <david@example.org>".into();
    f.writer
        .upsert_thread(
            "t1",
            None,
            &[
                message("older", "t1", 10, "meeting report", &["INBOX"]),
                later,
            ],
        )
        .unwrap();
    f.put(message("other", "t2", 20, "meeting memo", &["UNREAD"]));
    f.put(message(
        "third",
        "t3",
        30,
        "meeting report",
        &["INBOX", "STARRED"],
    ));
    assert_eq!(f.ids("subject:meeting is:starred"), ["t3"]);
    assert!(f.ids("from:david meeting").is_empty());
    assert_eq!(f.ids("meeting"), ["t3", "t2", "t1"]);
    let hit = f.search("meeting")[2].clone();
    assert_eq!(hit.thread.last_date, 40);
    assert_eq!(hit.excerpt, "[meeting] report");
    assert_eq!(f.search("label:inbox")[1].excerpt, "preview of third");
    assert_eq!(f.reader.search("meeting", 1).unwrap()[0].thread.id, "t3");
    assert!(f.reader.search("meeting", 0).unwrap().is_empty());
}

#[test]
fn live_labels_and_hidden_folders_are_message_specific() {
    let mut f = Fixture::new();
    f.writer
        .upsert_labels(&[
            Label {
                id: "Label_8".into(),
                name: "Équipe Design".into(),
                kind: "user".into(),
            },
            Label {
                id: "Label_9".into(),
                name: "★".into(),
                kind: "user".into(),
            },
        ])
        .unwrap();
    f.put(message(
        "m1",
        "t1",
        1,
        "invoice",
        &["INBOX", "Label_8", "Label_9"],
    ));
    f.put(message(
        "m2",
        "t2",
        2,
        "invoice",
        &["TRASH", "UNREAD", "Label_8"],
    ));
    f.put(message("m3", "t3", 3, "invoice", &["SPAM", "TRASH"]));
    assert_eq!(f.ids("invoice"), ["t1"]);
    assert_eq!(f.ids("label:trash is:unread"), ["t2"]);
    assert_eq!(f.ids("label:spam label:trash"), ["t3"]);
    assert_eq!(f.ids(r#"label:"ÉQUIPE DESIGN" invoice"#), ["t1"]);
    assert_eq!(f.ids("label:label_8 -is:unread"), ["t1"]);
    assert_eq!(f.ids(r#"label:"★""#), ["t1"]);
    f.writer
        .apply_label_change(
            "m1",
            &["STARRED".into(), "UNREAD".into()],
            &["Label_8".into()],
        )
        .unwrap();
    assert!(f.ids("label:label_8").is_empty());
    assert_eq!(f.ids("is:starred is:unread"), ["t1"]);
    assert_eq!(f.ids("-label:label_8"), ["t1"]);
}

#[test]
fn dates_use_utc_boundaries_and_attachment_reflects_cached_metadata() {
    let mut f = Fixture::new();
    let midnight = 1_704_067_200_000i64;
    f.put(message("old", "t1", midnight - 1, "report", &["INBOX"]));
    f.put(message("at", "t2", midnight, "report", &["INBOX"]));
    f.put(message("later", "t3", midnight + 1, "report", &["INBOX"]));
    f.writer
        .set_body(
            "at",
            &ParsedMessage {
                attachment_names: vec!["file.txt".into()],
                ..Default::default()
            },
            b"",
        )
        .unwrap();
    assert_eq!(f.ids("after:2024-01-01"), ["t3", "t2"]);
    assert_eq!(f.ids("before:2024/01/01"), ["t1"]);
    assert_eq!(f.ids("-after:2024/01/01"), ["t1"]);
    assert_eq!(f.ids("has:attachment report after:2024-01-01"), ["t2"]);
    assert_eq!(f.ids("-has:attachment"), ["t3", "t1"]);
    f.writer.set_empty_body("at").unwrap();
    assert!(f.ids("has:attachment").is_empty());
}

#[test]
fn text_is_escaped_and_bad_filters_fail_closed() {
    let mut f = Fixture::new();
    f.put(message("m1", "t1", 1, "foo-bar and A/C XXX", &["INBOX"]));
    f.put(message("m2", "t2", 2, "unrelated", &["INBOX"]));
    for query in ["foo-bar", "(foo-bar)", "foo-bar AND", "a/c", "foo-bar*"] {
        assert_eq!(f.ids(query), ["t1"], "{query}");
    }
    for query in [
        "",
        "   ",
        "!",
        "foo-bar -",
        "foo-bar subject:",
        "foo-bar from: from:alice",
        "is:read",
        "foo-bar has:file",
        "-label:missing",
        "after:2024-02-30",
        "before:2024/01-01",
        "after:2024-1-01",
        "\"unterminated",
        "subject:\"\"",
        "subject:\"foo\"bar",
        "foo\0bar",
    ] {
        assert!(f.ids(query).is_empty(), "{query}");
    }
    assert_eq!(f.ids("-foo-bar"), ["t2"]);
    assert_eq!(f.search(r#"-"foo bar""#)[0].excerpt, "preview of m2");
    assert!(
        f.ids("foo NOT unrelated").is_empty(),
        "NOT is an ordinary word"
    );
}

#[test]
fn actual_internal_dates_win_over_clamped_or_colliding_index_keys() {
    let mut f = Fixture::new();
    f.put(message("max", "maximum", i64::MAX, "report", &[]));
    f.put(message("high", "high", i64::MAX - 10, "report", &[]));
    f.put(message("early", "early", -10, "report", &[]));
    f.put(message("earlier", "earlier", -20, "report", &[]));
    assert_eq!(f.ids("report"), ["maximum", "high", "early", "earlier"]);
    assert_eq!(
        f.reader.search("report", 1).unwrap()[0].thread.id,
        "maximum"
    );
}
