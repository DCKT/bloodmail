//! Plain-text shaping for the reader. Only the text part of a body is ever shown; the stored
//! `html_unsanitized` is untrusted markup and stays out of this module on purpose.

const MAX_BODY_CHARS: usize = 200_000;

/// The name part of `Name <addr>`, or the address.
pub fn display_name(from: &str) -> String {
    match from.split_once('<') {
        Some((name, _)) if !name.trim().trim_matches('"').trim().is_empty() => {
            name.trim().trim_matches('"').trim().to_string()
        }
        Some((_, rest)) => rest.trim_end_matches('>').trim().to_string(),
        None => from.trim().to_string(),
    }
}

/// At most `max` chars of `s`, ending in an ellipsis when cut. List rows are a single clipped
/// line, so shaping more than fits only costs frame time.
pub fn clip(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        None => s.to_string(),
        Some((at, _)) => {
            let mut out = s[..at].trim_end().to_string();
            out.push('…');
            out
        }
    }
}

/// The text of a message body ready for a wrapped text view.
pub fn body_text(text: Option<&str>) -> String {
    let Some(t) = text.map(str::trim).filter(|t| !t.is_empty()) else {
        return "(no text content)".into();
    };
    let mut out = String::with_capacity(t.len().min(MAX_BODY_CHARS));
    for (chars, c) in t.chars().filter(|c| *c != '\r').enumerate() {
        if chars >= MAX_BODY_CHARS {
            out.push_str("\n[message truncated]");
            break;
        }
        // Control characters other than newline and tab would draw as boxes.
        out.push(if c.is_control() && c != '\n' && c != '\t' {
            ' '
        } else {
            c
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(display_name("Ann <ann@x.org>"), "Ann");
        assert_eq!(display_name("\"Ann B\" <ann@x.org>"), "Ann B");
        assert_eq!(display_name("<ann@x.org>"), "ann@x.org");
        assert_eq!(display_name("ann@x.org"), "ann@x.org");
    }

    #[test]
    fn clipping() {
        assert_eq!(clip("abc", 3), "abc");
        assert_eq!(clip("abcd", 3), "abc…");
        assert_eq!(clip("ééééé", 2), "éé…");
    }

    #[test]
    fn bodies() {
        assert_eq!(body_text(None), "(no text content)");
        assert_eq!(body_text(Some("  \n ")), "(no text content)");
        assert_eq!(body_text(Some("a\r\nb\u{7}c")), "a\nb c");
        let long = "x".repeat(MAX_BODY_CHARS + 10);
        assert!(body_text(Some(&long)).ends_with("[message truncated]"));
    }
}
