//! Bridge Rune's editor marks and the portable draft format.
use crate::{compose::Field, keys, state::State};
use mail_core::{Draft, FormatRange, TextStyle};
use rune::{
    El, Mark, MarkRange, TextEdit, Tx, row, text,
    tok::{Theme, type_},
};

const STYLES: [Mark; 3] = [Mark::Bold, Mark::Italic, Mark::Underline];

pub(crate) fn body(draft: &Draft) -> TextEdit {
    let mut body = TextEdit::new(draft.body.clone())
        .rich()
        .allow_marks(STYLES)
        .allow_blocks([]);
    body.set_marks(
        draft
            .formatting
            .iter()
            .filter(|r| r.valid_for(&draft.body))
            .map(|r| {
                MarkRange::new(
                    r.start..r.end,
                    match r.style {
                        TextStyle::Bold => Mark::Bold,
                        TextStyle::Italic => Mark::Italic,
                        TextStyle::Underline => Mark::Underline,
                    },
                )
            })
            .collect(),
    );
    body
}

pub(crate) fn ranges(body: &TextEdit) -> Vec<FormatRange> {
    body.marks()
        .iter()
        .filter_map(|m| {
            Some(FormatRange {
                start: m.start,
                end: m.end,
                style: match m.mark {
                    Mark::Bold => TextStyle::Bold,
                    Mark::Italic => TextStyle::Italic,
                    Mark::Underline => TextStyle::Underline,
                    _ => return None,
                },
            })
        })
        .collect()
}

impl State {
    pub(crate) fn format_body(&mut self, mark: Option<Mark>, clock: u64) {
        if let Some(editor) = self.writing.editor.as_mut().filter(|e| !e.held) {
            let edit = editor.edit_mut(Field::Body);
            let selected = edit.anchor != edit.focus;
            if let Some(mark) = mark {
                edit.toggle_mark(mark);
            } else {
                edit.undo_group(|edit| {
                    for mark in STYLES {
                        edit.remove_mark(&mark)
                    }
                });
            }
            if selected {
                self.composer_changed(clock);
            }
            self.dirty = true;
        }
    }
}

pub(crate) fn toolbar(body: &TextEdit, t: &Theme) -> El {
    let mut bar = row()
        .key("compose-format")
        .gap(4.)
        .center_y()
        .preserve_focus_on_press(true);
    for (key, title, hint, mark) in [
        ("compose-bold", "B", "Bold · ⌘B", Some(Mark::Bold)),
        ("compose-italic", "I", "Italic · ⌘I", Some(Mark::Italic)),
        (
            "compose-underline",
            "U",
            "Underline · ⌘U",
            Some(Mark::Underline),
        ),
        (
            "compose-clear-format",
            "Clear formatting",
            "Clear formatting · ⌘\\",
            None,
        ),
    ] {
        let active = mark.as_ref().is_some_and(|m| body.has_mark(m));
        bar = bar.child(
            text(title)
                .key(key)
                .label(hint)
                .role("button")
                .help(hint)
                .checked(active)
                .font(type_::LABEL)
                .color(if active { t.bg } else { t.text })
                .fill(if active { t.text } else { t.control_off })
                .radius(5.)
                .px(9.)
                .py(5.)
                .preserve_focus_on_press(true)
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    if s.writing.decision.is_some() || s.writing.editor.is_none() {
                        return;
                    }
                    s.format_body(mark.clone(), keys::now_ms(tx));
                    if s.writing.editor.as_ref().and_then(|e| e.focused) != Some(Field::Body) {
                        tx.focus_when_shown("compose-body", true);
                    }
                    keys::schedule(s, tx);
                }),
        );
    }
    bar
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Keys, Sync};
    use keymap::{Code, Key, Mods};

    #[test]
    fn rich_paste_keeps_only_supported_visible_styles() {
        let mut edit = body(&Draft::new());
        edit.paste_html(r#"<div><b>Bold</b> <a href="https://example.org">Link</a> <s>Strike</s> <i>Italic</i> <u>Under</u></div>"#,"Bold Link Strike Italic Under");
        assert_eq!(edit.text.trim(), "Bold Link Strike Italic Under");
        assert_eq!(edit.marks().len(), 3);
        assert!(edit.marks().iter().all(|m| STYLES.contains(&m.mark)));
        let draft = Draft {
            body: edit.text.clone(),
            formatting: ranges(&edit),
            ..Draft::new()
        };
        assert_eq!(body(&draft).marks(), edit.marks());
    }

    #[test]
    fn formatting_only_changes_save_and_clear_undo_preserves_selection() {
        let mut s = State::new(None, None, Sync::Local, Keys::defaults());
        let d = Draft {
            body: "café world".into(),
            ..Draft::new()
        };
        s.begin_composer(d, Field::Body, false);
        s.focus_composer(Field::Body, true);
        s.writing
            .editor
            .as_mut()
            .unwrap()
            .edit_mut(Field::Body)
            .set_selection(5, 0);
        for c in ['b', 'i', 'u'] {
            let key = Key::new(
                Code::Char(c),
                Mods {
                    cmd: true,
                    ..Default::default()
                },
            );
            assert!(s.handle_key(key, 1000, false).0);
        }
        let editor = s.writing.editor.as_ref().unwrap();
        assert_eq!(editor.save_at, Some(1000 + crate::compose::AUTOSAVE_MS));
        let before = ranges(editor.edit(Field::Body));
        assert_eq!(before.len(), 3);
        s.format_body(None, 1500);
        let edit = s.writing.editor.as_mut().unwrap().edit_mut(Field::Body);
        assert!(edit.marks().is_empty());
        assert_eq!((edit.anchor, edit.focus), (5, 0));
        edit.undo();
        assert_eq!(ranges(edit), before);
        assert_eq!(edit.text, "café world");
    }
}
