//! A guard for input that html5ever and ammonia handle in quadratic time (deeply nested elements: 23 s at 100,000
//! `<div>`s). It runs html5ever's own tokenizer, so comments, quoted attributes and raw-text elements are read
//! exactly as the parser will read them, and keeps an approximate stack of open elements with O(1) membership,
//! so an end tag that closes nothing costs nothing.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use html5ever::LocalName;
use html5ever::tendril::StrTendril;
use html5ever::tokenizer::states::RawKind;
use html5ever::tokenizer::{
    BufferQueue, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer, TokenizerOpts,
};

/// More element nesting than this is rendered as text. Real mail nests a few dozen levels; build time at this
/// depth is a few milliseconds.
pub(crate) const MAX_NESTING: usize = 2000;
/// Backstop for flat but enormous documents.
pub(crate) const MAX_ELEMENTS: usize = 200_000;

const VOID: [&str; 14] = [
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];
/// The parser closes these implicitly, so unclosed ones (common in real mail) do not nest.
const IMPLIED: [&str; 14] = [
    "p", "li", "dt", "dd", "tr", "td", "th", "tbody", "thead", "tfoot", "option", "colgroup",
    "html", "body",
];

#[derive(Default)]
struct Probe {
    stack: RefCell<Vec<LocalName>>,
    open: RefCell<HashMap<LocalName, u32>>,
    elements: Cell<usize>,
    exceeded: Cell<bool>,
}

struct Sink<'a>(&'a Probe);

impl TokenSink for Sink<'_> {
    type Handle = ();

    fn process_token(&self, token: Token, _line: u64) -> TokenSinkResult<()> {
        let p = self.0;
        let Token::TagToken(tag) = token else {
            return TokenSinkResult::Continue;
        };
        let name: &str = &tag.name;
        match tag.kind {
            TagKind::StartTag => {
                p.elements.set(p.elements.get() + 1);
                if p.elements.get() > MAX_ELEMENTS {
                    p.exceeded.set(true);
                }
                // What the tree builder would switch the tokenizer to; those elements never nest.
                let raw = match name {
                    "title" | "textarea" => Some(TokenSinkResult::RawData(RawKind::Rcdata)),
                    "style" | "xmp" | "iframe" | "noembed" | "noframes" | "noscript" => {
                        Some(TokenSinkResult::RawData(RawKind::Rawtext))
                    }
                    "script" => Some(TokenSinkResult::RawData(RawKind::ScriptData)),
                    "plaintext" => Some(TokenSinkResult::Plaintext),
                    _ => None,
                };
                if let Some(r) = raw {
                    return r;
                }
                if !VOID.contains(&name) && !IMPLIED.contains(&name) {
                    let mut stack = p.stack.borrow_mut();
                    stack.push(tag.name.clone());
                    *p.open.borrow_mut().entry(tag.name.clone()).or_insert(0) += 1;
                    if stack.len() > MAX_NESTING {
                        p.exceeded.set(true);
                    }
                }
            }
            TagKind::EndTag => {
                let mut open = p.open.borrow_mut();
                if open.get(&tag.name).is_some_and(|n| *n > 0) {
                    let mut stack = p.stack.borrow_mut();
                    while let Some(top) = stack.pop() {
                        if let Some(n) = open.get_mut(&top) {
                            *n -= 1;
                        }
                        if top == tag.name {
                            break;
                        }
                    }
                }
            }
        }
        TokenSinkResult::Continue
    }
}

/// True when `html` nests deeper than [`MAX_NESTING`] or has more than [`MAX_ELEMENTS`] elements.
pub(crate) fn too_complex(html: &str) -> bool {
    const CHUNK: usize = 64 * 1024;
    let probe = Probe::default();
    let tokenizer = Tokenizer::new(Sink(&probe), TokenizerOpts::default());
    let queue = BufferQueue::default();
    let mut at = 0;
    while at < html.len() && !probe.exceeded.get() {
        let mut end = (at + CHUNK).min(html.len());
        while !html.is_char_boundary(end) {
            end += 1;
        }
        queue.push_back(StrTendril::from_slice(&html[at..end]));
        let _ = tokenizer.feed(&queue);
        at = end;
    }
    if !probe.exceeded.get() {
        tokenizer.end();
    }
    probe.exceeded.get()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bypasses_of_a_naive_counter_are_caught() {
        let n = 100_000;
        for (name, html) in [
            ("div", "<div>".repeat(n)),
            ("div-p", "<div><p>".repeat(n / 2)),
            ("ignored end tags", "<div></span>".repeat(n)),
            ("quoted >", "<div title=\"</a>\">".repeat(n)),
            ("--!> comment", format!("<!----!>{}", "<div>".repeat(n))),
            (
                "raw text",
                format!("<style><!--</style>{}-->", "<div>".repeat(n)),
            ),
            ("flat", "<br><img><hr>".repeat(100_000)),
        ] {
            let t = std::time::Instant::now();
            let r = too_complex(&html);
            assert!(t.elapsed().as_secs_f64() < 1.0, "{name} {:?}", t.elapsed());
            assert!(r, "{name} must fall back");
        }
    }

    #[test]
    fn real_shapes_pass() {
        assert!(!too_complex(&format!(
            "<table>{}</table>{}",
            "<tr><td>x".repeat(5000),
            "<p>para".repeat(5000)
        )));
        assert!(!too_complex(&format!(
            "{}x{}",
            "<div>".repeat(1900),
            "</div>".repeat(1900)
        )));
        assert!(!too_complex(
            "<style>a{}</style><div>x</div>".repeat(5000).as_str()
        ));
        assert!(too_complex(&"<div>".repeat(2100)));
    }

    /// A shallow, table-heavy newsletter of about 1 MB.
    fn newsletter() -> String {
        let row = "<table width=\"100%\"><tr><td style=\"padding:8px\"><div><span>Row text</span> <a href=\"https://x.example/a\">link</a><br><img src=\"cid:a\"></div></td><td><p>cell<p>more</td></tr></table>";
        let mut s = String::from("<html><body><table width=\"600\"><tr><td>");
        while s.len() < 1_000_000 {
            s.push_str(row);
        }
        s.push_str("</td></tr></table></body></html>");
        s
    }

    #[test]
    fn a_one_megabyte_newsletter_is_not_simplified() {
        let html = newsletter();
        let t = std::time::Instant::now();
        let r = too_complex(&html);
        eprintln!("pre-pass over {} bytes: {:?}", html.len(), t.elapsed());
        assert!(!r);
        assert!(html.matches('<').count() > 30_000);
    }
}
