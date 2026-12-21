//! One document per thread: our header chrome in the light DOM, every body in its own declarative shadow root.

use crate::links::{self, Link};
use crate::plain::{self, escape};
use crate::sanitize::{self, CSP, Cids, IMAGE_CSP};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Theme {
    #[default]
    Light,
    Dark,
}

pub struct Options {
    pub theme: Theme,
    /// Keep URLs for the reader to activate after the document is shown.
    pub remote_images: bool,
    /// Epoch milliseconds to the text shown in headers. The default is `YYYY-MM-DD HH:MM UTC`; the app passes a
    /// closure that knows the time zone and "now".
    pub format_date: Box<dyn Fn(i64) -> String + Send + Sync>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            theme: Theme::Light,
            remote_images: false,
            format_date: Box::new(format_utc),
        }
    }
}

/// Where a message body stands. The app maps its `Body` row (and fetch state) onto this.
#[derive(Debug, Clone, Default)]
pub enum Body {
    /// Not fetched yet: the snippet and "Loading message…" are shown.
    #[default]
    Pending,
    /// The fetch failed: the snippet and the reason are shown.
    Failed(String),
    /// Fetched. Neither part (attachment-only mail) shows "No text content" and the attachment names.
    Ready {
        text: Option<String>,
        /// Untrusted.
        html: Option<String>,
    },
}

/// Plain input, mapped by the caller from mail-core's `get_thread` (`StoredMessage` + `Body`) and the parts of
/// the raw message (`Store::get_raw` parsed with mail-parser). Kept free of mail-core types so this crate stays
/// pure and testable.
#[derive(Debug, Clone, Default)]
pub struct ThreadInput {
    pub subject: String,
    /// Oldest first.
    pub messages: Vec<MessageInput>,
}

