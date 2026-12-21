//! Email HTML to a self-contained, inert document: ammonia allowlist, links as inert tokens, `cid:` images
//! resolved by exact id, strict CSP.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

pub const CSP: &str = "default-src 'none'; img-src cid: data:; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'";
pub(crate) const IMAGE_CSP: &str = "default-src 'none'; img-src cid: data: http: https:; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'";

/// Remote loads blocked by `WKContentRuleList`, as a second line next to the CSP. (WebKit rule regexes have no `|`.)
/// Cache key of the compiled rule list: changes whenever the rules do, so a stale list is never reused.
pub fn rules_id() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| rule_list_id(BLOCK_RULES))
}

fn rule_list_id(rules: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in rules.bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    format!("rm-block-{h:016x}")
}

/// Rule list and cache ID for a reader that activates remote image sources on promotion.
pub fn reader_rules(remote_images: bool) -> (String, String) {
    if !remote_images {
        return (rules_id().into(), BLOCK_RULES.into());
    }
    let rules = format!(
        r#"{},{{"trigger":{{"url-filter":"^https?://","resource-type":["image"]}},"action":{{"type":"ignore-previous-rules"}}}}]"#,
        BLOCK_RULES.trim_end_matches(']'),
    );
    (rule_list_id(&rules), rules)
}

pub const BLOCK_RULES: &str = r#"[{"trigger":{"url-filter":"^https?://"},"action":{"type":"block"}},{"trigger":{"url-filter":"^wss?://"},"action":{"type":"block"}},{"trigger":{"url-filter":"^ftp://"},"action":{"type":"block"}}]"#;

/// Content-ID (without `cid:`, normalized with [`normalize_cid`]) to the part's bytes. The MIME type is sniffed
/// from the bytes, never taken from the part.
pub type Cids = Arc<HashMap<String, Vec<u8>>>;

/// The key form of a Content-ID: angle brackets stripped, lowercase (what mail-core does for its `cid:` references).
pub fn normalize_cid(id: &str) -> String {
    id.trim().trim_matches(['<', '>']).to_ascii_lowercase()
}

/// True when the markup may reference a `cid:` image; the app only needs the raw message's parts when it does.
pub fn references_cid(html: &str) -> bool {
    html.to_ascii_lowercase().contains("cid:")
}

pub struct Prepared {
    pub html: String,
    /// Real URLs behind the `rm-link:<n>` tokens in the document, index = n.
    pub links: Vec<String>,
}

