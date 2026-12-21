//! The link token table: what each `rm-link:N` really points to, and whether it deserves a warning.

use std::net::Ipv4Addr;

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;
use unicode_security::confusable_detection::skeleton;
use url::Url;

/// Why a link is suspicious. The first applicable reason in this order is reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reason {
    /// `https://user@host/`: the part before `@` is a classic disguise for the real host.
    UserInfo,
    /// A label mixes scripts (for example Latin and Cyrillic): a lookalike of another domain.
    MixedScript,
    /// An `xn--` (IDN) label in the canonical host: may be a lookalike of an ASCII domain.
    Punycode,
    /// The anchor text names a registrable domain (or mail address) that is not the link's.
    TextMismatch { shown: String },
    /// Like `TextMismatch`, but the shown domain looks the same as the link's (`paypal.com` over `paypa1.com`).
    Lookalike { shown: String },
    /// The URL does not parse; it is never opened.
    Malformed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    /// `rm-link:N`, the only thing that appears in the document.
    pub token: String,
    /// The canonical (WHATWG-serialized) URL that was checked: open this, never the original text.
    pub url: String,
    /// Canonical host (punycode stays punycode); the mail domain for `mailto:`.
    pub host: String,
    /// Registrable domain of `host` per the public suffix list (the whole host for IP literals).
    pub registrable: String,
    pub suspicious: Option<Reason>,
}

impl Link {
    pub(crate) fn new(token: String, raw: String) -> Self {
        let raw = raw.trim().to_string();
        let Ok(u) = Url::parse(&raw) else {
            return Link {
                token,
                url: raw,
                host: String::new(),
                registrable: String::new(),
                suspicious: Some(Reason::Malformed),
            };
        };
        let mail = u.scheme() == "mailto";
        let host = if mail {
            mailto_domain(&u)
        } else {
            u.host_str().unwrap_or("").to_string()
        };
        let registrable = registrable_of(&host);
        let suspicious = if !mail && (!u.username().is_empty() || u.password().is_some()) {
            Some(Reason::UserInfo)
        } else {
            script_reason(&host)
        };
        Link {
            token,
            url: u.to_string(),
            host,
            registrable,
            suspicious,
        }
    }
}

fn percent_decode(s: &str) -> String {
    crate::sanitize::percent_decode(s)
}

fn mailto_domain(u: &Url) -> String {
    let first = percent_decode(u.path());
    let first = first.split(',').next().unwrap_or("").trim().to_string();
    let domain = first.rsplit('@').next().unwrap_or("");
    canonical_host(domain).unwrap_or_else(|| domain.to_ascii_lowercase())
}

/// WHATWG host canonicalization (case, IDNA mapping, percent-decoding).
pub(crate) fn canonical_host(d: &str) -> Option<String> {
    if d.is_empty() || d.contains(['/', '?', '#', '@', ' ', '\\']) {
        return None;
    }
    Url::parse(&format!("http://{d}/"))
        .ok()?
        .host_str()
        .map(str::to_string)
}

/// Canonical host of the domain part of a bare address.
pub(crate) fn addr_host(addr: &str) -> String {
    let d = addr.rsplit('@').next().unwrap_or("");
    canonical_host(d).unwrap_or_else(|| d.to_ascii_lowercase())
}

pub(crate) fn registrable_of(host: &str) -> String {
    if host.starts_with('[') || host.parse::<Ipv4Addr>().is_ok() {
        return host.to_string();
    }
    psl::domain_str(host).unwrap_or(host).to_string()
}

#[derive(PartialEq, Clone, Copy)]
enum Script {
    Latin,
    Cyrillic,
    Greek,
    Other,
}

fn script(c: char) -> Option<Script> {
    match c {
        'a'..='z' | 'A'..='Z' | '\u{00C0}'..='\u{024F}' => Some(Script::Latin),
        '\u{0400}'..='\u{052F}' => Some(Script::Cyrillic),
        '\u{0370}'..='\u{03FF}' => Some(Script::Greek),
        c if c.is_alphabetic() => Some(Script::Other),
        _ => None,
    }
}

fn mixed_script(label: &str) -> bool {
    let mut seen: Option<Script> = None;
    for s in label.chars().filter_map(script) {
        match seen {
            None => seen = Some(s),
            Some(p) if p != s => return true,
            _ => {}
        }
    }
    false
}

fn script_reason(host: &str) -> Option<Reason> {
    let (unicode, _) = idna::domain_to_unicode(host);
    if unicode.split('.').any(mixed_script) {
        return Some(Reason::MixedScript);
    }
    host.split('.')
        .any(|l| l.starts_with("xn--"))
        .then_some(Reason::Punycode)
}

