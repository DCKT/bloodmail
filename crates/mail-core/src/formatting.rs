//! Draft formatting stores byte ranges, never HTML supplied by an editor or sender.
use crate::{Error, Result};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum TextStyle {
    Bold,
    Italic,
    Underline,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct FormatRange {
    pub start: usize,
    pub end: usize,
    pub style: TextStyle,
}

impl FormatRange {
    pub fn valid_for(&self, body: &str) -> bool {
        self.start < self.end && body.get(self.start..self.end).is_some()
    }
}

const WRAP: &str = "<div style=\"white-space:pre-wrap\">";
const TAGS: [(TextStyle, &str, &str); 3] = [
    (TextStyle::Bold, "<strong>", "</strong>"),
    (TextStyle::Italic, "<em>", "</em>"),
    (TextStyle::Underline, "<u>", "</u>"),
];

fn escape(ch: char) -> Option<&'static str> {
    match ch {
        '&' => Some("&amp;"),
        '<' => Some("&lt;"),
        '>' => Some("&gt;"),
        '"' => Some("&quot;"),
        '\'' => Some("&#39;"),
        '\n' => Some("<br>"),
        _ => None,
    }
}

pub(crate) fn html(body: &str, ranges: &[FormatRange]) -> Result<String> {
    // Crossing marks become independently balanced runs at each range boundary.
    let mut changes = Vec::with_capacity(ranges.len() * 2);
    for range in ranges {
        if !range.valid_for(body) {
            return Err(Error::Decode("invalid formatting range".into()));
        }
        changes.push((range.start, range.style, 1i64));
        changes.push((range.end, range.style, -1));
    }
    changes.sort_unstable_by_key(|event| event.0);
    let mut out = String::from(WRAP);
    let mut active = [0i64; 3];
    let mut start = 0;
    for (end, style, delta) in changes
        .into_iter()
        .chain([(body.len(), TextStyle::Bold, 0)])
    {
        if end > start {
            for &(style, open, _) in &TAGS {
                if active[style as usize] > 0 {
                    out.push_str(open)
                }
            }
            for (i, ch) in body[start..end].char_indices() {
                if ch == '\r' && body[start + i..].starts_with("\r\n") {
                    continue;
                }
                if let Some(entity) = escape(ch) {
                    out.push_str(entity)
                } else if ch == '\r' {
                    out.push_str("<br>")
                } else {
                    out.push(ch)
                }
            }
            for &(style, _, close) in TAGS.iter().rev() {
                if active[style as usize] > 0 {
                    out.push_str(close)
                }
            }
        }
        active[style as usize] += delta;
        start = end;
    }
    out.push_str("</div>");
    Ok(out)
}

// Recognize only our own tags while matching every character against the plain
// fallback. Other clients' HTML remains subject to ordinary plain-text import.
pub(crate) fn recover(body: &str, html: &str) -> Option<Vec<FormatRange>> {
    let mut rest = html.trim_end().strip_prefix(WRAP)?.strip_suffix("</div>")?;
    let mut ranges: Vec<FormatRange> = Vec::new();
    let mut active = [None; 3];
    let mut previous: [Option<usize>; 3] = [None; 3];
    let mut pos = 0;
    while !rest.is_empty() {
        if let Some(&(style, open, close)) = TAGS
            .iter()
            .find(|(_, open, close)| rest.starts_with(open) || rest.starts_with(close))
        {
            let index = style as usize;
            if let Some(tail) = rest.strip_prefix(open) {
                if active[index].replace(pos).is_some() {
                    return None;
                }
                rest = tail;
            } else {
                let start = active[index].take()?;
                if start == pos {
                    return None;
                }
                if let Some(i) = previous[index]
                    && ranges[i].end == start
                {
                    ranges[i].end = pos;
                } else {
                    previous[index] = Some(ranges.len());
                    ranges.push(FormatRange {
                        start,
                        end: pos,
                        style,
                    });
                }
                rest = rest.strip_prefix(close)?;
            }
        } else {
            let ch = body[pos..].chars().next()?;
            rest = match escape(ch) {
                Some(entity) => rest.strip_prefix(entity)?,
                None => rest.strip_prefix(ch)?,
            };
            pos += ch.len_utf8();
        }
    }
    (pos == body.len() && active.iter().all(Option::is_none)).then_some(ranges)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Draft;
    #[test]
    fn rich_alternatives_roundtrip_unicode_and_line_breaks() {
        let mut d = Draft::new();
        for body in [
            "café",
            "café\n",
            "café\n\n",
            "café\r\nnext\r\n",
            "café\rnext",
            "café\r",
            "café <script>\n\n \"'&",
        ] {
            d.body = body.into();
            d.formatting = vec![FormatRange {
                start: 0,
                end: body.len(),
                style: TextStyle::Italic,
            }];
            let raw = d.render(&"me@example.com".into(), 12, 10).unwrap();
            assert_eq!(raw, d.render(&"me@example.com".into(), 12, 10).unwrap());
            let parsed = mail_parser::MessageParser::default()
                .parse(raw.as_bytes())
                .unwrap();
            let html = parsed.html_bodies().next().unwrap();
            assert!(!html.contains("<script>"));
            let parsed = Draft::remote(raw.as_bytes(), "t".into()).unwrap();
            assert_eq!(parsed.body, body.replace("\r\n", "\n").replace('\r', "\n"));
            assert_eq!(
                parsed.formatting,
                [FormatRange {
                    start: 0,
                    end: parsed.body.len(),
                    style: TextStyle::Italic
                }]
            );
        }
    }

    #[test]
    fn crossing_marks_balance_and_unrecognized_markup_is_ignored() {
        let ranges = [
            FormatRange {
                start: 0,
                end: 3,
                style: TextStyle::Bold,
            },
            FormatRange {
                start: 1,
                end: 4,
                style: TextStyle::Underline,
            },
        ];
        let rendered = html("abcd", &ranges).unwrap();
        assert_eq!(
            rendered,
            format!("{WRAP}<strong>a</strong><strong><u>bc</u></strong><u>d</u></div>")
        );
        assert_eq!(recover("abcd", &rendered).unwrap(), ranges);
        assert!(recover("abd", &rendered).is_none());
        assert!(recover("abcd", &rendered.replace("<u>", "<img>")).is_none());
        assert!(recover("abcd", "<strong>abcd</strong>").is_none());
    }

    #[test]
    fn malformed_formatting_is_rejected_before_render() {
        let mut d = Draft::new();
        d.body = "é".into();
        for (start, end) in [(0, 1), (2, 0), (1, 2), (0, 0), (0, usize::MAX)] {
            d.formatting = vec![FormatRange {
                start,
                end,
                style: TextStyle::Bold,
            }];
            assert!(d.validate(&"me@example.com".into()).is_err());
            assert!(d.mime(&"me@example.com".into()).is_err());
        }
    }
}
