use std::ops::Range;

use mail_core::Mailbox;

pub fn display(mailbox: &Mailbox) -> String {
    match &mailbox.name {
        Some(name) => format!(
            "\"{}\" <{}>",
            name.replace('\\', "\\\\").replace('"', "\\\""),
            mailbox.address
        ),
        None => mailbox.address.clone(),
    }
}

fn spans(text: &str) -> impl Iterator<Item = Range<usize>> {
    let mut start = 0;
    let mut quoted = false;
    let mut escaped = false;
    let mut angle = false;
    text.char_indices()
        .chain(std::iter::once((text.len(), '\0')))
        .filter_map(move |(i, ch)| {
            if i == text.len() {
                return Some(start..i);
            }
            if std::mem::take(&mut escaped) {
                return None;
            }
            match ch {
                '\\' if quoted => escaped = true,
                '"' => quoted = !quoted,
                '<' if !quoted => angle = true,
                '>' if !quoted => angle = false,
                ',' | ';' if !quoted && !angle => {
                    let range = start..i;
                    start = i + 1;
                    return Some(range);
                }
                _ => {}
            }
            None
        })
}

pub fn active_span(text: &str, caret: usize) -> Range<usize> {
    spans(text)
        .find(|range| range.end >= caret)
        .unwrap_or(text.len()..text.len())
}

// Keep unfinished recipients in autosaves. The core validates the final envelope on send.
pub fn parse(text: &str) -> Vec<Mailbox> {
    spans(text)
        .map(|range| text[range].trim())
        .filter(|value| !value.is_empty())
        .map(|value| {
            let Some((name, address)) = value
                .strip_suffix('>')
                .and_then(|value| value.rsplit_once('<'))
            else {
                return value.into();
            };
            let name = name.trim();
            let quoted_name = name
                .strip_prefix('"')
                .and_then(|name| name.strip_suffix('"'));
            if quoted_name.is_none() && name.contains(['@', '<', '>', '"']) {
                // Keep the entire token so send validation rejects the ambiguous envelope.
                return value.into();
            }
            let name = name
                .strip_prefix('"')
                .and_then(|value| value.strip_suffix('"'))
                .map_or_else(
                    || name.to_owned(),
                    |value| {
                        let mut escaped = false;
                        value
                            .chars()
                            .filter(|ch| {
                                std::mem::take(&mut escaped) || {
                                    escaped = *ch == '\\';
                                    !escaped
                                }
                            })
                            .collect()
                    },
                );
            Mailbox {
                name: (!name.is_empty()).then_some(name),
                address: address.trim().to_owned(),
            }
        })
        .collect()
}
