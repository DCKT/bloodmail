use crate::{account::Phase, palette::Source, recipients, reduce::Effect, state::State};
use mail_core::Draft;
use percent_encoding::percent_decode_str;

fn decode(value: &str, body: bool) -> Option<String> {
    let value = percent_decode_str(value).decode_utf8().ok()?;
    if value
        .chars()
        .any(|c| c.is_control() && !(body && matches!(c, '\r' | '\n' | '\t')))
    {
        return None;
    }
    Some(value.replace("\r\n", "\n").replace('\r', "\n"))
}

fn parse(url: &str) -> Option<Draft> {
    let (scheme, rest) = url.split_once(':')?;
    if !scheme.eq_ignore_ascii_case("mailto") || rest.starts_with("//") {
        return None;
    }
    let rest = rest.split('#').next()?;
    let (to, query) = rest.split_once('?').unwrap_or((rest, ""));
    let mut draft = Draft::new();
    draft.to = recipients::parse(&decode(to, false)?);
    // Mailto uses literal plus signs, including in addresses.
    for pair in query.split('&') {
        let Some((key, raw)) = pair.split_once('=') else {
            continue;
        };
        match decode(key, false)?.to_ascii_lowercase().as_str() {
            "to" => draft.to.extend(recipients::parse(&decode(raw, false)?)),
            "cc" => draft.cc.extend(recipients::parse(&decode(raw, false)?)),
            "bcc" => draft.bcc.extend(recipients::parse(&decode(raw, false)?)),
            "subject" => draft.subject = decode(raw, false)?,
            "body" => draft.body = decode(raw, true)?,
            _ => {}
        }
    }
    Some(draft)
}

impl State {
    pub(crate) fn open_mailto(&mut self, url: &str) -> Vec<Effect> {
        let Some(draft) = parse(url) else {
            self.notice = Some("Couldn’t open this email link".into());
            return vec![];
        };
        if self.account.phase == Phase::Checking && self.account.pending_mailto.is_none() {
            self.account.pending_mailto = Some(draft);
            return vec![];
        }
        self.compose_mailto(draft)
    }

    pub(crate) fn compose_mailto(&mut self, draft: Draft) -> Vec<Effect> {
        if !self.mailbox_idle() || !self.writing.can_change_account() {
            self.notice = Some("Return to your mailbox and open the email link again".into());
            return vec![];
        }
        if self.unified.enabled {
            let fx = self.open_palette(Source::SendFrom);
            if let Some(palette) = &mut self.palette {
                palette.mailto = Some(draft);
            }
            fx
        } else {
            self.begin_mailto(draft)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Keys, Sync};

    #[test]
    fn opens_draft_and_preserves_it_on_second_link() {
        let mut s = State::new(None, None, Sync::Local, Keys::defaults());
        s.open_mailto("MAILTO:a+tag@example.org?cc=b%40example.org&Bcc=c@example.org&subject=Caf%C3%A9%20%26%20tea&body=a%0D%0Ab&from=d@example.org");
        s.open_mailto("mailto:other@example.org");
        let d = &s.writing.editor.as_ref().unwrap().draft;
        assert_eq!(d.to[0].address, "a+tag@example.org");
        assert_eq!(d.cc[0].address, "b@example.org");
        assert_eq!(d.bcc[0].address, "c@example.org");
        assert_eq!(d.subject, "Café & tea");
        assert_eq!(d.body, "a\nb");
    }

    #[test]
    fn rejects_other_schemes_and_multiline_headers() {
        for url in [
            "https://example.org",
            "mailto:a%0Ab",
            "mailto:?subject=a%0D%0Abcc:b",
        ] {
            assert!(parse(url).is_none());
        }
    }
}
