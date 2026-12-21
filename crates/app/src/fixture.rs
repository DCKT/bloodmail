//! Deterministic fixture mailbox written through mail-core's own `Store` writer API.
//!
//! Fixed threads for tests: `t00002` is one very long unread message; `t00000` has three messages (the last unread, the middle one without
//! a stored body), `t00001` is an unread HTML-only message whose stored markup must never be
//! shown. Everything else comes from a seeded generator.

use std::path::Path;

use mail_core::Result;
use mail_core::gmail::Label;
use mail_core::mime::ParsedMessage;
use mail_core::store::{NewMessage, Store};

const NAMES: [&str; 24] = [
    "Ada Lovelace",
    "Linus Torvalds",
    "Grace Hopper",
    "Alan Turing",
    "Margaret Hamilton",
    "Dennis Ritchie",
    "Barbara Liskov",
    "Ken Thompson",
    "Edsger Dijkstra",
    "Donald Knuth",
    "Radia Perlman",
    "Tim Berners-Lee",
    "Katherine Johnson",
    "Claude Shannon",
    "Hedy Lamarr",
    "John McCarthy",
    "Frances Allen",
    "Brian Kernighan",
    "Leslie Lamport",
    "Shafi Goldwasser",
    "Niklaus Wirth",
    "Anita Borg",
    "Guido van Rossum",
    "Yukihiro Matsumoto",
];
const SUBJECTS: [&str; 16] = [
    "Weekly sync notes",
    "Invoice overdue",
    "Re: design review",
    "Lunch on Thursday?",
    "Your build failed",
    "Quarterly planning",
    "Security alert for your account",
    "Re: Re: travel plans",
    "Photos from the weekend",
    "Contract draft v3",
    "Standup moved to 10:15",
    "Welcome aboard",
    "Question about the API",
    "Meeting recording is ready",
    "Reminder: renew your domain",
    "Feedback on the proposal",
];
const SENTENCES: [&str; 10] = [
    "Thanks for the quick turnaround on this, it really helps.",
    "I looked at the numbers again and the trend holds for the last three weeks.",
    "Could you send the updated draft before the end of the day?",
    "We should probably split this into two smaller changes.",
    "The build is green again after the cache was cleared.",
    "Let me know if Thursday still works for everyone involved.",
    "I attached the notes from the call, nothing surprising in there.",
    "There is one open question about how retries should behave.",
    "Happy to pair on this tomorrow morning if that is easier.",
    "Please ignore my previous message, the link was wrong.",
];

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn paragraph(rng: &mut Rng, sentences: usize) -> String {
    (0..sentences)
        .map(|_| SENTENCES[rng.below(SENTENCES.len())])
        .collect::<Vec<_>>()
        .join(" ")
}

fn address(name: &str) -> String {
    let handle: String = name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '.' })
        .collect();
    format!("{name} <{handle}@example.com>")
}

struct Msg {
    id: String,
    date: i64,
    from: String,
    unread: bool,
    inbox: bool,
    /// None: no stored body.
    body: Option<(Option<String>, Option<String>)>,
    snippet: String,
}

fn put_thread(store: &mut Store, id: &str, subject: &str, msgs: Vec<Msg>) -> Result<()> {
    let new: Vec<NewMessage> = msgs
        .iter()
        .map(|m| {
            let mut labels = vec![if m.inbox { "INBOX" } else { "SENT" }.to_string()];
            if m.unread {
                labels.push("UNREAD".into());
            }
            NewMessage {
                id: m.id.clone(),
                thread_id: id.into(),
                internal_date: m.date,
                snippet: m.snippet.clone(),
                subject: subject.into(),
                from: m.from.clone(),
                to: "Me <me@example.com>".into(),
                cc: String::new(),
                date_header: String::new(),
                labels,
            }
        })
        .collect();
    store.upsert_thread(id, None, &new)?;
    for m in msgs {
        if let Some((text, html)) = m.body {
            let parsed = ParsedMessage {
                text,
                html,
                attachment_names: vec![],
            };
            store.set_body(&m.id, &parsed, b"")?;
        }
    }
    Ok(())
}

