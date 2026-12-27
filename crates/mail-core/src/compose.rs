//! Message composition. Gmail message ids and Internet Message-IDs are distinct.
use crate::{Error, Result, store::StoredMessage};
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::Utc;
use mail_parser::{AddressList, MessageParser};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct SendId(pub u128);

impl SendId {
    /// The Internet Message-ID used for this send, without angle brackets.
    pub fn message_id(self) -> String {
        format!("{:032x}@rune-mail.local", self.0)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Mailbox {
    pub name: Option<String>,
    pub address: String,
}

impl From<&str> for Mailbox {
    fn from(address: &str) -> Self {
        Self {
            name: None,
            address: address.into(),
        }
    }
}

pub(crate) fn addresses(list: Option<AddressList<'_>>) -> Vec<Mailbox> {
    list.into_iter()
        .flat_map(|l| l.mailboxes())
        .filter_map(|m| {
            Some(Mailbox {
                name: m.name().map(str::to_owned),
                address: m.address()?.into(),
            })
        })
        .collect()
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum DraftKind {
    #[default]
    New,
    Reply {
        thread: String,
        message: String,
    },
    ReplyAll {
        thread: String,
        message: String,
    },
    Forward {
        thread: String,
        message: String,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Draft {
    pub id: String,
    pub kind: DraftKind,
    pub to: Vec<Mailbox>,
    pub cc: Vec<Mailbox>,
    pub bcc: Vec<Mailbox>,
    pub subject: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub formatting: Vec<crate::FormatRange>,
    #[serde(default)]
    pub attachments: Vec<crate::Attachment>,
    /// Unix milliseconds.
    pub updated_at: i64,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
    pub thread_id: Option<String>,
}

impl Default for Draft {
    fn default() -> Self {
        Self {
            id: format!("{:032x}", rand::random::<u128>()),
            kind: DraftKind::New,
            to: vec![],
            cc: vec![],
            bcc: vec![],
            subject: String::new(),
            body: String::new(),
            formatting: vec![],
            attachments: vec![],
            updated_at: Utc::now().timestamp_millis(),
            in_reply_to: None,
            references: vec![],
            thread_id: None,
        }
    }
}

fn prefixed(subject: &str, forward: bool) -> String {
    let prefixes: &[&str] = if forward {
        &["fw", "fwd", "tr", "wg", "rv", "转发"]
    } else {
        &["re", "aw", "sv", "antw", "rép", "答复", "回复"]
    };
    if subject
        .split_once(':')
        .is_some_and(|(p, _)| prefixes.contains(&p.trim().to_lowercase().as_str()))
    {
        subject.into()
    } else {
        format!("{}: {subject}", if forward { "Fwd" } else { "Re" })
    }
}

impl Draft {
    pub fn new() -> Self {
        Self::default()
    }

    /// Supply the original headers from Store::get_raw and all account aliases.
    pub fn reply(m: &StoredMessage, raw: &[u8], own: &[&str]) -> Result<Self> {
        Self::respond(m, raw, own, false)
    }
    pub fn reply_all(m: &StoredMessage, raw: &[u8], own: &[&str]) -> Result<Self> {
        Self::respond(m, raw, own, true)
    }
    fn respond(m: &StoredMessage, raw: &[u8], own: &[&str], all: bool) -> Result<Self> {
        let msg = MessageParser::default()
            .parse_headers(raw)
            .ok_or_else(|| Error::Decode("missing message headers".into()))?;
        let mut seen: HashSet<_> = own.iter().map(|a| a.trim().to_lowercase()).collect();
        let mut unique = |a: &Mailbox| seen.insert(a.address.to_lowercase());
        let mut to = addresses(msg.reply_to().or_else(|| msg.from()));
        to.retain(&mut unique);
        if all || to.is_empty() {
            to.extend(addresses(msg.to()).into_iter().filter(&mut unique))
        }
        let cc = if all {
            addresses(msg.cc()).into_iter().filter(unique).collect()
        } else {
            vec![]
        };
        let name = msg
            .from()
            .and_then(|l| l.first())
            .and_then(|a| a.name().or_else(|| a.address()))
            .unwrap_or(&m.from);
        let text = m
            .body
            .as_ref()
            .and_then(|b| b.text.as_deref())
            .unwrap_or_default();
        let quoted = text
            .lines()
            .map(|l| format!("> {l}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut references: Vec<String> = msg
            .references()
            .or_else(|| msg.in_reply_to())
            .into_iter()
            .flat_map(|v| v.iter())
            .map(String::from)
            .collect();
        if let Some(id) = msg.message_id()
            && !references.iter().any(|r| r == id)
        {
            references.push(id.into())
        }
        let (thread, message) = (m.thread_id.clone(), m.id.clone());
        Ok(Self {
            kind: if all {
                DraftKind::ReplyAll { thread, message }
            } else {
                DraftKind::Reply { thread, message }
            },
            to,
            cc,
            subject: prefixed(&m.subject, false),
            body: format!("\n\nOn {}, {name} wrote:\n{quoted}", m.date_header),
            in_reply_to: msg.message_id().map(String::from),
            references,
            thread_id: Some(m.thread_id.clone()),
            ..Self::new()
        })
    }
    pub fn forward(m: &StoredMessage) -> Self {
        let text = m
            .body
            .as_ref()
            .and_then(|b| b.text.as_deref())
            .unwrap_or_default();
        let cc = if m.cc.is_empty() {
            String::new()
        } else {
            format!("\nCc: {}", m.cc)
        };
        Self {
            kind: DraftKind::Forward {
                thread: m.thread_id.clone(),
                message: m.id.clone(),
            },
            subject: prefixed(&m.subject, true),
            body: format!(
                "\n\n---------- Forwarded message ---------\nFrom: {}\nDate: {}\nSubject: {}\nTo: {}{cc}\n\n{text}",
                m.from, m.date_header, m.subject, m.to
            ),
            ..Self::new()
        }
    }

    pub(crate) fn remote(raw: &[u8], thread: String) -> Result<Self> {
        let msg = MessageParser::default()
            .parse(raw)
            .ok_or_else(|| Error::Decode("invalid remote draft".into()))?;
        let body = msg
            .text_bodies()
            .collect::<Vec<_>>()
            .join("\n")
            .replace("\r\n", "\n");
        let formatting = msg
            .html_body()
            .next()
            .and_then(|part| crate::formatting::recover(&body, &part.text()?))
            .unwrap_or_default();
        Ok(Self {
            attachments: crate::attachment::decode(msg.attachments().map(|part| {
                let name = part
                    .attachment_name()
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| {
                        if part.nested().is_some() {
                            "message.eml".into()
                        } else {
                            "attachment".into()
                        }
                    });
                (name, part)
            }))?,
            to: addresses(msg.to()),
            cc: addresses(msg.cc()),
            bcc: addresses(msg.bcc()),
            subject: msg.subject().unwrap_or_default().into(),
            body,
            formatting,
            in_reply_to: msg.in_reply_to().and_then(|v| v.first()).map(String::from),
            references: msg
                .references()
                .into_iter()
                .flat_map(|v| v.iter())
                .map(String::from)
                .collect(),
            thread_id: Some(thread),
            ..Self::new()
        })
    }
}

fn check(value: &str) -> Result<()> {
    if value.chars().any(char::is_control) {
        return Err(Error::Decode("control character in header".into()));
    }
    Ok(())
}

fn encoded(mut value: &str) -> String {
    let mut words = vec![];
    while !value.is_empty() {
        let n = value.floor_char_boundary(value.len().min(42));
        words.push(format!("=?UTF-8?B?{}?=", STANDARD.encode(&value[..n])));
        value = &value[n..];
    }
    words.join("\r\n ")
}

fn addr(value: &str) -> Result<()> {
    if !value.is_ascii()
        || value.contains([' ', ',', ';', '<', '>', '"', '\\', '(', ')', ':'])
        || !value
            .split_once('@')
            .is_some_and(|(l, r)| !l.is_empty() && !r.is_empty() && !r.contains('@'))
    {
        return Err(Error::Decode("invalid address".into()));
    }
    check(value)
}

fn mailbox(a: &Mailbox) -> Result<String> {
    addr(&a.address)?;
    let Some(name) = &a.name else {
        return Ok(a.address.clone());
    };
    check(name)?;
    let label = if name.is_ascii() && name.len() < 60 {
        format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        encoded(name)
    };
    Ok(format!("{label} <{}>", a.address))
}

fn quoted_printable(body: &str) -> String {
    let mut out = String::new();
    for line in body
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .split_terminator('\n')
    {
        let mut col = 0;
        for (i, b) in line.bytes().enumerate() {
            let literal = matches!(b,33..=60|62..=126) || (b == b' ' && i + 1 < line.len());
            let width = if literal { 1 } else { 3 };
            if col + width > 75 {
                out.push_str("=\r\n");
                col = 0
            }
            if literal {
                out.push(b as char)
            } else {
                out.push_str(&format!("={b:02X}"))
            }
            col += width;
        }
        out.push_str("\r\n");
    }
    out
}

impl Draft {
    pub fn mime(&self, from: &Mailbox) -> Result<String> {
        self.render(from, rand::random(), Utc::now().timestamp_millis())
    }

    /// Validate the small headers without encoding file bytes on the UI thread.
    pub fn validate(&self, from: &Mailbox) -> Result<()> {
        self.headers(from, 0, 0).map(|_| ())
    }

    fn headers(&self, from: &Mailbox, id: u128, at: i64) -> Result<String> {
        crate::attachment::validate(&self.attachments)?;
        if self.formatting.iter().any(|r| !r.valid_for(&self.body)) {
            return Err(Error::Decode("invalid formatting range".into()));
        }
        let date = chrono::DateTime::from_timestamp_millis(at)
            .ok_or_else(|| Error::Decode("invalid date".into()))?
            .to_rfc2822();
        let mut out = format!(
            "From: {}\r\nDate: {date}\r\nMessage-ID: <{}>\r\n",
            mailbox(from)?,
            SendId(id).message_id()
        );
        for (key, list) in [("To", &self.to), ("Cc", &self.cc), ("Bcc", &self.bcc)] {
            if !list.is_empty() {
                let values = list.iter().map(mailbox).collect::<Result<Vec<_>>>()?;
                out.push_str(&format!("{key}: {}\r\n", values.join(",\r\n ")));
            }
        }
        check(&self.subject)?;
        let subject =
            if self.subject.is_ascii() && self.subject.len() < 68 && !self.subject.contains("=?") {
                self.subject.clone()
            } else {
                encoded(&self.subject)
            };
        out.push_str(&format!("Subject: {subject}\r\n"));
        for (key, ids) in [
            ("In-Reply-To", self.in_reply_to.as_slice()),
            ("References", self.references.as_slice()),
        ] {
            if !ids.is_empty() {
                for id in ids {
                    check(id)?;
                    if id.contains(['<', '>', ' ']) || !id.is_ascii() {
                        return Err(Error::Decode("invalid message id".into()));
                    }
                }
                out.push_str(&format!("{key}: <{}>\r\n", ids.join(">\r\n <")));
            }
        }
        if out.lines().any(|l| l.len() > 998) {
            return Err(Error::Decode("header too long".into()));
        }
        out.push_str("MIME-Version: 1.0\r\n");
        Ok(out)
    }

    pub(crate) fn render(&self, from: &Mailbox, id: u128, at: i64) -> Result<String> {
        let mut out = self.headers(from, id, at)?;
        // '=' is escaped in quoted-printable content. This delimiter cannot
        // appear in a text or base64 part and stays stable on retry.
        let boundary = format!("=_rune_{id:032x}");
        if !self.attachments.is_empty() {
            out.push_str(&format!(
                "Content-Type: multipart/mixed; boundary=\"{boundary}\"\r\n\r\n--{boundary}\r\n"
            ));
        }
        let alternative = format!("=_alternative_{id:032x}");
        if !self.formatting.is_empty() {
            out.push_str(&format!("Content-Type: multipart/alternative; boundary=\"{alternative}\"\r\n\r\n--{alternative}\r\n"));
        }
        out.push_str("Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n");
        out.push_str(&quoted_printable(&self.body));
        if !self.formatting.is_empty() {
            if self.body.ends_with(['\n', '\r']) {
                out.push_str("\r\n");
            }
            out.push_str(&format!("--{alternative}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n"));
            out.push_str(&quoted_printable(&crate::formatting::html(
                &self.body,
                &self.formatting,
            )?));
            out.push_str(&format!("--{alternative}--\r\n"));
        }
        if !self.attachments.is_empty() {
            for file in &self.attachments {
                out.push_str(&format!("--{boundary}\r\n"));
                file.write_part(&mut out);
            }
            out.push_str(&format!("--{boundary}--\r\n"));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Body;

    #[test]
    fn attachment_round_trip_in_drafts_and_mime() {
        let from = Mailbox::from("a@example.com");
        let mut d = Draft::new();
        let mut json = serde_json::to_value(&d).unwrap();
        json.as_object_mut().unwrap().remove("attachments");
        assert_eq!(serde_json::from_value::<Draft>(json).unwrap(), d);
        d.attachments = vec![
            crate::Attachment::new("café \"测试\".pdf", (0..=255).collect()).unwrap(),
            crate::Attachment::new("blank.txt", vec![]).unwrap(),
            crate::Attachment::new("../a\r\nBcc: other", vec![2, 3]).unwrap(),
        ];
        for body in ["", "hello"] {
            d.body = body.into();
            let raw = d.render(&from, 77, 0).unwrap();
            assert_eq!(raw, d.render(&from, 77, 0).unwrap());
            assert!(!raw.contains("\r\nBcc:"));
            let restored = Draft::remote(raw.as_bytes(), "thread".into()).unwrap();
            assert_eq!(restored.attachments, d.attachments);
            assert_eq!(restored.body.trim_end(), d.body);
            let restored: Draft =
                serde_json::from_str(&serde_json::to_string(&d).unwrap()).unwrap();
            assert_eq!(restored, d);
        }
    }

    #[test]
    fn golden_reply() {
        let d = Draft {
            to: vec![Mailbox {
                name: Some("José".into()),
                address: "j@example.com".into(),
            }],
            cc: vec!["a@x.com".into()],
            bcc: vec!["b@x.com".into()],
            subject: "Re: café".into(),
            body: "é= \n> Hello".into(),
            in_reply_to: Some("parent@x".into()),
            references: vec!["first@x".into(), "parent@x".into()],
            ..Draft::new()
        };
        let raw = d.render(&"me@example.com".into(), 1, 0).unwrap();
        assert_eq!(
            raw,
            include_str!("../tests/golden/reply.eml").replace('\n', "\r\n")
        );
        let back = Draft::remote(raw.as_bytes(), "t".into()).unwrap();
        assert_eq!(back.to, d.to);
        assert_eq!(back.subject, d.subject);
        assert_eq!(back.references, d.references);
        assert_eq!(back.body.trim_end(), d.body);
    }

    #[test]
    fn folding_and_header_injection() {
        let mut d = Draft {
            subject: "😄".repeat(900),
            body: "aé=".repeat(900),
            ..Draft::new()
        };
        let from = "me@example.com".into();
        let raw = d.mime(&from).unwrap();
        assert!(raw.lines().all(|l| l.len() <= 998));
        assert!(
            raw.split_once("\r\n\r\n")
                .unwrap()
                .1
                .lines()
                .all(|l| l.len() <= 76)
        );
        let back = Draft::remote(raw.as_bytes(), "t".into()).unwrap();
        assert_eq!(back.subject, d.subject);
        assert_eq!(back.body.trim_end(), d.body);
        d.subject = "ok\r\nBcc: unwanted@x".into();
        assert!(d.mime(&from).is_err());
        d.subject.clear();
        d.to.push("a@b,c@d".into());
        assert!(d.mime(&from).is_err());
    }

    #[test]
    fn builders() {
        let mut m = StoredMessage {
            id: "m".into(),
            thread_id: "t".into(),
            internal_date: 0,
            snippet: String::new(),
            subject: "AW: Café".into(),
            from: "Ann <ann@x>".into(),
            to: "me@x".into(),
            cc: "bob@x".into(),
            date_header: "Monday".into(),
            labels: vec![],
            body: Some(Body {
                text: Some("one\r\n\r\ntwo".into()),
                html_unsanitized: None,
                attachment_names: vec![],
            }),
        };
        let raw=b"From: Ann <ann@x>\r\nReply-To: r@x\r\nTo: me@x, B@x, R@x\r\nCc: b@x, c@x, alias@x\r\nMessage-ID: <id@x>\r\nReferences: <old@x>\r\n\r\n";
        let own = ["ME@x", "alias@x"];
        let reply = Draft::reply(&m, raw, &own).unwrap();
        assert_eq!(reply.to, vec![Mailbox::from("r@x")]);
        assert_eq!(reply.subject, m.subject);
        assert_eq!(reply.body, "\n\nOn Monday, Ann wrote:\n> one\n> \n> two");
        assert_eq!(reply.in_reply_to.as_deref(), Some("id@x"));
        assert_eq!(reply.references, ["old@x", "id@x"]);
        assert_eq!(reply.thread_id.as_deref(), Some("t"));
        let all = Draft::reply_all(&m, raw, &own).unwrap();
        assert_eq!(all.to, vec![Mailbox::from("r@x"), Mailbox::from("B@x")]);
        assert_eq!(all.cc, vec![Mailbox::from("c@x")]);
        m.subject = "tr: test".into();
        let f = Draft::forward(&m);
        assert_eq!(f.subject, m.subject);
        assert!(f.body.contains(
            "From: Ann <ann@x>\nDate: Monday\nSubject: tr: test\nTo: me@x\nCc: bob@x\n\none"
        ));
        assert!(f.thread_id.is_none() && f.to.is_empty());
        assert_eq!(prefixed("Test", false), "Re: Test");
        assert_eq!(prefixed("Test", true), "Fwd: Test");
    }
}
