//! MIME parsing on top of `mail-parser`.

use mail_parser::{AddressList, MessageParser, PartKind};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedMessage {
    /// Plain text. For html-only mail this is mail-parser's html-to-text
    /// conversion, so search and the plain reader always have something.
    /// Forwarded (message/rfc822) attachments are appended.
    pub text: Option<String>,
    /// Only a real `text/html` part, never synthesized from plain text.
    /// Untrusted: must be sanitized before rendering.
    pub html: Option<String>,
    pub attachment_names: Vec<String>,
}

pub fn parse_raw(raw: &[u8]) -> Option<ParsedMessage> {
    let msg = MessageParser::default().parse(raw)?;
    let mut text: Vec<String> = msg.text_bodies().map(|t| t.into_owned()).collect();
    let html = message_html(&msg);
    let mut names = Vec::new();
    for (name, a) in visible_attachments(&msg, &html) {
        names.push(name);
        if let Some(inner) = a.nested() {
            let subject = inner.subject().unwrap_or("(no subject)");
            let body: Vec<_> = inner.text_bodies().collect();
            text.push(format!(
                "--- Forwarded message ---\nSubject: {subject}\n\n{}",
                body.join("\n")
            ));
        }
    }
    Some(ParsedMessage {
        text: (!text.is_empty()).then(|| text.join("\n")),
        html: (!html.is_empty()).then_some(html),
        attachment_names: names,
    })
}

fn message_html(msg: &mail_parser::Message<'_>) -> String {
    msg.html_body()
        .filter(|p| matches!(p.kind(), PartKind::Html))
        .filter_map(|p| p.text())
        .collect::<Vec<_>>()
        .join("\n")
}

fn visible_attachments<'a>(
    msg: &'a mail_parser::Message<'_>,
    html: &str,
) -> impl Iterator<Item = (String, mail_parser::MessagePart<'a>)> {
    // Outlook assigns CIDs to ordinary attachments. Hide only embedded parts.
    let referenced = cid_references(html);
    msg.attachments().filter_map(move |a| {
        let name = if let Some(inner) = a.nested() {
            format!("{}.eml", inner.subject().unwrap_or("(no subject)"))
        } else if a.content_id().is_some_and(|cid| {
            referenced.contains(&cid.trim().trim_matches(['<', '>']).to_ascii_lowercase())
        }) {
            return None;
        } else {
            a.attachment_name()
                .filter(|n| !n.is_empty())
                .unwrap_or("(unnamed)")
                .to_string()
        };
        // SQLite stores one name per line.
        Some((name.replace(['\r', '\n'], " "), a))
    })
}

/// Decode only visible files for forwarding. A cache mismatch fails the whole operation.
pub fn forward_attachments(
    raw: &[u8],
    expected: &[String],
) -> crate::Result<Vec<crate::Attachment>> {
    let invalid = || crate::Error::Decode("original attachments unavailable".into());
    let msg = MessageParser::default().parse(raw).ok_or_else(invalid)?;
    let html = message_html(&msg);
    if !visible_attachments(&msg, &html)
        .map(|(name, _)| name)
        .eq(expected.iter().cloned())
    {
        return Err(invalid());
    }
    crate::attachment::decode(visible_attachments(&msg, &html))
}

/// The ordinal is in the same order as ParsedMessage::attachment_names.
/// Reject stale metadata and malformed transfer encodings instead of saving corrupt data.
pub fn attachment_bytes(raw: &[u8], ordinal: usize, expected: &str) -> Option<Vec<u8>> {
    let msg = MessageParser::default().parse(raw)?;
    let (name, part) = visible_attachments(&msg, &message_html(&msg)).nth(ordinal)?;
    if name != expected {
        return None;
    }
    let (data, issues) = part.decoded_checked();
    issues.is_empty().then(|| data.into_owned())
}

/// Parts of a raw message that carry a Content-ID, keyed by the lowercase id without angle brackets
/// (the form the `html` crate looks `cid:` references up with). Only parse when the HTML references `cid:`.
pub fn cid_parts(raw: &[u8]) -> std::collections::HashMap<String, Vec<u8>> {
    let mut out = std::collections::HashMap::new();
    let Some(msg) = MessageParser::default().parse(raw) else {
        return out;
    };
    for part in msg.parts() {
        if let Some(cid) = part.content_id() {
            let key = cid.trim().trim_matches(['<', '>']).to_ascii_lowercase();
            out.entry(key)
                .or_insert_with(|| part.decoded().into_owned());
        }
    }
    out
}