/// Writes `threads` inbox threads (plus a few non-inbox ones) into a fresh database at `path`.
pub fn generate(path: &Path, threads: usize, now_ms: i64) -> Result<()> {
    generate_spaced(path, threads, now_ms, None)
}

/// Like [`generate`]; `step_ms` spaces the threads evenly instead of with random gaps.
pub fn generate_spaced(
    path: &Path,
    threads: usize,
    now_ms: i64,
    step_ms: Option<i64>,
) -> Result<()> {
    let mut store = Store::open(path)?;
    store.set_account("me@example.com")?;
    store.upsert_labels(&[
        Label {
            id: "INBOX".into(),
            name: "INBOX".into(),
            kind: "system".into(),
        },
        Label {
            id: "UNREAD".into(),
            name: "UNREAD".into(),
            kind: "system".into(),
        },
        Label {
            id: "SENT".into(),
            name: "SENT".into(),
            kind: "system".into(),
        },
        Label {
            id: "STARRED".into(),
            name: "Starred".into(),
            kind: "system".into(),
        },
        Label {
            id: "IMPORTANT".into(),
            name: "Important".into(),
            kind: "system".into(),
        },
        // pickable user labels for the M2 label picker
        Label {
            id: "Label_10".into(),
            name: "Work".into(),
            kind: "user".into(),
        },
        Label {
            id: "Label_11".into(),
            name: "Travel".into(),
            kind: "user".into(),
        },
        Label {
            id: "Label_12".into(),
            name: "Receipts".into(),
            kind: "user".into(),
        },
        Label {
            id: "Label_13".into(),
            name: "Mailing lists".into(),
            kind: "user".into(),
        },
    ])?;
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut t_ms = now_ms - 60_000;
    for i in 0..threads {
        let tid = format!("t{i:05}");
        let (subject, msgs) = match i {
            0 => ("Welcome to rune-mail".to_string(), fixed_first(&tid, t_ms)),
            1 => ("HTML only newsletter".to_string(), fixed_html(&tid, t_ms)),
            2 => ("A long read".to_string(), fixed_long(&tid, t_ms)),
            _ => random_thread(&mut rng, i, t_ms),
        };
        put_thread(&mut store, &tid, &subject, msgs)?;
        let gap = 300_000 + (rng.below(3_000_000) as i64);
        t_ms -= step_ms.unwrap_or(gap);
    }
    // Threads that are not in the inbox must never show up in its list.
    for i in 0..(threads / 50).max(1) {
        let tid = format!("s{i:05}");
        let m = Msg {
            id: format!("{tid}-0"),
            date: now_ms - 1000 - i as i64,
            from: address("Me"),
            unread: false,
            inbox: false,
            body: Some((Some("Sent mail".into()), None)),
            snippet: "Sent mail".into(),
        };
        put_thread(&mut store, &tid, "Sent item", vec![m])?;
    }
    Ok(())
}

fn fixed_first(tid: &str, t: i64) -> Vec<Msg> {
    let mk = |k: usize, name: &str, unread, body: Option<&str>| Msg {
        id: format!("{tid}-{k}"),
        date: t - (2 - k as i64) * 60_000,
        from: address(name),
        unread,
        inbox: true,
        body: body.map(|b| (Some(b.to_string()), None)),
        snippet: body
            .unwrap_or("Snippet of a message whose body is not downloaded")
            .into(),
    };
    vec![
        mk(
            0,
            "Ada Lovelace",
            false,
            Some("First message body.\n\nSecond paragraph of the first message."),
        ),
        mk(1, "Me", false, None),
        mk(
            2,
            "Ada Lovelace",
            true,
            Some("Latest message body, still unread."),
        ),
    ]
}

fn fixed_long(tid: &str, t: i64) -> Vec<Msg> {
    let text: String = (1..=150)
        .map(|n| format!("Line {n} of a message that is much taller than the window."))
        .collect::<Vec<_>>()
        .join("\n");
    vec![Msg {
        id: format!("{tid}-0"),
        date: t,
        from: address("Long Writer"),
        unread: true,
        inbox: true,
        body: Some((Some(text), None)),
        snippet: "Line 1 of a message that is much taller than the window.".into(),
    }]
}

