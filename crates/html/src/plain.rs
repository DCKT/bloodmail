//! Plain-text mail as markup: escaped, URLs linkified through the document's token table, `>` blocks collapsed.

use crate::links::strip_format;
use crate::sanitize::LinkTable;

pub(crate) fn escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            c => o.push(c),
        }
    }
    o
}

fn mint(links: &LinkTable, url: &str) -> usize {
    links.lock().unwrap().mint(url.to_string())
}

fn url_len(s: &str) -> usize {
    let end = s
        .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\''))
        .unwrap_or(s.len());
    let mut url = &s[..end];
    while let Some(c) = url.chars().next_back() {
        let close = matches!(c, ')' | ']' | '}');
        let open = match c {
            ')' => '(',
            ']' => '[',
            _ => '{',
        };
        let unbalanced = close && url.matches(c).count() > url.matches(open).count();
        if matches!(c, '.' | ',' | ';' | ':' | '!' | '?') || unbalanced {
            url = &url[..url.len() - c.len_utf8()];
        } else {
            break;
        }
    }
    url.len()
}

/// Earliest linkable start at or after `from`: `http(s)://`, `www.` and `mailto:` (the last two only at a word start).
fn next_start(line: &str, lower: &str, from: usize) -> Option<(usize, usize)> {
    let mut best: Option<(usize, usize)> = None;
    for (p, min_after) in [("http://", 1), ("https://", 1), ("www.", 1), ("mailto:", 3)] {
        let mut at = from;
        while let Some(i) = lower[at..].find(p) {
            let i = at + i;
            at = i + 1;
            let word_start = line[..i].chars().next_back().is_none_or(|c| {
                !(c.is_alphanumeric() || matches!(c, '.' | '/' | '@' | '-' | '_' | ':' | '%'))
            });
            if p.starts_with("http") || word_start {
                if best.is_none_or(|(b, _)| i < b) {
                    best = Some((i, p.len() + min_after));
                }
                break;
            }
        }
    }
    best
}

fn linkify(line: &str, links: &LinkTable) -> String {
    let lower = line.to_ascii_lowercase();
    let mut out = String::with_capacity(line.len());
    let (mut at, mut from) = (0, 0);
    while let Some((i, min)) = next_start(line, &lower, from) {
        let len = url_len(&line[i..]);
        from = i + 1;
        if len < min {
            continue;
        }
        // Format characters are invisible: drop them so the visible text is exactly what is linked.
        let url = &strip_format(&line[i..i + len]);
        let target = if lower[i..].starts_with("www.") {
            format!("https://{url}")
        } else {
            url.to_string()
        };
        if lower[i..].starts_with("mailto:") && !url.contains('@') {
            continue;
        }
        out.push_str(&escape(&line[at..i]));
        let n = mint(links, &target);
        out.push_str(&format!(
            "<a href=\"rm-link:{n}\" rel=\"noopener noreferrer\">{}</a>",
            escape(url)
        ));
        at = i + len;
        from = at;
    }
    out.push_str(&escape(&line[at..]));
    out
}

fn quoted(line: &str) -> bool {
    line.trim_start().starts_with('>')
}

pub(crate) fn render(text: &str, links: &LinkTable) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < lines.len() {
        let q = quoted(lines[i]);
        let start = i;
        while i < lines.len() && quoted(lines[i]) == q {
            i += 1;
        }
        let block: Vec<String> = lines[start..i].iter().map(|l| linkify(l, links)).collect();
        let block = block.join("\n");
        if q {
            out.push_str(&format!(
                "<details class=\"rm-quote\"><summary>Show quoted text ({} lines)</summary><div class=\"rm-text\">{block}</div></details>",
                i - start
            ));
        } else {
            out.push_str(&format!("<div class=\"rm-text\">{block}</div>"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linkify_trims_punctuation_and_escapes() {
        let t = crate::sanitize::new_table(0);
        let h = render("See (https://a.example/x?a=1&b=2). <b>no</b> http://", &t);
        assert_eq!(
            t.lock().unwrap().urls.as_slice(),
            ["https://a.example/x?a=1&b=2"]
        );
        assert!(h.contains("&lt;b&gt;no") && !h.contains("<b>"));
        assert!(h.contains(">https://a.example/x?a=1&amp;b=2</a>)."));
    }

    #[test]
    fn linkify_table() {
        let cases = [
            (
                "(see https://a.example/a_(b))",
                vec!["https://a.example/a_(b)"],
            ),
            (
                "go www.example.org/x, now",
                vec!["https://www.example.org/x"],
            ),
            ("mail mailto:a@b.example.", vec!["mailto:a@b.example"]),
            (
                "bad https://evil.example\u{200B}.bank.com/x",
                vec!["https://evil.example.bank.com/x"],
            ),
            ("javascript:alert(1) and data:text/html,x", vec![]),
            ("notwww.example.org and xwww.a.b", vec![]),
            ("mailto: nobody", vec![]),
        ];
        for (text, want) in cases {
            let t = crate::sanitize::new_table(0);
            let h = render(text, &t);
            assert_eq!(t.lock().unwrap().urls, want, "{text} -> {h}");
        }
    }

    #[test]
    fn quotes_collapse() {
        let t = crate::sanitize::new_table(0);
        let h = render("Hi\n> old\n> older\nBye", &t);
        assert_eq!(h.matches("<details").count(), 1);
        assert!(h.contains("(2 lines)"));
        assert!(h.starts_with("<div class=\"rm-text\">Hi</div>"));
        assert!(h.ends_with("<div class=\"rm-text\">Bye</div>"));
    }
}