/// Unicode format characters (general category Cf): invisible, used to hide or reorder text.
pub(crate) fn is_format(c: char) -> bool {
    matches!(c,
        '\u{00AD}' | '\u{0600}'..='\u{0605}' | '\u{061C}' | '\u{06DD}' | '\u{070F}' | '\u{08E2}' | '\u{180E}'
        | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{206F}'
        | '\u{FEFF}' | '\u{FFF9}'..='\u{FFFB}' | '\u{110BD}' | '\u{1BCA0}'..='\u{1BCA3}'
        | '\u{1D173}'..='\u{1D17A}' | '\u{E0001}' | '\u{E0020}'..='\u{E007F}')
}

pub(crate) fn strip_format(s: &str) -> String {
    s.chars().filter(|c| !is_format(*c)).collect()
}

/// Characters that read as a dot in a domain but are not one.
fn is_lookalike_dot(c: char) -> bool {
    matches!(
        c,
        '\u{00B7}'
            | '\u{2024}'
            | '\u{2027}'
            | '\u{30FB}'
            | '\u{FE52}'
            | '\u{06D4}'
            | '\u{3002}'
            | '\u{FF61}'
            | '\u{0701}'
            | '\u{0702}'
    )
}

/// UTS 39 skeleton with combining marks dropped: what a human would read, for comparing lookalikes.
pub(crate) fn skel(s: &str) -> String {
    skeleton(s)
        .filter(|c| !is_combining_mark(*c))
        .collect::<String>()
        .to_lowercase()
}

/// Readable ASCII form of a token: combining marks dropped, each non-ASCII character that the confusables table maps
/// to one ASCII character replaced by it. (The full skeleton also turns `m` into `rn`, so it is not readable.)
fn ascii_fold(t: &str) -> String {
    t.chars()
        .filter(|c| !is_combining_mark(*c))
        .map(|c| {
            if c.is_ascii() {
                return c;
            }
            let folded = skel(&c.to_string());
            let mut sk = folded.chars();
            match (sk.next(), sk.next()) {
                (Some(a), None) if a.is_ascii() => a,
                _ => c,
            }
        })
        .collect()
}

/// Comparison key of a host: skeleton of its registrable domain in Unicode form.
fn comparable(host: &str) -> String {
    let (uni, _) = idna::domain_to_unicode(&registrable_of(host));
    skel(&uni)
}

/// How a domain shown to the user relates to the real one. Hosts are canonical (IDNA, lowercase).
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(crate) enum Cmp {
    Same,
    /// Different domains whose skeletons are equal: a typosquat or homograph.
    Lookalike,
    Different,
}

/// Same site means the same registrable domain, exactly: skeletons fold `1`/`l`, `0`/`o`, `rn`/`m`, so they only
/// ever raise the stronger [`Cmp::Lookalike`] flag, never excuse a difference.
pub(crate) fn compare(shown: &str, real: &str) -> Cmp {
    if registrable_of(shown) == registrable_of(real) {
        Cmp::Same
    } else if comparable(shown) == comparable(real) {
        Cmp::Lookalike
    } else {
        Cmp::Different
    }
}

/// Chrome's whole-script rule: an IDN label with no Latin letters whose skeleton is all ASCII reads as an ASCII word.
fn whole_script_confusable(host: &str) -> bool {
    host.split('.').filter(|l| l.starts_with("xn--")).any(|l| {
        let (uni, _) = idna::domain_to_unicode(l);
        let mut letters = uni.chars().filter(|c| c.is_alphabetic()).peekable();
        letters.peek().is_some()
            && letters.all(|c| script(c) != Some(Script::Latin))
            && skel(&uni).is_ascii()
    })
}

fn normalize_text(t: &str) -> String {
    strip_format(t)
        .nfkc()
        .map(|c| if is_lookalike_dot(c) { '.' } else { c })
        .collect::<String>()
        .to_lowercase()
}

fn splits(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '<' | '>'
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '"'
                | '\''
                | '“'
                | '”'
                | '‘'
                | '’'
                | '‹'
                | '›'
                | '«'
                | '»'
                | ','
                | ';'
                | '|'
                | '\\'
                | '!'
                | '*'
                | '…'
        )
}

/// TLDs that are also common file extensions: a bare token ending in one is a file name, not a domain.
const FILE_LIKE_TLDS: [&str; 7] = ["md", "py", "zip", "rs", "sh", "pl", "mov"];