fn fixed_html(tid: &str, t: i64) -> Vec<Msg> {
    vec![Msg {
        id: format!("{tid}-0"),
        date: t,
        from: address("Newsletter Bot"),
        unread: true,
        inbox: true,
        body: Some((
            Some("Plain text rendering of the newsletter.".into()),
            Some("<html><body><p>RAWMARKUP</p><script>alert(1)</script></body></html>".into()),
        )),
        snippet: "Plain text rendering of the newsletter.".into(),
    }]
}

fn random_thread(rng: &mut Rng, i: usize, t: i64) -> (String, Vec<Msg>) {
    let n = match rng.below(10) {
        0..=6 => 1,
        7..=8 => 2 + rng.below(3),
        _ => 5 + rng.below(8),
    };
    // Like real mail: subjects often overflow the list column, every one is unique.
    let subject = if rng.below(10) < 6 {
        format!(
            "{} #{i}: {}",
            SUBJECTS[rng.below(SUBJECTS.len())],
            SUBJECTS[rng.below(SUBJECTS.len())].to_lowercase()
        )
    } else {
        format!("{} #{i}", SUBJECTS[rng.below(SUBJECTS.len())])
    };
    let thread_unread = rng.below(10) < 3;
    let msgs = (0..n)
        .map(|k| {
            let sentences = 2 + rng.below(5);
            let text = paragraph(rng, sentences);
            let roll = rng.below(100);
            let body = match roll {
                0..=4 => None,
                5..=9 => Some((
                    Some(text.clone()),
                    Some(format!("<html><body><p>{text}</p></body></html>")),
                )),
                _ => Some((
                    Some(format!(
                        "{text}\n\n> {}\n> {}",
                        paragraph(rng, 1),
                        paragraph(rng, 1)
                    )),
                    None,
                )),
            };
            Msg {
                id: format!("m{i:05}-{k}"),
                date: t - ((n - 1 - k) as i64) * 3_600_000,
                from: address(&format!(
                    "{} {}",
                    NAMES[rng.below(NAMES.len())],
                    ["Jr.", "Group", "via Calendar", "Notifications"][rng.below(4)]
                )),
                unread: thread_unread && k == n - 1,
                inbox: true,
                body,
                snippet: format!("Re {i}-{k}: {text}").chars().take(140).collect(),
            }
        })
        .collect();
    (subject, msgs)
}

/// Adds one unread inbox thread newer than everything else; returns its id. Used by the
/// offline-mode `:fixture-new-mail` command to simulate a sync landing new mail.
pub fn add_new_mail(path: &Path, now_ms: i64) -> Result<String> {
    add_new_mail_to_store(&mut Store::open(path)?, now_ms)
}

pub(crate) fn add_new_mail_to_store(store: &mut Store, now_ms: i64) -> Result<String> {
    let id = format!("new{now_ms}");
    let m = Msg {
        id: format!("{id}-0"),
        date: now_ms,
        from: address("Fresh Sender"),
        unread: true,
        inbox: true,
        body: Some((Some("Brand new mail.".into()), None)),
        snippet: "Brand new mail.".into(),
    };
    put_thread(store, &id, "Fresh arrival", vec![m])?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_a_readable_mailbox() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("mail.db");
        generate(&p, 60, 1_750_000_000_000).unwrap();
        let ro = Store::open_readonly(&p).unwrap();
        let rows = ro.list_threads("INBOX", 500, None).unwrap();
        assert_eq!(rows.len(), 60);
        assert_eq!(rows[0].id, "t00000");
        assert!(rows.iter().all(|r| !r.id.starts_with('s')));
        let t = ro.get_thread("t00000").unwrap().unwrap();
        assert_eq!(t.messages.len(), 3);
        assert!(t.messages[1].body.is_none());
        let h = ro.get_thread("t00001").unwrap().unwrap();
        assert!(
            h.messages[0]
                .body
                .as_ref()
                .unwrap()
                .html_unsanitized
                .is_some()
        );
        assert!(ro.unread_thread_count("INBOX").unwrap() > 0);
    }
}
