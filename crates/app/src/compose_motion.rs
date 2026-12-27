//! Motion targets are byte offsets in the original body. A soft wrap never starts a line.
use crate::{compose::Field, reduce::Effect, state::State};
use keymap::{Action, Mode, Preset};
use rune::TextEdit;
use rune::text::segmenter::{
    floor_grapheme_boundary, grapheme_indices, graphemes, next_grapheme_boundary as next,
    prev_grapheme_boundary as prev,
};

fn start(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |i| i + 1)
}

fn end(text: &str, at: usize) -> usize {
    text[at..].find('\n').map_or(text.len(), |i| {
        (at + i).saturating_sub(usize::from(text[..at + i].ends_with('\r')))
    })
}

fn last(text: &str, line: usize) -> usize {
    prev(text, end(text, line)).max(line)
}

fn nonblank(text: &str, line: usize) -> usize {
    grapheme_indices(&text[line..end(text, line)])
        .find(|(_, g)| !g.trim().is_empty())
        .map_or(line, |(i, _)| line + i)
}

pub(crate) fn position(edit: &TextEdit) -> String {
    let at = edit.focus;
    let line = edit.text[..at].bytes().filter(|&b| b == b'\n').count() + 1;
    let column = graphemes(&edit.text[start(&edit.text, at)..at]).count() + 1;
    format!("{line}:{column}")
}

#[derive(PartialEq, Eq)]
enum Class {
    Space,
    Word,
    Punctuation,
}

fn class(text: &str, at: usize) -> Class {
    match text[at..].chars().next() {
        Some(c) if c.is_alphanumeric() || c == '_' => Class::Word,
        Some(c) if !c.is_whitespace() => Class::Punctuation,
        _ => Class::Space,
    }
}

fn word(text: &str, mut at: usize, action: Action) -> usize {
    if action == Action::BodyPreviousWord {
        while at > 0 && class(text, prev(text, at)) == Class::Space {
            at = prev(text, at);
        }
        if at == 0 {
            return at;
        }
        at = prev(text, at);
        let kind = class(text, at);
        while at > 0 && class(text, prev(text, at)) == kind {
            at = prev(text, at);
        }
        return at;
    }
    if at == text.len() {
        return at;
    }
    if action == Action::BodyNextWord {
        let kind = class(text, at);
        while at < text.len() && class(text, at) == kind {
            at = next(text, at);
        }
    } else {
        at = next(text, at);
    }
    while at < text.len() && class(text, at) == Class::Space {
        at = next(text, at);
    }
    if at == text.len() {
        return last(text, start(text, at));
    }
    if action == Action::BodyWordEnd {
        let kind = class(text, at);
        while class(text, next(text, at)) == kind {
            at = next(text, at);
        }
    }
    at
}

fn target(
    text: &str,
    focus: usize,
    action: Action,
    count: usize,
    desired: &mut Option<usize>,
) -> Option<usize> {
    use Action::*;
    let mut at = floor_grapheme_boundary(text, focus);
    let mut line = start(text, at);
    let mut keep = None;
    let result = match action {
        BodyLeft | BodyRight => {
            let limit = last(text, line);
            for _ in 0..count {
                let to = if action == BodyLeft {
                    prev(text, at).max(line)
                } else {
                    next(text, at).min(limit).max(at)
                };
                if to == at {
                    break;
                }
                at = to;
            }
            at
        }
        BodyDown | BodyUp | BodyLineEnd => {
            let column = if action == BodyLineEnd {
                usize::MAX
            } else {
                desired.unwrap_or_else(|| graphemes(&text[line..at]).count())
            };
            keep = Some(column);
            for _ in usize::from(action == BodyLineEnd)..count {
                if action == BodyUp {
                    if line == 0 {
                        break;
                    }
                    line = start(text, line - 1);
                } else {
                    let Some(offset) = text[line..].find('\n') else {
                        break;
                    };
                    line += offset + 1;
                }
            }
            grapheme_indices(&text[line..end(text, line)])
                .nth(column)
                .map_or_else(|| last(text, line), |(i, _)| line + i)
        }
        BodyLineStart => line,
        BodyFirstNonblank | BodyInsertStart => nonblank(text, line),
        BodyAppend => next(text, at).min(end(text, line)),
        BodyAppendEnd => end(text, line),
        BodyFirstLine | BodyLastLine => {
            let line = if action == BodyLastLine {
                start(text, text.len())
            } else {
                text.match_indices('\n')
                    .take(count.saturating_sub(1))
                    .last()
                    .map_or(0, |(i, _)| i + 1)
            };
            nonblank(text, line)
        }
        BodyNextWord | BodyPreviousWord | BodyWordEnd => {
            for _ in 0..count {
                let to = word(text, at, action);
                if to == at {
                    break;
                }
                at = to;
            }
            at
        }
        _ => return None,
    };
    *desired = keep;
    Some(result)
}