fn known_domain(d: &str) -> Option<String> {
    let host = canonical_host(d)?;
    if !host.contains('.') || host.parse::<Ipv4Addr>().is_ok() {
        return None;
    }
    // Reserved TLDs are not on the public suffix list but are real names in mail and in documentation.
    let reserved = matches!(
        host.rsplit('.').next(),
        Some("example" | "test" | "invalid" | "localhost")
    );
    (reserved || psl::suffix(host.as_bytes()).is_some_and(|s| s.is_known())).then_some(host)
}

/// Canonical hosts of every domain or mail address the text shows, after format-character stripping and NFKC.
pub(crate) fn domains_in(text: &str) -> Vec<String> {
    let t = normalize_text(text);
    let mut out = vec![];
    for tok in t.split(splits) {
        let tok = tok.trim_matches(|c: char| matches!(c, '.' | ':' | '-' | '?' | '=' | '_'));
        // CJK punctuation maps to dots, so a URL can follow text inside one token: start at its scheme.
        let tok = tok
            .find("https://")
            .or_else(|| tok.find("http://"))
            .map_or(tok, |p| &tok[p..]);
        let tok = tok.strip_prefix("mailto:").unwrap_or(tok);
        let (tok, has_scheme) = match tok
            .strip_prefix("https://")
            .or_else(|| tok.strip_prefix("http://"))
        {
            Some(r) => (r, true),
            None => (tok, false),
        };
        let Some(first) = tok.split(['/', '?', '#']).next() else {
            continue;
        };
        let has_path = tok.len() > first.len();
        let after_at = first.rsplit('@').next().unwrap_or(first);
        let is_mail = after_at.len() < first.len();
        let no_port = match after_at.rsplit_once(':') {
            Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) => h,
            _ => after_at,
        };
        if no_port.parse::<Ipv4Addr>().is_ok() {
            out.push(no_port.to_string());
            continue;
        }
        // File names on real TLDs (`README.md`, `setup.py`) are not domains unless something says they are.
        let tld = no_port.rsplit('.').next().unwrap_or("");
        if FILE_LIKE_TLDS.contains(&tld)
            && !(has_scheme || is_mail || has_path || no_port.starts_with("www."))
        {
            continue;
        }
        // The skeleton only rescues tokens that contain non-ASCII (`Version 2.1a` must not become `2.la`).
        let found = known_domain(no_port).or_else(|| {
            if no_port.is_ascii() {
                return None;
            }
            known_domain(&ascii_fold(no_port))
        });
        // A one-letter name before a non-ASCII token's TLD is an abbreviation (`г.Москва`, `т.е.`), not a domain.
        let abbreviation = !no_port.is_ascii()
            && no_port
                .rsplit('.')
                .nth(1)
                .is_some_and(|l| l.chars().count() < 2);
        let found = found.filter(|_| !abbreviation);
        out.extend(found);
    }
    out
}

/// Flags `link` when the anchor text shows a domain or IP that is not the link's.
pub(crate) fn check_text(link: &mut Link, text: &str) {
    let shown = domains_in(text);
    // Text that shows the very same IDN host as the href is honest, unless the label is a whole-script
    // lookalike of an ASCII word (`аррӏе`): only Latin-with-diacritics style names are excused.
    if link.suspicious == Some(Reason::Punycode)
        && shown.contains(&link.host)
        && !whole_script_confusable(&link.host)
    {
        link.suspicious = None;
    }
    if link.suspicious.is_some() {
        return;
    }
    for h in shown {
        match compare(&h, &link.host) {
            Cmp::Same => {}
            Cmp::Lookalike => {
                link.suspicious = Some(Reason::Lookalike { shown: h });
                return;
            }
            Cmp::Different => {
                link.suspicious = Some(Reason::TextMismatch { shown: h });
                return;
            }
        }
    }
}

/// Visible text of an anchor's inner HTML (tags dropped, common entities decoded).
pub(crate) fn inner_text(html: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    decode_entities(&out)
}

/// The entities our serializer (and `escape`) can produce.
pub(crate) fn decode_entities(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
}

