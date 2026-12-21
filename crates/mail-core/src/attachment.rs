//! Owned snapshots. File paths never enter the draft or the send queue.
use crate::{Error, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::fmt::Write;
use std::sync::Arc;

pub const MAX_BYTES: usize = 20 * 1024 * 1024;
pub const MAX_FILES: usize = 100;

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Attachment {
    name: String,
    #[serde(with = "data")]
    bytes: Arc<[u8]>,
}

impl std::fmt::Debug for Attachment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Attachment")
            .field("size", &self.bytes.len())
            .finish_non_exhaustive()
    }
}

mod data {
    use super::*;
    pub fn serialize<S: serde::Serializer>(
        bytes: &[u8],
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(bytes))
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Arc<[u8]>, D::Error> {
        let value = std::borrow::Cow::<'de, str>::deserialize(deserializer)?;
        STANDARD
            .decode(value.as_bytes())
            .map(Arc::from)
            .map_err(serde::de::Error::custom)
    }
}

impl Attachment {
    pub fn new(name: &str, data: Vec<u8>) -> Result<Self> {
        if data.len() > MAX_BYTES {
            return Err(limit());
        }
        let name = name
            .chars()
            .map(|c| match c {
                '/'
                | '\\'
                | ':'
                | '\u{202a}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{2028}'
                | '\u{2029}' => '_',
                c if c.is_control() => '_',
                c => c,
            })
            .collect::<String>();
        let name = name.trim_matches(|c: char| c == '.' || c.is_whitespace());
        let name = if name.is_empty() || name == "(unnamed)" {
            "attachment"
        } else {
            name
        };
        if name.len() > 255 {
            return Err(Error::Decode("attachment filename too long".into()));
        }
        Ok(Self {
            name: name.into(),
            bytes: data.into(),
        })
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub(crate) fn write_part(&self, out: &mut String) {
        out.push_str("Content-Type: application/octet-stream\r\nContent-Transfer-Encoding: base64\r\nContent-Disposition: attachment;\r\n filename*=utf-8''");
        for byte in self.name.bytes() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_') {
                out.push(byte as char);
            } else {
                write!(out, "%{byte:02X}").unwrap();
            }
        }
        out.push_str("\r\n\r\n");
        for chunk in self.bytes.chunks(57) {
            STANDARD.encode_string(chunk, out);
            out.push_str("\r\n");
        }
    }
}

fn limit() -> Error {
    Error::Decode("attachments exceed 100 files or 20 MiB".into())
}

pub fn validate(files: &[Attachment]) -> Result<()> {
    if files.len() > MAX_FILES || files.iter().map(|a| a.bytes.len()).sum::<usize>() > MAX_BYTES {
        return Err(limit());
    }
    Ok(())
}

pub(crate) fn decode<'a>(
    parts: impl Iterator<Item = (String, mail_parser::MessagePart<'a>)>,
) -> Result<Vec<Attachment>> {
    let mut files = Vec::new();
    let mut remaining = MAX_BYTES;
    for (name, part) in parts {
        if files.len() >= MAX_FILES || part.decoded_len() > remaining {
            return Err(limit());
        }
        let (bytes, issues) = part.decoded_checked();
        if !issues.is_empty() {
            return Err(Error::Decode("malformed attachment".into()));
        }
        remaining = remaining.checked_sub(bytes.len()).ok_or_else(limit)?;
        files.push(Attachment::new(&name, bytes.into_owned())?);
    }
    Ok(files)
}