impl State {
    pub(crate) fn body_normal(&self) -> bool {
        self.mode == Mode::Normal
            && self.preset == Preset::Vim
            && self
                .writing
                .editor
                .as_ref()
                .is_some_and(|e| e.last_field == Field::Body)
    }

    pub(crate) fn body_action(&mut self, action: Action, count: usize) -> Option<Vec<Effect>> {
        let editor = self.writing.editor.as_mut()?;
        let body = editor.edit(Field::Body);
        let mut desired = editor.desired_column;
        let to = target(&body.text, body.focus, action, count, &mut desired)?;
        editor.desired_column = desired;
        editor.edit_mut(Field::Body).set_caret(to);
        self.dirty = true;
        Some(vec![if matches!(
            action,
            Action::BodyAppend | Action::BodyInsertStart | Action::BodyAppendEnd
        ) {
            Effect::FocusComposer(Field::Body)
        } else {
            Effect::RevealBodyCaret
        }])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Keys, Sync};
    use keymap::{Action::*, Key};

    #[test]
    fn word_runs_distinguish_punctuation_and_stop_at_buffer_edges() {
        let text = "a_b...\n  café! ";
        let at = |focus, action, count| target(text, focus, action, count, &mut None).unwrap();
        assert_eq!(at(0, BodyNextWord, 1), 3);
        assert_eq!(at(0, BodyNextWord, 2), 9);
        assert_eq!(at(0, BodyWordEnd, 3), 12);
        assert_eq!(at(12, BodyWordEnd, 1), 14);
        assert_eq!(at(14, BodyPreviousWord, 1), 9);
        assert_eq!(at(14, BodyPreviousWord, 3), 0);
        assert_eq!(at(text.len(), BodyNextWord, 1), text.len());
        assert_eq!(at(2, BodyPreviousWord, 9999), 0);
    }

    #[test]
    fn vertical_motions_preserve_columns_even_through_blank_lines() {
        let text = "abc👨‍👦z\r\n\nx\n  stuff";
        let mut desired = None;
        let mut at = 3;
        for (action, expected) in [
            (BodyDown, "\nx"),
            (BodyDown, "x"),
            (BodyDown, "tuff"),
            (BodyLineEnd, "f"),
            (BodyUp, "x"),
            (BodyUp, "\nx"),
            (BodyUp, "z"),
        ] {
            at = target(text, at, action, 1, &mut desired).unwrap();
            assert!(text[at..].starts_with(expected), "{action:?} {at}");
        }
        assert_eq!(target(text, at, BodyLeft, 1, &mut desired), Some(3));
        assert_eq!(target(text, 3, BodyAppend, 1, &mut desired), Some(at));
    }

    #[test]
    fn every_motion_clamps_to_a_grapheme_boundary() {
        for text in ["", "\n", "abc\r\n", " \n\t", "👩‍💻é👨‍👦🇧🇪e\u{301}!"] {
            let indices: Vec<_> = grapheme_indices(text)
                .map(|(i, _)| i)
                .chain([text.len()])
                .collect();
            for &at in &indices {
                for &action in Action::ALL {
                    if action.name().starts_with("body_") {
                        let to = target(text, at, action, 9999, &mut None).unwrap();
                        assert!(indices.contains(&to), "{action:?} {at} -> {to}");
                    }
                }
            }
        }
    }

    #[test]
    fn body_bindings_never_edit_or_cross_fields() {
        let mut s = State::new(None, None, Sync::Local, Keys::defaults());
        let mut draft = mail_core::Draft::new();
        draft.body = "  one\n\ntwo\nthree".into();
        s.begin_composer(draft.clone(), Field::To, false);
        for (keys, expected) in [
            ("GA", draft.body.len()),
            ("1G", 2),
            ("3gg", 7),
            ("G", 11),
            ("gg0", 0),
            ("^", 2),
            ("2$", 6),
        ] {
            if keys != "GA" {
                s.focus_composer(Field::Body, true);
                s.blur_composer();
            }
            for c in keys.chars() {
                let (_, fx) = s.handle_key(Key::char(c), 100, false);
                assert!(!fx.contains(&Effect::FocusComposer(Field::Body)));
            }
            let editor = s.writing.editor.as_ref().unwrap();
            assert_eq!(editor.edit(Field::Body).focus, expected, "{keys}");
            assert_eq!(editor.edit(Field::Body).text, draft.body);
            assert!(editor.save_at.is_none());
            assert!(s.save_composer());
        }
    }
}