pub fn load_cids(dir: &Path) -> Cids {
    let mut out = HashMap::new();
    if let Ok(rd) = std::fs::read_dir(dir.join("cid")) {
        for e in rd.flatten() {
            let p = e.path();
            if let (Some(stem), Ok(bytes)) = (p.file_stem(), std::fs::read(&p)) {
                out.insert(normalize_cid(&stem.to_string_lossy()), bytes);
            }
        }
    }
    Arc::new(out)
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        s.push(T[(n >> 18) as usize & 63] as char);
        s.push(T[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        s.push(if c.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    s
}

pub(crate) fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Some(v) = std::str::from_utf8(&b[i + 1..i + 3])
                .ok()
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Image MIME type from magic bytes; only formats a mail client should render.
fn sniff(b: &[u8]) -> Option<&'static str> {
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if b.starts_with(b"\xFF\xD8\xFF") {
        Some("image/jpeg")
    } else if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if b.len() > 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

fn has_prefix(s: &str, p: &str) -> bool {
    s.len() >= p.len() && s.as_bytes()[..p.len()].eq_ignore_ascii_case(p.as_bytes())
}

/// Link table shared by every body of one document, so tokens are unique per document.
pub(crate) type LinkTable = Arc<Mutex<Table>>;

/// URLs minted so far; tokens are numbered from `base`, so a fragment continues the document's table.
pub(crate) struct Table {
    pub base: usize,
    pub urls: Vec<String>,
}

impl Table {
    pub fn mint(&mut self, url: String) -> usize {
        self.urls.push(url);
        self.base + self.urls.len() - 1
    }
}

pub(crate) fn new_table(base: usize) -> LinkTable {
    Arc::new(Mutex::new(Table { base, urls: vec![] }))
}

/// `strict` is the thread document: remote image sources are dropped or made inert, and CSS (`style` attributes and
/// `<style>` elements) is scrubbed of fetching constructs. The CSP and the rule list stay the backstop for anything
/// this misses. The spike keeps remote URLs on purpose to test that the two WebKit layers block them.
fn cleaner(
    cids: Cids,
    links: LinkTable,
    strict: bool,
    remote_images: bool,
) -> ammonia::Builder<'static> {
    let mut b = ammonia::Builder::default();
    let tags: HashSet<&str> = [
        "a",
        "abbr",
        "b",
        "big",
        "blockquote",
        "br",
        "caption",
        "center",
        "code",
        "col",
        "colgroup",
        "dd",
        "div",
        "dl",
        "dt",
        "em",
        "font",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "hr",
        "i",
        "img",
        "li",
        "ol",
        "p",
        "pre",
        "s",
        "small",
        "span",
        "strike",
        "strong",
        "style",
        "sub",
        "sup",
        "table",
        "tbody",
        "td",
        "tfoot",
        "th",
        "thead",
        "tr",
        "u",
        "ul",
    ]
    .into();
    b.tags(tags);
    // `style` is allowed on purpose (media queries, dark mode, @font-face); the CSP and the rule list keep it from fetching.
    b.clean_content_tags(["script", "title"].into());
    b.generic_attributes(
        [
            "style",
            "class",
            "id",
            "dir",
            "lang",
            "align",
            "valign",
            "bgcolor",
            "width",
            "height",
            "border",
            "cellpadding",
            "cellspacing",
            "colspan",
            "rowspan",
            "role",
            "color",
            "face",
            "size",
            "title",
        ]
        .into(),
    );
    b.url_schemes(["http", "https", "mailto", "rm-link", "data", "cid"].into());
    b.url_relative(ammonia::UrlRelative::Deny);
    b.link_rel(Some("noopener noreferrer"));
    b.attribute_filter(move |el, attr, val| match (el, attr) {
        (_, "style") if strict => Some(Cow::Owned(crate::css::scrub(val, true))),
        ("a", "href") => {
            let v = val.trim();
            if has_prefix(v, "http://") || has_prefix(v, "https://") || has_prefix(v, "mailto:") {
                let n = links.lock().unwrap().mint(v.to_string());
                Some(Cow::Owned(format!("rm-link:{n}")))
            } else {
                None
            }
        }
        ("img", "src") => {
            let v = val.trim();
            if has_prefix(v, "cid:") {
                let id = percent_decode(&v[4..]);
                let bytes = cids.get(&normalize_cid(&id))?;
                let mime = sniff(bytes)?;
                Some(Cow::Owned(format!("data:{mime};base64,{}", base64(bytes))))
            } else if has_prefix(v, "data:image/png;base64,")
                || has_prefix(v, "data:image/jpeg;base64,")
                || has_prefix(v, "data:image/gif;base64,")
                || has_prefix(v, "data:image/webp;base64,")
            {
                Some(Cow::Owned(v.to_string()))
            } else if has_prefix(v, "http://") || has_prefix(v, "https://") {
                if !strict {
                    // The spike preserves these URLs to test the WebKit protections.
                    return Some(Cow::Owned(v.to_string()));
                }
                let url = url::Url::parse(v).ok()?;
                (remote_images && url.username().is_empty() && url.password().is_none())
                    .then(|| Cow::Owned(format!("rm-image:{url}")))
            } else {
                None
            }
        }
        _ => Some(Cow::Borrowed(val)),
    });
    b
}

/// `<body>` carries bgcolor/style in real mail; ammonia drops it, so it becomes a wrapper `<div>` first.
pub(crate) fn body_to_div(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let lower = html.to_ascii_lowercase();
    let mut i = 0;
    while i < html.len() {
        if lower[i..].starts_with("<body")
            && lower[i + 5..].starts_with([' ', '>', '\t', '\n', '/'])
        {
            out.push_str("<div");
            i += 5;
        } else if lower[i..].starts_with("</body") {
            out.push_str("</div");
            i += 6;
        } else {
            let ch = html[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

pub(crate) fn wrap(body: &str, csp: bool) -> String {
    let csp = if csp {
        format!("<meta http-equiv=\"Content-Security-Policy\" content=\"{CSP}\">")
    } else {
        String::new()
    };
    format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\">{csp}<meta name=\"viewport\" content=\"width=device-width\">\
         <style>body{{margin:0;padding:16px;font:14px -apple-system,Helvetica,sans-serif}}</style></head><body>{body}</body></html>"
    )
}

/// A sanitized body. In strict mode the email's own `<body>` attributes come back in `root` (already sanitized and
/// escaped) instead of an inner div, so the caller puts them on the element that selectors for `body` now match.
pub(crate) struct Cleaned {
    pub html: String,
    pub root: Vec<(String, String)>,
}

/// Index of the `>` that ends the tag starting at `from`, honoring quotes.
fn tag_end(html: &str, from: usize) -> Option<usize> {
    let mut quote = None;
    for (j, c) in html[from..].char_indices() {
        match (c, quote) {
            ('"' | '\'', None) => quote = Some(c),
            (q, Some(open)) if q == open => quote = None,
            ('>', None) => return Some(from + j),
            _ => {}
        }
    }
    None
}

/// Cuts the first `<body …>` start tag and the last `</body>` out; returns the attribute text.
fn take_body(html: &str) -> (Option<String>, String) {
    let lower = html.to_ascii_lowercase();
    let Some(i) = lower
        .match_indices("<body")
        .map(|(i, _)| i)
        .find(|&i| lower[i + 5..].starts_with([' ', '>', '\t', '\n', '/', '\r', '\x0c']))
    else {
        return (None, html.to_string());
    };
    let Some(j) = tag_end(html, i + 5) else {
        return (None, html.to_string());
    };
    let attrs = html[i + 5..j].trim_end_matches('/').to_string();
    let mut rest = format!("{}{}", &html[..i], &html[j + 1..]);
    let lower = rest.to_ascii_lowercase();
    if let Some(k) = lower.rfind("</body")
        && let Some(e) = lower[k..].find('>')
    {
        rest.replace_range(k..k + e + 1, "");
    }
    (Some(attrs), rest)
}

fn parse_attrs(tag: &str) -> Vec<(String, String)> {
    let inner = tag
        .strip_prefix("<div")
        .and_then(|t| t.split_once('>'))
        .map_or("", |(a, _)| a);
    let mut out = vec![];
    let mut rest = inner.trim_start();
    while let Some(eq) = rest.find("=\"") {
        let name = rest[..eq].trim().to_string();
        let v = &rest[eq + 2..];
        let Some(q) = v.find('"') else { break };
        out.push((name, v[..q].to_string()));
        rest = v[q + 1..].trim_start();
    }
    out
}

/// Sanitizes one body into `links` (tokens continue after what the table already holds).
pub(crate) fn clean_body(
    html: &str,
    cids: &Cids,
    links: &LinkTable,
    strict: bool,
    remote_images: bool,
) -> Cleaned {
    if !strict {
        let body = cleaner(cids.clone(), links.clone(), false, false)
            .clean(&body_to_div(html))
            .to_string();
        return Cleaned {
            html: body,
            root: vec![],
        };
    }
    let (attrs, rest) = take_body(html);
    let body = cleaner(cids.clone(), links.clone(), true, remote_images)
        .clean(&body_to_div(&rest))
        .to_string();
    let mut root = match attrs {
        Some(a) => {
            let tag = cleaner(cids.clone(), new_table(0), true, false)
                .clean(&format!("<div{a}></div>"))
                .to_string();
            parse_attrs(&tag)
        }
        None => vec![],
    };
    // `bgcolor` means nothing on a div; the browser honored it on body.
    let color = root
        .iter()
        .find(|(n, _)| n == "bgcolor")
        .map(|(_, v)| v.clone());
    root.retain(|(n, _)| n != "bgcolor");
    if let Some(color) =
        color.filter(|v| !v.is_empty() && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '#'))
    {
        match root.iter_mut().find(|(n, _)| n == "style") {
            Some((_, st)) => *st = format!("background-color:{color};{st}"),
            None => root.push(("style".into(), format!("background-color:{color}"))),
        }
    }
    Cleaned {
        html: crate::css::scrub_style_elements(&body),
        root,
    }
}

pub fn prepare(html: &str, cids: &Cids, with_csp: bool) -> Prepared {
    let links = new_table(0);
    let body = clean_body(html, cids, &links, false, false).html;
    let links = std::mem::take(&mut links.lock().unwrap().urls);
    Prepared {
        html: wrap(&body, with_csp),
        links,
    }
}

/// Fail-closed rendering: text only, no markup survives, used when the rule list is unavailable.
pub fn plain(html: &str) -> String {
    let text = ammonia::Builder::empty()
        .clean(&body_to_div(html))
        .to_string();
    wrap(
        &format!("<pre style=\"white-space:pre-wrap;font:13px Menlo,monospace\">{text}</pre>"),
        true,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cids() -> Cids {
        let png = b"\x89PNG\r\n\x1a\nxxxx".to_vec();
        Arc::new(HashMap::from([
            ("logo@mail".to_string(), png.clone()),
            ("logo@mail2".to_string(), b"\xFF\xD8\xFFyyy".to_vec()),
        ]))
    }

    #[test]
    fn cid_text_is_not_rewritten() {
        let p = prepare(
            r#"<p>Our CID is cid:logo@mail, see <img src="cid:logo@mail"></p>"#,
            &cids(),
            true,
        );
        assert!(
            p.html.contains("Our CID is cid:logo@mail, see"),
            "{}",
            p.html
        );
        assert!(p.html.contains("src=\"data:image/png;base64,"));
    }

    #[test]
    fn cid_prefix_ids_do_not_collide() {
        let p = prepare(
            r#"<img src="cid:logo@mail2"><img src="cid:logo@mail"><img src="cid:logo@mail3">"#,
            &cids(),
            true,
        );
        assert!(
            p.html.contains("data:image/jpeg;base64,"),
            "mail2 resolves to its own part: {}",
            p.html
        );
        assert!(p.html.contains("data:image/png;base64,"));
        assert_eq!(p.html.matches("<img").count(), 3);
        assert_eq!(p.html.matches("src=").count(), 2, "unknown id drops src");
    }

    #[test]
    fn cid_mime_comes_from_bytes_not_the_part() {
        let evil = Arc::new(HashMap::from([(
            "x".to_string(),
            b"<html>not an image".to_vec(),
        )]));
        let p = prepare(r#"<img src="cid:x">"#, &evil, true);
        let body = &p.html[p.html.find("<body>").unwrap()..];
        assert!(
            !body.contains("data:"),
            "non-image bytes are never inlined: {body}"
        );
        assert!(!p.html.contains("refresh"));
    }

    #[test]
    fn cid_percent_encoded_and_angle_brackets() {
        let p = prepare(r#"<img src="cid:logo%40mail">"#, &cids(), true);
        assert!(p.html.contains("data:image/png"));
    }

    #[test]
    fn links_become_tokens_and_bad_schemes_vanish() {
        let p = prepare(
            r#"<a href="https://a.example/x?y=1">a</a><a href="data:text/html,<b>">d</a><a href=" JaVaScRiPt:alert(1)">j</a><a href="/rel">r</a><a href="//h/x">p</a><a href="mailto:a@b.c">m</a>"#,
            &cids(),
            true,
        );
        assert_eq!(p.links, ["https://a.example/x?y=1", "mailto:a@b.c"]);
        assert!(p.html.contains("href=\"rm-link:0\"") && p.html.contains("href=\"rm-link:1\""));
        for bad in [
            "data:text/html",
            "alert",
            "href=\"/rel\"",
            "//h/x",
            "a.example",
        ] {
            assert!(!p.html.contains(bad), "{bad} leaked: {}", p.html);
        }
    }

    #[test]
    fn body_attributes_survive_and_scripts_do_not() {
        let p = prepare(
            r##"<html><head><title>T</title></head><body bgcolor="#f4f4f4" style="background:#f4f4f4"><script>alert(1)</script><p>x</p></body></html>"##,
            &cids(),
            true,
        );
        assert!(p.html.contains("bgcolor=\"#f4f4f4\""), "{}", p.html);
        assert!(!p.html.contains("<script") && !p.html.contains("alert"));
        assert!(!p.html.contains(">T<"), "title text removed");
    }

    #[test]
    fn csp_has_base_and_form_restrictions() {
        let p = prepare("<p>x</p>", &cids(), true);
        assert!(p.html.contains("base-uri 'none'") && p.html.contains("form-action 'none'"));
    }

    #[test]
    fn plain_fallback_has_no_markup() {
        let h = plain(
            r#"<p>Hello <a href="http://x">link</a><img src="http://x/i.png"><script>1</script></p>"#,
        );
        let body = &h[h.find("<pre").unwrap()..];
        assert!(body.contains("Hello") && body.contains("link"));
        assert!(!body.contains("<a ") && !body.contains("<img") && !body.contains("<script"));
    }
}