/// Whole ids after `cid:` in the HTML (so `cid:logo12` does not reference `logo1`).
fn cid_references(html: &str) -> std::collections::HashSet<String> {
    let lower = html.to_ascii_lowercase();
    let mut out = std::collections::HashSet::new();
    let mut rest = lower.as_str();
    while let Some(i) = rest.find("cid:") {
        rest = &rest[i + 4..];
        let end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ')' | '>' | '<' | ','))
            .unwrap_or(rest.len());
        out.insert(rest[..end].to_string());
    }
    out
}

fn format_addresses(list: Option<AddressList<'_>>) -> Option<String> {
    let list = list?;
    let parts: Vec<String> = list
        .mailboxes()
        .map(|m| match (m.name(), m.address()) {
            (Some(n), Some(a)) => format!("{n} <{a}>"),
            (None, Some(a)) => a.to_string(),
            (Some(n), None) => n.to_string(),
            (None, None) => String::new(),
        })
        .filter(|s| !s.is_empty())
        .collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

/// Decodes RFC 2047 encoded words in a metadata header value (Gmail may hand
/// them back raw). Falls back to the input when it cannot be parsed.
pub fn decode_header(name: &str, value: &str) -> String {
    if !value.contains("=?") {
        return value.to_string();
    }
    let block = format!("{name}: {value}\r\n\r\n");
    let Some(msg) = MessageParser::default().parse_headers(block.as_bytes()) else {
        return value.to_string();
    };
    let decoded = match name.to_ascii_lowercase().as_str() {
        "subject" => msg.subject().map(str::to_string),
        "from" => format_addresses(msg.from()),
        "to" => format_addresses(msg.to()),
        "cc" => format_addresses(msg.cc()),
        _ => None,
    };
    decoded.unwrap_or_else(|| value.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use mail_builder::MessageBuilder;
    use mail_builder::headers::address::Address;

    fn base() -> MessageBuilder<'static> {
        MessageBuilder::new()
            .from(Address::new_address(Some("Ann"), "ann@example.com"))
            .to(Address::new_address(Some("Bob"), "bob@example.com"))
            .subject("hello")
    }

    #[test]
    fn cid_parts_are_keyed_by_normalized_content_id() {
        let raw = base()
            .html_body("<img src=\"cid:Logo@Mail\">")
            .inline("image/png", "Logo@Mail", b"\x89PNG\r\n\x1a\nxx".to_vec())
            .write_to_vec()
            .unwrap();
        let parts = cid_parts(&raw);
        assert_eq!(
            parts.get("logo@mail").map(|b| &b[..4]),
            Some(&b"\x89PNG"[..])
        );
        assert!(cid_parts(b"not a message").is_empty());
    }

    #[test]
    fn plain_only() {
        let raw = base().text_body("just text").write_to_vec().unwrap();
        let p = parse_raw(&raw).unwrap();
        assert_eq!(p.text.as_deref().map(str::trim), Some("just text"));
        assert_eq!(p.html, None);
        assert!(p.attachment_names.is_empty());
    }

    #[test]
    fn html_only_gets_converted_text() {
        let raw = base()
            .html_body("<html><body><p>Hi <b>there</b></p></body></html>")
            .write_to_vec()
            .unwrap();
        let p = parse_raw(&raw).unwrap();
        assert!(p.html.as_deref().unwrap().contains("<b>there</b>"));
        assert!(p.text.as_deref().unwrap().contains("Hi"));
        assert!(!p.text.as_deref().unwrap().contains("<b>"));
    }

    #[test]
    fn multipart_alternative() {
        let raw = base()
            .text_body("plain version")
            .html_body("<p>html version</p>")
            .write_to_vec()
            .unwrap();
        let p = parse_raw(&raw).unwrap();
        assert!(p.text.unwrap().contains("plain version"));
        assert!(p.html.unwrap().contains("html version"));
    }

    #[test]
    fn attachment_is_listed_not_in_body() {
        let raw = base()
            .text_body("see attached")
            .attachment("application/pdf", "report.pdf", b"%PDF-1.4 fake".to_vec())
            .write_to_vec()
            .unwrap();
        let p = parse_raw(&raw).unwrap();
        assert_eq!(p.attachment_names, vec!["report.pdf"]);
        assert!(!p.text.unwrap().contains("PDF"));
    }

    #[test]
    fn attachment_order_and_transfer_decoding() {
        let raw = base()
            .text_body("see attached")
            .attachment("application/octet-stream", "same.bin", vec![0, 255, 1])
            .attachment("application/octet-stream", "same.bin", vec![2, 3])
            .write_to_vec()
            .unwrap();
        assert_eq!(
            parse_raw(&raw).unwrap().attachment_names,
            ["same.bin", "same.bin"]
        );
        assert_eq!(attachment_bytes(&raw, 0, "same.bin").unwrap(), [0, 255, 1]);
        assert_eq!(attachment_bytes(&raw, 1, "same.bin").unwrap(), [2, 3]);
        assert!(attachment_bytes(&raw, 1, "different").is_none());
        assert!(attachment_bytes(&raw, 2, "same.bin").is_none());
    }

    #[test]
    fn latin1_charset_is_decoded() {
        let raw = b"From: a@example.com\r\nTo: b@example.com\r\nSubject: caf\xe9\r\n\
Content-Type: text/plain; charset=ISO-8859-1\r\nContent-Transfer-Encoding: 8bit\r\n\r\ncaf\xe9 cr\xe8me\r\n";
        let p = parse_raw(raw).unwrap();
        assert!(p.text.unwrap().contains("café crème"));
    }

    #[test]
    fn latin1_quoted_printable_via_builder() {
        let raw = b"From: a@example.com\r\nSubject: x\r\nMIME-Version: 1.0\r\n\
Content-Type: text/plain; charset=\"iso-8859-1\"\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\nna=EFve =E9t=E9\r\n";
        let p = parse_raw(raw).unwrap();
        assert!(p.text.unwrap().contains("naïve été"));
    }

    #[test]
    fn encoded_word_subject() {
        let raw = base()
            .subject("Réunion à 14h ☕")
            .text_body("x")
            .write_to_vec()
            .unwrap();
        assert!(String::from_utf8_lossy(&raw).contains("=?"));
        let msg = MessageParser::default().parse(&raw).unwrap();
        assert_eq!(msg.subject(), Some("Réunion à 14h ☕"));
    }

    #[test]
    fn decodes_metadata_headers() {
        assert_eq!(
            decode_header("Subject", "=?UTF-8?B?UsOpdW5pb24=?="),
            "Réunion"
        );
        assert_eq!(
            decode_header("From", "=?UTF-8?Q?Ren=C3=A9?= <rene@example.com>"),
            "René <rene@example.com>"
        );
        assert_eq!(
            decode_header("Date", "Mon, 1 Jan 2024 10:00:00 +0000"),
            "Mon, 1 Jan 2024 10:00:00 +0000"
        );
    }

    fn b64(b: &[u8]) -> String {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(b)
    }

    fn cjk(charset: &str, subject: &[u8], body: &[u8]) -> (Option<String>, String) {
        let mut raw = format!(
            "From: a@example.com\r\nTo: b@example.com\r\nSubject: =?{charset}?B?{}?=\r\n\
MIME-Version: 1.0\r\nContent-Type: text/plain; charset={charset}\r\n\
Content-Transfer-Encoding: base64\r\n\r\n{}\r\n",
            b64(subject),
            b64(body)
        )
        .into_bytes();
        raw.extend_from_slice(b"");
        let subj = MessageParser::default()
            .parse(&raw)
            .unwrap()
            .subject()
            .map(str::to_string);
        (subj, parse_raw(&raw).unwrap().text.unwrap())
    }

    #[test]
    fn iso_2022_jp() {
        let jp = b"\x1b$BF|K\\8l\x1b(B";
        let (s, t) = cjk("ISO-2022-JP", jp, jp);
        assert_eq!(s.as_deref(), Some("日本語"));
        assert!(t.contains("日本語"));
    }

    #[test]
    fn shift_jis() {
        let sj = b"\x93\xfa\x96\x7b\x8c\xea";
        let (s, t) = cjk("Shift_JIS", sj, sj);
        assert_eq!(s.as_deref(), Some("日本語"));
        assert!(t.contains("日本語"));
    }

    #[test]
    fn gb2312() {
        let gb = b"\xd6\xd0\xce\xc4";
        let (s, t) = cjk("GB2312", gb, gb);
        assert_eq!(s.as_deref(), Some("中文"));
        assert!(t.contains("中文"));
    }

    #[test]
    fn inline_images_are_not_attachments() {
        let raw = b"From: a@example.com\r\nSubject: x\r\nMIME-Version: 1.0\r\n\
Content-Type: multipart/related; boundary=B\r\n\r\n--B\r\nContent-Type: text/html\r\n\r\n<p>hi <img src=\"cid:logo\"></p>\r\n\
--B\r\nContent-Type: image/png; name=logo.png\r\nContent-ID: <logo>\r\nContent-Disposition: inline; filename=logo.png\r\n\
Content-Transfer-Encoding: base64\r\n\r\niVBORw0KGgo=\r\n--B--\r\n";
        let p = parse_raw(raw).unwrap();
        assert!(p.attachment_names.is_empty(), "{:?}", p.attachment_names);
    }

    #[test]
    fn forwarded_message_is_named_and_searchable() {
        let inner = base()
            .subject("Original topic")
            .text_body("secret zeppelin details")
            .write_to_vec()
            .unwrap();
        let mut raw = b"From: a@example.com\r\nSubject: Fwd\r\nMIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=B\r\n\r\n--B\r\nContent-Type: text/plain\r\n\r\nsee below\r\n\
--B\r\nContent-Type: message/rfc822\r\nContent-Disposition: attachment\r\n\r\n"
            .to_vec();
        raw.extend_from_slice(&inner);
        raw.extend_from_slice(b"\r\n--B--\r\n");
        let p = parse_raw(&raw).unwrap();
        assert_eq!(p.attachment_names, vec!["Original topic.eml"]);
        let t = p.text.unwrap();
        assert!(t.contains("see below") && t.contains("zeppelin"));
    }

    fn related(parts: &str) -> Vec<u8> {
        format!(
            "From: a@example.com\r\nSubject: x\r\nMIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=B\r\n\r\n--B\r\nContent-Type: text/html\r\n\r\n\
<p>hi <img src=\"cid:logo\"></p>\r\n{parts}--B--\r\n"
        )
        .into_bytes()
    }

    #[test]
    fn inline_pdf_with_filename_is_listed() {
        let raw = related(
            "--B\r\nContent-Type: application/pdf; name=report.pdf\r\n\
Content-Disposition: inline; filename=report.pdf\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERi0=\r\n",
        );
        assert_eq!(
            parse_raw(&raw).unwrap().attachment_names,
            vec!["report.pdf"]
        );
    }

    #[test]
    fn unreferenced_content_id_attachment_is_listed() {
        let raw = related(
            "--B\r\nContent-Type: application/pdf; name=invoice.pdf\r\nContent-ID: <abc123>\r\n\
Content-Disposition: attachment; filename=invoice.pdf\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERi0=\r\n",
        );
        assert_eq!(
            parse_raw(&raw).unwrap().attachment_names,
            vec!["invoice.pdf"]
        );
    }

    #[test]
    fn cid_image_next_to_real_attachment() {
        let raw = related(
            "--B\r\nContent-Type: image/png; name=logo.png\r\nContent-ID: <logo>\r\n\
Content-Disposition: inline; filename=logo.png\r\nContent-Transfer-Encoding: base64\r\n\r\niVBORw0=\r\n\
--B\r\nContent-Type: application/pdf; name=a.pdf\r\nContent-Disposition: attachment; filename=a.pdf\r\n\
Content-Transfer-Encoding: base64\r\n\r\nJVBERi0=\r\n",
        );
        assert_eq!(parse_raw(&raw).unwrap().attachment_names, vec!["a.pdf"]);
        assert_eq!(attachment_bytes(&raw, 0, "a.pdf").unwrap(), b"%PDF-");
        let files = forward_attachments(&raw, &["a.pdf".into()]).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].bytes(), b"%PDF-");
        assert!(forward_attachments(&raw, &[]).is_err());
        assert!(attachment_bytes(&raw, 1, "a.pdf").is_none());
        let bad = String::from_utf8(raw).unwrap().replace("JVBERi0=", "!!!!");
        assert!(attachment_bytes(bad.as_bytes(), 0, "a.pdf").is_none());
    }

    #[test]
    fn cid_match_is_whole_id_not_substring() {
        let raw = b"From: a@example.com\r\nSubject: x\r\nMIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=B\r\n\r\n--B\r\nContent-Type: text/html\r\n\r\n\
<img src=\"cid:logo12\">\r\n--B\r\nContent-Type: application/pdf; name=a.pdf\r\nContent-ID: <logo1>\r\n\
Content-Disposition: attachment; filename=a.pdf\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERi0=\r\n--B--\r\n";
        assert_eq!(parse_raw(raw).unwrap().attachment_names, vec!["a.pdf"]);
    }
}