/// Visits each `<a href="rm-link:N">…</a>` of sanitized markup with its token number and inner HTML. Raw-text
/// element content (`<style>`) is skipped: it can contain anything that looks like an anchor.
pub(crate) fn each_anchor(html: &str, mut f: impl FnMut(usize, &str)) {
    let mut at = 0;
    while let Some(i) = html[at..].find('<') {
        let i = at + i;
        let rest = &html[i..];
        if rest.starts_with("<style") {
            at = rest.find("</style").map_or(html.len(), |e| i + e + 7);
            continue;
        }
        at = i + 1;
        if !rest.starts_with("<a ") {
            continue;
        }
        // end of the start tag, honoring quotes
        let mut quote = None;
        let mut end = None;
        for (j, c) in rest.char_indices() {
            match (c, quote) {
                ('"', None) => quote = Some('"'),
                ('"', Some('"')) => quote = None,
                ('>', None) => {
                    end = Some(j);
                    break;
                }
                _ => {}
            }
        }
        let Some(end) = end else { break };
        let tag = &rest[..end];
        let inner_end = rest[end..].find("</a>").map_or(rest.len(), |e| end + e);
        if let Some(h) = tag.find(" href=\"rm-link:") {
            let num = &tag[h + 15..];
            if let Some(n) = num.split('"').next().and_then(|n| n.parse::<usize>().ok()) {
                f(n, &rest[end + 1..inner_end]);
            }
        }
        at = i + inner_end;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(u: &str) -> Link {
        Link::new("rm-link:0".into(), u.into())
    }

    fn with_text(u: &str, text: &str) -> Option<Reason> {
        let mut l = link(u);
        check_text(&mut l, text);
        l.suspicious
    }

    fn look(shown: &str) -> Option<Reason> {
        Some(Reason::Lookalike {
            shown: shown.into(),
        })
    }

    fn mismatch(shown: &str) -> Option<Reason> {
        Some(Reason::TextMismatch {
            shown: shown.into(),
        })
    }

    #[test]
    pub(crate) fn canonical_hosts() {
        let l = link("https://User:pw@Example.COM:8443/a?b#c");
        assert_eq!(
            (l.host.as_str(), l.registrable.as_str()),
            ("example.com", "example.com")
        );
        assert_eq!(link("https://%65vil.example/").host, "evil.example");
        assert_eq!(link("https://ｂａｎｋ.com/").host, "bank.com");
        assert_eq!(link("https://ｂａｎｋ.com/").suspicious, None);
        assert_eq!(
            link("https://a.b.example.co.uk/").registrable,
            "example.co.uk"
        );
        assert_eq!(link("http://[::1]:80/").host, "[::1]");
        assert_eq!(
            link("mailto:Bob@Mail.Example?subject=x").host,
            "mail.example"
        );
        assert_eq!(link("mailto:Bob@Mail.Example").registrable, "mail.example");
        assert_eq!(
            link("https://bank.com.evil.example/").registrable,
            "evil.example"
        );
        assert!(link("https://EXAMPLE.com").url.ends_with("example.com/"));
    }

    #[test]
    fn script_and_userinfo_reasons() {
        assert_eq!(
            link("https://paypal.com@evil.example/").suspicious,
            Some(Reason::UserInfo)
        );
        assert_eq!(
            link("https://paypal.com@evil.example/").host,
            "evil.example"
        );
        assert_eq!(
            link("https://xn--80ak6aa92e.com/").suspicious,
            Some(Reason::Punycode)
        );
        assert_eq!(
            link("https://xn--pple-43d.com/").suspicious,
            Some(Reason::MixedScript)
        );
        assert_eq!(
            link("https://münchen.example/").suspicious,
            Some(Reason::Punycode)
        );
        assert_eq!(link("https://example.com/").suspicious, None);
        assert_eq!(link("mailto:a@b.example").suspicious, None);
        assert_eq!(
            link("https://exa mple.com").suspicious,
            Some(Reason::Malformed)
        );
    }

    #[test]
    fn text_mismatch_table() {
        let cases: &[(&str, &str, Option<Reason>)] = &[
            (
                "https://tracker.example/r",
                "www.bank.example/login",
                mismatch("www.bank.example"),
            ),
            ("https://www.bank.example/x", "bank.example", None),
            ("https://news.example.com/", "example.com", None),
            ("https://tracker.example/", "Click here.", None),
            (
                "https://tracker.example/",
                "bank\u{200B}.com",
                mismatch("bank.com"),
            ),
            (
                "https://tracker.example/",
                "https://www.bank.com/login ›",
                mismatch("www.bank.com"),
            ),
            (
                "https://tracker.example/",
                "www.bank\u{FF0E}com",
                mismatch("www.bank.com"),
            ),
            (
                "https://tracker.example/",
                "bank。com",
                mismatch("bank.com"),
            ),
            (
                "https://bank.com.evil.example/",
                "bank.com",
                mismatch("bank.com"),
            ),
            ("https://bank.com.evil.example/", "evil.example", None),
            ("https://bank.com.evil.example/", "Open", None),
            (
                "mailto:attacker@evil.example",
                "ceo@company.example",
                mismatch("company.example"),
            ),
            ("mailto:ceo@company.example", "ceo@company.example", None),
            ("mailto:ceo@company.example", "Write to the CEO", None),
            ("https://a.example/", "see index.html or v1.2.3", None),
            (
                "https://a.example/",
                "visit a.example/path, or b.example.",
                mismatch("b.example"),
            ),
            (
                "https://evil.example/",
                "bank.c\u{043E}m",
                mismatch("bank.com"),
            ),
            (
                "https://evil.example/",
                "bank.co\u{0301}m",
                mismatch("bank.com"),
            ),
            (
                "https://evil.example/",
                "bank.com\u{0338}",
                mismatch("bank.com"),
            ),
            (
                "https://evil.example/",
                "bank\u{00b7}com",
                mismatch("bank.com"),
            ),
            (
                "https://evil.example/",
                "bank.\u{0441}\u{043E}m",
                mismatch("bank.com"),
            ),
            ("https://bank.com/", "bank.c\u{043E}m", None),
            (
                "https://evil.example/",
                "192.168.0.1",
                mismatch("192.168.0.1"),
            ),
            ("http://192.168.0.1/", "http://192.168.0.1:80/x", None),
            (
                "http://192.168.0.2/",
                "192.168.0.1",
                mismatch("192.168.0.1"),
            ),
            ("https://xn--bcher-kva.de/", "b\u{00FC}cher.de", None),
            ("https://xn--bcher-kva.de/", "Click", Some(Reason::Punycode)),
            (
                "https://xn--bcher-kva.de/",
                "evil.example",
                Some(Reason::Punycode),
            ),
            ("https://paypa1.com/", "paypal.com", look("paypal.com")),
            (
                "https://rnicrosoft.com/",
                "microsoft.com",
                look("microsoft.com"),
            ),
            ("https://g00gle.com/", "google.com", look("google.com")),
            ("https://arnazon.com/", "amazon.com", look("amazon.com")),
            ("https://paypal.com/", "paypal.com", None),
            ("https://github.com/x", "README.md", None),
            (
                "https://github.com/x",
                "setup.py and photos.zip, main.rs, run.sh, a.pl, b.mov",
                None,
            ),
            (
                "https://github.com/x",
                "www.example.zip",
                mismatch("www.example.zip"),
            ),
            (
                "https://github.com/x",
                "https://example.zip/a",
                mismatch("example.zip"),
            ),
            (
                "https://a.example/",
                "\u{5229}\u{7528}\u{898F}\u{7D04}\u{30FB}\u{30D7}\u{30E9}\u{30A4}\u{30D0}\u{30B7}\u{30FC}",
                None,
            ),
            (
                "https://a.example/",
                "\u{8A73}\u{3057}\u{304F}\u{306F}\u{3053}\u{3061}\u{3089}\u{3002}\u{4ECA}\u{3059}\u{3050}\u{78BA}\u{8A8D}",
                None,
            ),
            (
                "https://a.example/",
                "\u{0442}.\u{0435}. \u{043F}\u{043E}\u{0434}\u{0440}\u{043E}\u{0431}\u{043D}\u{0435}\u{0435}, \u{0433}.\u{041C}\u{043E}\u{0441}\u{043A}\u{0432}\u{0430}",
                None,
            ),
            ("https://a.example/", "Dr.M\u{00FC}ller, Version 2.1a", None),
            (
                "https://a.example/",
                "\u{78BA}\u{8A8D}\u{3002}https://evil.example/x",
                mismatch("evil.example"),
            ),
            (
                "https://xn--80ak6aa92e.com/",
                "\u{0430}\u{0440}\u{0440}\u{04CF}\u{0435}.com",
                Some(Reason::Punycode),
            ),
        ];
        for (url, text, want) in cases {
            assert_eq!(&with_text(url, text), want, "{url} / {text}");
        }
    }

    #[test]
    fn anchors_skip_style_content() {
        let html = "<style>a[x='href=\"rm-link:0\">www.other.example</a>']{}</style><a href=\"rm-link:1\" rel=\"x\">www.real.example</a>";
        let mut seen = vec![];
        each_anchor(html, |n, t| seen.push((n, t.to_string())));
        assert_eq!(seen, [(1, "www.real.example".to_string())]);
    }
}
