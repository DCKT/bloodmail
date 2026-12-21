//! Pure link checks for the HTML reader: what may be opened, how the status line shows a link,
//! and the hint labels.

use html::{Link, Reason};

/// Hint labels are drawn from this alphabet; all labels of one batch have the same length, so no
/// label is a prefix of another.
pub const HINT_KEYS: &str = "asdfghjkl";
pub const MAX_HINTS: usize = 81;

/// Only these schemes ever reach the system opener.
pub fn openable(url: &str) -> bool {
    let u = url.trim_start().to_ascii_lowercase();
    u.starts_with("http://") || u.starts_with("https://") || u.starts_with("mailto:")
}

pub fn labels(count: usize) -> Vec<String> {
    let alphabet: Vec<char> = HINT_KEYS.chars().collect();
    let n = alphabet.len();
    let count = count.min(MAX_HINTS);
    (0..count)
        .map(|i| {
            if count <= n {
                alphabet[i].to_string()
            } else {
                format!("{}{}", alphabet[i / n], alphabet[i % n])
            }
        })
        .collect()
}

/// A link as the status line shows it: the host with its registrable domain emphasised.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkStatus {
    pub before: String,
    pub bold: String,
    pub after: String,
    /// Why the link needs a second key (or why it is refused).
    pub warn: Option<String>,
    /// The link cannot be opened at all (scheme not allowed, URL malformed).
    pub refused: bool,
}

pub fn reason_text(r: &Reason) -> String {
    match r {
        Reason::UserInfo => "the address hides its real host behind user@".into(),
        Reason::MixedScript => "the host mixes alphabets (a lookalike?)".into(),
        Reason::Punycode => "the host is an international (xn--) name".into(),
        Reason::TextMismatch { shown } => format!("the text says {shown}, the link goes elsewhere"),
        Reason::Lookalike { shown } => format!("looks like {shown} but is a different domain"),
        Reason::Malformed => "the address is malformed".into(),
    }
}

pub fn status(l: &Link) -> LinkStatus {
    let refused = !openable(&l.url) || matches!(l.suspicious, Some(Reason::Malformed));
    let (before, bold, after) = if l.host.is_empty() {
        let shown: String = l.url.chars().take(60).collect();
        (shown, String::new(), String::new())
    } else if !l.registrable.is_empty() && l.host.ends_with(&l.registrable) {
        let cut = l.host.len() - l.registrable.len();
        (
            l.host[..cut].to_string(),
            l.registrable.clone(),
            String::new(),
        )
    } else {
        (l.host.clone(), String::new(), String::new())
    };
    let warn = if !openable(&l.url) {
        Some("refused: only web and mail links open".to_string())
    } else {
        l.suspicious.as_ref().map(reason_text)
    };
    LinkStatus {
        before,
        bold,
        after,
        warn,
        refused,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(url: &str, host: &str, reg: &str, s: Option<Reason>) -> Link {
        Link {
            token: "rm-link:0".into(),
            url: url.into(),
            host: host.into(),
            registrable: reg.into(),
            suspicious: s,
        }
    }

    #[test]
    fn only_web_and_mail_schemes_open() {
        for ok in ["http://a.b/", "HTTPS://a.b", "mailto:x@y.z"] {
            assert!(openable(ok), "{ok}");
        }
        for no in [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "rm-link:3",
            "data:text/html,x",
            "ftp://a",
        ] {
            assert!(!openable(no), "{no}");
        }
    }

    #[test]
    fn labels_are_uniform_length_and_capped() {
        assert_eq!(labels(3), ["a", "s", "d"]);
        let l = labels(20);
        assert!(l.iter().all(|x| x.len() == 2));
        assert_eq!(l[0], "aa");
        assert_eq!(labels(500).len(), MAX_HINTS);
        let set: std::collections::HashSet<_> = labels(81).into_iter().collect();
        assert_eq!(set.len(), 81);
    }

    #[test]
    fn status_bolds_the_registrable_domain() {
        let s = status(&link(
            "https://mail.example.com/x",
            "mail.example.com",
            "example.com",
            None,
        ));
        assert_eq!(
            (s.before.as_str(), s.bold.as_str()),
            ("mail.", "example.com")
        );
        assert!(s.warn.is_none() && !s.refused);
    }

    #[test]
    fn suspicious_and_refused_links_carry_a_reason() {
        let s = status(&link(
            "https://evil.test/",
            "evil.test",
            "evil.test",
            Some(Reason::TextMismatch {
                shown: "bank.com".into(),
            }),
        ));
        assert!(s.warn.unwrap().contains("bank.com") && !s.refused);
        let s = status(&link("javascript:1", "", "", None));
        assert!(s.refused && s.warn.is_some());
        let s = status(&link("https://x", "x", "x", Some(Reason::Malformed)));
        assert!(s.refused);
    }
}