#[derive(Debug, Clone, Default)]
pub struct MessageInput {
    pub id: String,
    /// Address headers as stored (`Name <a@b>, c@d`).
    pub from: String,
    pub to: String,
    pub cc: String,
    pub date_ms: i64,
    pub snippet: String,
    pub unread: bool,
    pub body: Body,
    pub attachment_names: Vec<String>,
    /// `cid:` parts of this message only (keys from [`crate::normalize_cid`]); another message's images never
    /// resolve here. Only fetch the raw message and parse parts when [`crate::references_cid`] says the HTML needs
    /// them.
    pub cids: Cids,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageAnchor {
    pub message_id: String,
    /// The `<details>` element id: scroll to it, or toggle its `open` attribute. Stable: `rm-msg-<index>`.
    pub element_id: String,
}

#[derive(Debug, Clone)]
pub struct ThreadDoc {
    pub html: String,
    /// Index = the number in `rm-link:N`.
    pub links: Vec<Link>,
    /// One per input message, in order.
    pub messages: Vec<MessageAnchor>,
}

/// One message's `<details>`, to replace that element alone (for example `setHTMLUnsafe` on `BodyReady`).
#[derive(Debug, Clone)]
pub struct MessageFragment {
    pub html: String,
    pub anchor: MessageAnchor,
}

/// Text of an HTML source without parsing it: tags, comments, `<style>` and `<script>` content dropped.
fn strip_tags(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out = String::new();
    let mut at = 0;
    while let Some(p) = html[at..].find('<') {
        let i = at + p;
        out.push_str(&html[at..i]);
        let rest = &lower[i + 1..];
        if rest.starts_with("!--") {
            at = lower[i..].find("-->").map_or(html.len(), |e| i + e + 3);
            continue;
        }
        let raw = ["style", "script"].iter().find(|n| rest.starts_with(**n));
        let from = match raw {
            Some(n) => match lower[i..].find(&format!("</{n}")) {
                Some(e) => i + e,
                // unclosed raw-text element: the parser treats the rest as its content
                None => {
                    at = html.len();
                    break;
                }
            },
            None => i,
        };
        let end = html[from..].find('>').map_or(html.len(), |e| from + e + 1);
        let name = rest.trim_start_matches('/');
        if ["br", "/p", "/div", "/tr", "/li", "/h", "p", "div"]
            .iter()
            .any(|n| rest.starts_with(n) || name.starts_with(n))
        {
            out.push('\n');
        }
        at = end;
    }
    out.push_str(&html[at..]);
    let text = links::decode_entities(&out);
    let mut lines: Vec<&str> = vec![];
    for l in text.lines().map(str::trim) {
        if !(l.is_empty() && lines.last().is_none_or(|p| p.is_empty())) {
            lines.push(l);
        }
    }
    lines.join("\n")
}

impl MessageFragment {
    /// Builds one message. Its tokens are appended to `links`, which is the document's table, so numbering
    /// continues and the caller cannot get it wrong. Tokens of a fragment this one replaces stay, unused.
    pub fn build(
        m: &MessageInput,
        index: usize,
        open: bool,
        links: &mut Vec<Link>,
        opts: &Options,
    ) -> MessageFragment {
        let element_id = format!("rm-msg-{index}");
        let first_token = links.len();
        let table = sanitize::new_table(first_token);
        let mut texts: Vec<(usize, String)> = vec![];
        let mut root: Vec<(String, String)> = vec![];
        let plain_class = "rm-plain rm-adaptive".to_string();
        let (inner, class) = match &m.body {
            Body::Ready {
                text,
                html: Some(h),
            } if crate::complexity::too_complex(h) => {
                let t = text.clone().unwrap_or_else(|| strip_tags(h));
                (
                    format!(
                        "<div class=\"rm-notice\">Simplified: this message's formatting is too complex</div>{}",
                        plain::render(&t, &table)
                    ),
                    plain_class,
                )
            }
            Body::Ready { html: Some(h), .. } => {
                let cleaned = sanitize::clean_body(h, &m.cids, &table, true, opts.remote_images);
                links::each_anchor(&cleaned.html, |n, t| texts.push((n, links::inner_text(t))));
                let adaptive = if crate::css::declares_dark_support(&cleaned.html) {
                    " rm-adaptive"
                } else {
                    ""
                };
                root = cleaned.root;
                (cleaned.html, format!("rm-html{adaptive}"))
            }
            Body::Ready { text: Some(t), .. } => (plain::render(t, &table), plain_class),
            Body::Ready { .. } => {
                let names: String = m
                    .attachment_names
                    .iter()
                    .map(|n| format!("<div>{}</div>", escape(&links::strip_format(n))))
                    .collect();
                (
                    format!(
                        "<div class=\"rm-text rm-pending\"><div class=\"rm-status\">No text content</div>{names}</div>"
                    ),
                    plain_class,
                )
            }
            Body::Pending => (pending(&m.snippet, "Loading message…"), plain_class),
            Body::Failed(why) => (
                pending(&m.snippet, &format!("Could not load message: {why}")),
                plain_class,
            ),
        };
        let urls = std::mem::take(&mut table.lock().unwrap().urls);
        let start = links.len();
        links.extend(
            urls.into_iter()
                .enumerate()
                .map(|(k, u)| Link::new(format!("rm-link:{}", first_token + k), u)),
        );
        for (n, t) in texts {
            if let Some(l) = n
                .checked_sub(first_token)
                .and_then(|k| links.get_mut(start + k))
            {
                links::check_text(l, &t);
            }
        }
        MessageFragment {
            html: message(m, &element_id, open, &inner, &class, &root, opts),
            anchor: MessageAnchor {
                message_id: m.id.clone(),
                element_id,
            },
        }
    }
}

fn pending(snippet: &str, note: &str) -> String {
    format!(
        "<div class=\"rm-text rm-pending\"><div>{}</div><div class=\"rm-status\">{}</div></div>",
        escape(snippet),
        escape(note)
    )
}

impl ThreadDoc {
    pub fn build(thread: &ThreadInput, opts: &Options) -> ThreadDoc {
        let mut out = String::new();
        let mut links: Vec<Link> = vec![];
        let mut anchors = vec![];
        let last = thread.messages.len().saturating_sub(1);
        for (i, m) in thread.messages.iter().enumerate() {
            let f = MessageFragment::build(m, i, m.unread || i == last, &mut links, opts);
            out.push_str(&f.html);
            anchors.push(f.anchor);
        }
        let theme = match opts.theme {
            Theme::Light => "light",
            Theme::Dark => "dark",
        };
        let csp = if opts.remote_images { IMAGE_CSP } else { CSP };
        let html = format!(
            "<!DOCTYPE html><html lang=\"en\" data-theme=\"{theme}\"><head><meta charset=\"utf-8\">\
             <meta http-equiv=\"Content-Security-Policy\" content=\"{csp}\">\
             <meta name=\"viewport\" content=\"width=device-width\"><title>{}</title><style>{PAGE_CSS}</style></head>\
             <body><h1 class=\"rm-subject\">{}</h1>{out}</body></html>",
            escape(&thread.subject),
            escape(&thread.subject),
        );
        ThreadDoc {
            html,
            links,
            messages: anchors,
        }
    }
}

fn message(
    m: &MessageInput,
    id: &str,
    open: bool,
    body: &str,
    class_body: &str,
    root: &[(String, String)],
    o: &Options,
) -> String {
    let from = addrs(&m.from);
    let who = from
        .first()
        .map(|a| a.name.clone().unwrap_or_else(|| a.addr.clone()))
        .unwrap_or_default();
    let date = escape(&(o.format_date)(m.date_ms));
    let mut head = String::new();
    head.push_str(&row("From", &render_addrs(&from)));
    if !m.to.trim().is_empty() {
        head.push_str(&row("To", &render_addrs(&addrs(&m.to))));
    }
    if !m.cc.trim().is_empty() {
        head.push_str(&row("Cc", &render_addrs(&addrs(&m.cc))));
    }
    head.push_str(&row("Date", &date));
    if !m.attachment_names.is_empty() {
        let names: Vec<String> = m
            .attachment_names
            .iter()
            .map(|n| {
                format!(
                    "<span class=\"rm-att\">{}</span>",
                    escape(&links::strip_format(n))
                )
            })
            .collect();
        head.push_str(&row("Attachments", &names.join(" ")));
    }
    let class = if m.unread {
        "rm-msg rm-unread"
    } else {
        "rm-msg"
    };
    let open = if open { " open" } else { "" };
    let warn = if from.first().is_some_and(|a| a.display_name_has_address) {
        "<span class=\"rm-warn\" title=\"The name shows an address that is not the real one\"> \u{26A0}</span>"
    } else {
        ""
    };
    // The email's own <body> attributes go on the `.rm-email` element, so `body.x` and `body>p` rules still match.
    let mut classes = format!("rm-email {class_body}");
    let mut attrs = String::new();
    for (name, value) in root {
        if name == "class" {
            // never let the email pick our own classes (`rm-plain`, `rm-adaptive`, `rm-email`...)
            for c in value.split_whitespace().filter(|c| !c.starts_with("rm-")) {
                classes.push(' ');
                classes.push_str(c);
            }
        } else {
            attrs.push_str(&format!(" {name}=\"{value}\""));
        }
    }
    format!(
        "<details class=\"{class}\" id=\"{id}\"{open}><summary><span class=\"rm-from\">{}{warn}</span>\
         <span class=\"rm-snippet\">{}</span><span class=\"rm-date\">{date}</span></summary>\
         <div class=\"rm-head\">{head}</div>\
         <div class=\"rm-clip\"><div class=\"rm-body\"><template shadowrootmode=\"open\"><style>{SHADOW_CSS}</style>\
         <div class=\"{classes}\"{attrs}>{body}</div></template></div></div></details>",
        escape(&links::strip_format(&who)),
        escape(&m.snippet),
    )
}

fn row(label: &str, value_html: &str) -> String {
    format!(
        "<div class=\"rm-row\"><span class=\"rm-label\">{label}</span><span>{value_html}</span></div>"
    )
}

struct Addr {
    name: Option<String>,
    addr: String,
    /// The display name shows an address or domain other than the real one (or an `@` we cannot read).
    display_name_has_address: bool,
    /// The shown address looks like the real one without being it (`paypal.com` over `paypa1.com`).
    lookalike: bool,
}

/// Splits `Name <a@b>, "Last, First" <c@d>, e@f`; commas inside quotes or angle brackets do not split. A part
/// that is not exactly `name <addr>` or a bare address is shown whole as an address, never partially.
fn addrs(header: &str) -> Vec<Addr> {
    let mut parts = vec![];
    let (mut cur, mut quoted, mut angle) = (String::new(), false, false);
    for c in header.chars() {
        match c {
            '"' => quoted = !quoted,
            '<' if !quoted => angle = true,
            '>' if !quoted => angle = false,
            ',' if !quoted && !angle => {
                parts.push(std::mem::take(&mut cur));
                continue;
            }
            _ => {}
        }
        cur.push(c);
    }
    parts.push(cur);
    parts
        .iter()
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .map(|p| match (p.rfind('<'), p.rfind('>')) {
            (Some(a), Some(b))
                if a < b && p[b + 1..].trim().is_empty() && !p[a + 1..b].contains('<') =>
            {
                let name = p[..a].trim().trim_matches('"').trim();
                let addr = p[a + 1..b].trim().to_string();
                let name = (!name.is_empty()).then(|| name.to_string());
                let (flagged, lookalike) = name.as_deref().map_or((false, false), |n| {
                    let real = links::addr_host(&addr);
                    let shown = links::domains_in(n);
                    let cmps: Vec<_> = shown.iter().map(|d| links::compare(d, &real)).collect();
                    (
                        cmps.iter().any(|c| *c != links::Cmp::Same)
                            || (n.contains('@') && shown.is_empty()),
                        cmps.contains(&links::Cmp::Lookalike),
                    )
                });
                Addr {
                    name,
                    addr,
                    display_name_has_address: flagged,
                    lookalike,
                }
            }
            _ => Addr {
                name: None,
                addr: p.to_string(),
                display_name_has_address: false,
                lookalike: false,
            },
        })
        .collect()
}

fn render_addrs(list: &[Addr]) -> String {
    list.iter()
        .map(|a| {
            let addr = escape(&links::strip_format(&a.addr));
            match &a.name {
                Some(n) => format!(
                    "<span class=\"rm-name\">{}</span> <span class=\"rm-addr\">&lt;{addr}&gt;</span>{}",
                    escape(&links::strip_format(n)),
                    if a.lookalike {
                        " <span class=\"rm-warn\" title=\"The name shows a lookalike of the real address\">\u{26A0} name imitates the real address</span>"
                    } else if a.display_name_has_address {
                        " <span class=\"rm-warn\" title=\"The name shows an address that is not the real one\">\u{26A0} name shows another address</span>"
                    } else {
                        ""
                    }
                ),
                None => format!("<span class=\"rm-addr\">{addr}</span>"),
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn format_utc(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Howard Hinnant's civil-from-days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02} UTC",
        rem / 3600,
        rem % 3600 / 60
    )
}

const PAGE_CSS: &str = "\
:root{color-scheme:light;--bg:#f0f1f4;--card:#fff;--fg:#1b1b1f;--muted:#6b6b76;--line:#dcdce2;--accent:#2a5bd7}\
:root[data-theme=dark]{color-scheme:dark;--bg:#121314;--card:#202026;--fg:#e8e8ee;--muted:#9a9aa6;--line:#35353d;--accent:#7aa2ff}\
body{margin:0;padding:12px 16px 48px;background:var(--bg);color:var(--fg);font:14px/1.4 -apple-system,Helvetica,sans-serif}\
.rm-subject{font-size:20px;font-weight:600;margin:8px 0 14px}\
.rm-msg{background:var(--card);border:1px solid var(--line);border-radius:8px;margin:0 0 10px;overflow:hidden}\
.rm-msg>summary{display:flex;gap:12px;align-items:baseline;padding:8px 12px;cursor:default;list-style:none}\
.rm-msg>summary::-webkit-details-marker{display:none}\
.rm-msg[open]>summary{border-bottom:1px solid var(--line)}\
.rm-from{font-weight:500;white-space:nowrap}.rm-unread .rm-from{font-weight:700}\
.rm-snippet{flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;color:var(--muted)}\
.rm-msg[open] .rm-snippet{visibility:hidden}\
.rm-date{color:var(--muted);white-space:nowrap;font-size:12px}\
.rm-head{padding:8px 12px;font-size:12px;color:var(--muted);border-bottom:1px solid var(--line)}\
.rm-row{display:flex;gap:8px}.rm-label{width:72px;flex:none}.rm-name{color:var(--fg)}.rm-att{border:1px solid var(--line);border-radius:4px;padding:0 4px}\
.rm-warn{color:#b45309;font-weight:600}\
.rm-clip{display:block;position:relative;contain:layout paint;overflow:clip}\
.rm-body{display:block}";

const SHADOW_CSS: &str = "\
:host{all:initial;display:block;overflow-x:auto;contain:content}\
:where(.rm-email){display:block;box-sizing:border-box;font:14px -apple-system,Helvetica,sans-serif;line-height:normal;\
background:#fff;color:#1b1b1f;color-scheme:light;overflow-wrap:break-word}\
:where(.rm-email.rm-adaptive){background:Canvas;color:CanvasText;color-scheme:light dark}\
:where(.rm-email.rm-plain){padding:12px 16px}\
:where(.rm-email.rm-html){padding:12px 0}\
:where(.rm-email img){max-width:100%;height:auto}\
.rm-text{white-space:pre-wrap;font:13px/1.5 ui-monospace,Menlo,monospace}\
.rm-quote{margin:6px 0;border-left:3px solid #8884;padding-left:8px}\
.rm-quote>summary{cursor:default;opacity:.7;font:12px -apple-system,Helvetica,sans-serif}\
.rm-pending{opacity:.7}\
.rm-status{font-style:italic}\
.rm-notice{font:12px -apple-system,Helvetica,sans-serif;padding:6px 8px;margin-bottom:8px;background:#8882;border-radius:4px}";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_format() {
        assert_eq!(format_utc(0), "1970-01-01 00:00 UTC");
        assert_eq!(format_utc(1_797_000_000_000), "2026-12-11 14:40 UTC");
    }

    #[test]
    fn address_split() {
        let a = addrs(r#""Doe, Jo" <jo@x.example>, b@y.example, Al <al@z.example>"#);
        assert_eq!(a.len(), 3);
        assert_eq!(a[0].name.as_deref(), Some("Doe, Jo"));
        assert_eq!(a[1].addr, "b@y.example");
    }

    #[test]
    fn address_text_after_bracket_is_not_dropped() {
        let a = addrs("<script>@x.example");
        assert_eq!(a.len(), 1);
        assert_eq!(
            (a[0].name.as_deref(), a[0].addr.as_str()),
            (None, "<script>@x.example")
        );
        assert!(render_addrs(&a).contains("&lt;script&gt;@x.example"));
    }

    #[test]
    fn display_name_with_another_address_is_flagged() {
        for (h, flagged) in [
            ("\"ceo@company.example\" <attacker@evil.example>", true),
            ("support@bank.com <x@evil.example>", true),
            ("Bank bank.com <x@evil.example>", true),
            ("ceo@company.example <ceo@company.example>", false),
            ("Mail @ home <x@evil.example>", true),
            ("Alex Doe <a@x.example>", false),
            ("\"service@paypal.com\" <service@paypa1.com>", true),
        ] {
            assert_eq!(addrs(h)[0].display_name_has_address, flagged, "{h}");
        }
        assert!(render_addrs(&addrs("a@bank.com <x@evil.example>")).contains("rm-warn"));
        let a = addrs("\"service@paypal.com\" <service@paypa1.com>");
        assert!(a[0].lookalike);
        assert!(render_addrs(&a).contains("imitates the real address"));
        assert!(!addrs("a@bank.com <x@evil.example>")[0].lookalike);
    }
}
