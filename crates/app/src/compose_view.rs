use keymap::Action;
use rune::tok::{Theme, type_};
use rune::{El, ScrollSpec, Tx, col, row, text, text_input};

use crate::compose::{Decision, Field};
use crate::keys;
use crate::recipients;
use crate::state::State;

fn button(key: &'static str, label: &'static str, theme: &Theme, action: Action) -> El {
    text(label)
        .key(key)
        .role("button")
        .font(type_::BODY)
        .color(theme.text)
        .fill(theme.control_off)
        .px(10.0)
        .py(4.0)
        .radius(5.0)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            let fx = s.apply_action(action, 1, false);
            keys::apply(s, fx, tx);
        })
}

fn field(s: &State, theme: &Theme, field: Field) -> El {
    let editor = s.writing.editor.as_ref().expect("composer shown");
    let input = text_input(editor.edit(field), type_::BODY)
        .key(field.key())
        .label(field.label())
        .grow(1.0)
        .min_w(0.0)
        .padding(6.0)
        .on_edit_opt(move |s: &mut State| {
            s.writing
                .editor
                .as_mut()
                .map(|editor| editor.edit_mut(field))
        })
        .on_input_change(keys::composer_changed)
        .on_focus_change(move |s: &mut State, focused, _| s.focus_composer(field, focused));
    if field == Field::Body {
        let input = if s.body_normal() {
            input.text_highlight(
                rune::TextHighlight::caret(editor.edit(field).focus, theme.text)
                    .key("compose-caret"),
            )
        } else {
            input
        };
        col()
            .key("compose-body-scroll")
            .w_full()
            .min_h(0.0)
            .grow(1.0)
            .fill(theme.card)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(input.w_full().return_inserts_newline(true))
    } else {
        row()
            .w_full()
            .center_y()
            .child(
                text(field.label())
                    .font(type_::LABEL)
                    .color(theme.text_secondary)
                    .w(58.0),
            )
            .child(input.single_line().fill(theme.card).radius(4.0))
    }
}

fn decision(s: &State, theme: &Theme) -> Option<El> {
    let (question, confirm) = match s.writing.decision.as_ref()? {
        Decision::Discard(_) => ("Discard this draft?", "Discard"),
        Decision::Recover(_) => (
            "Have you checked Gmail for the original?",
            "Recover local draft",
        ),
        Decision::Dismiss(_) => (
            "Have you checked Gmail for the original?",
            "Dismiss local copy",
        ),
    };
    Some(
        row()
            .key("draft-confirm")
            .role("group")
            .label(question)
            .padding(8.0)
            .w_full()
            .gap(8.0)
            .center_y()
            .fill(theme.control_off)
            .child(text(question).color(theme.text).font(type_::BODY).grow(1.0))
            .child(
                text("Cancel")
                    .role("button")
                    .key("draft-cancel")
                    .font(type_::BODY)
                    .color(theme.text)
                    .on_press(|s: &mut State| s.writing.decision = None),
            )
            .child(
                text(confirm)
                    .role("button")
                    .key("draft-accept")
                    .font(type_::BODY)
                    .color(theme.text)
                    .on_press(|s: &mut State, tx: &mut Tx| {
                        let fx = s.confirm_draft_decision();
                        keys::apply(s, fx, tx);
                    }),
            ),
    )
}

fn resolution(theme: &Theme, id: &str, send: Option<mail_core::SendId>, available: bool) -> El {
    let message = match send {
        Some(id) => format!(
            "Check Gmail Sent before continuing. Search for rfc822msgid:<{}>.",
            id.message_id()
        ),
        None => "Check Gmail Drafts for the existing copy before continuing.".into(),
    };
    let mut panel = col().w_full().gap(8.0).child(
        text(message)
            .key("draft-recovery-warning")
            .font(type_::BODY)
            .color(theme.text)
            .wrap()
            .w_full(),
    );
    if available {
        let recover = Decision::Recover(id.to_owned());
        let dismiss = Decision::Dismiss(id.to_owned());
        panel = panel.child(
            rune::row()
                .gap(12.0)
                .child(
                    text("Recover…")
                        .role("button")
                        .key("draft-recover")
                        .font(type_::BODY)
                        .color(theme.text)
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            s.writing.decision = Some(recover.clone());
                            let fx = s.blur_composer();
                            keys::apply(s, fx, tx);
                        }),
                )
                .child(
                    text("Dismiss…")
                        .role("button")
                        .key("draft-dismiss")
                        .font(type_::BODY)
                        .color(theme.text)
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            s.writing.decision = Some(dismiss.clone());
                            let fx = s.blur_composer();
                            keys::apply(s, fx, tx);
                        }),
                ),
        );
    }
    panel
}

pub fn composer(s: &State, theme: &Theme, dark: bool) -> El {
    let editor = s.writing.editor.as_ref().expect("composer shown");
    let mut header = row().w_full().center_y().gap(8.0).child(
        text("Compose")
            .key("compose-title")
            .font(type_::TITLE)
            .color(theme.text)
            .grow(1.0),
    );
    if s.body_normal() {
        header = header.child(
            text(crate::compose_motion::position(editor.edit(Field::Body)))
                .key("compose-position")
                .font(type_::LABEL)
                .color(theme.text_secondary),
        );
    }
    if let Some(owner) = s.writing.owner.as_deref().or(s.account.owner()) {
        header = header.child(
            text(owner.to_owned())
                .key("compose-from-account")
                .font(type_::LABEL)
                .color(theme.text_secondary)
                .truncate(),
        );
    }
    if !editor.held {
        header = header
            .child(button("compose-send", "Send", theme, Action::Send))
            .child(button(
                "compose-discard",
                "Discard…",
                theme,
                Action::Discard,
            ));
    }
    header = header.child(button(
        "compose-close",
        "Close",
        theme,
        Action::CloseComposer,
    ));
    let mut pane = col()
        .key("composer")
        .w(0.0)
        .grow(1.0)
        .h_full()
        .gap(8.0)
        .padding(14.0)
        .child(header);
    if editor.held {
        pane = pane.child(resolution(
            theme,
            &editor.draft.id,
            None,
            s.core.is_some() || s.local_drafts.is_some(),
        ));
    } else {
        for field in [Field::To, Field::Cc, Field::Bcc, Field::Subject] {
            pane = pane.child(self::field(s, theme, field));
            if editor.focused == Some(field) {
                let matches = s.completion_matches();
                for (i, address) in matches.into_iter().enumerate() {
                    let display = recipients::display(address);
                    pane = pane.child(
                        text(display.clone())
                            .key(format!("address-suggestion-{i}"))
                            .role("button")
                            .truncate()
                            .font(type_::LABEL)
                            .color(if i == 0 {
                                s.settings.accent.color(dark)
                            } else {
                                theme.text
                            })
                            .on_press(move |s: &mut State, tx: &mut Tx| {
                                s.insert_completion(field, &display, (tx.clock() * 1000.0) as u64);
                                tx.focus_when_shown(field.key(), true);
                                keys::schedule(s, tx);
                            }),
                    );
                }
            }
        }
        let files = &editor.draft.attachments;
        let summary = if editor.loading_files.is_some() {
            "Reading files…".into()
        } else if files.is_empty() {
            match crate::help::bound(
                s.engine.keymap(),
                s.mode,
                keymap::Context::Composer,
                Action::AttachFiles,
            )
            .as_deref()
            {
                Some("<S-D-a>" | "<D-S-a>") => "⇧⌘A".into(),
                Some(other) => other.into(),
                None => String::new(),
            }
        } else {
            format!(
                "{} file{} · {} bytes",
                files.len(),
                if files.len() == 1 { "" } else { "s" },
                files.iter().map(|file| file.bytes().len()).sum::<usize>()
            )
        };
        pane = pane.child(
            row()
                .center_y()
                .gap(8.)
                .child(button(
                    "compose-attach",
                    "Attach files…",
                    theme,
                    Action::AttachFiles,
                ))
                .child(
                    text(summary)
                        .key("compose-file-summary")
                        .font(type_::LABEL)
                        .color(theme.text_secondary),
                ),
        );
        if !files.is_empty() {
            let mut rows = col()
                .w_full()
                .h(26. * files.len().min(3) as f32)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                });
            for (index, file) in files.iter().enumerate() {
                rows = rows.child(
                    row()
                        .w_full()
                        .h(26.)
                        .gap(8.)
                        .center_y()
                        .child(
                            text(file.name().to_owned())
                                .key(format!("compose-file-{index}"))
                                .font(type_::LABEL)
                                .color(theme.text)
                                .grow(1.)
                                .min_w(0.)
                                .truncate(),
                        )
                        .child(
                            text(format!("{} bytes", file.bytes().len()))
                                .font(type_::LABEL)
                                .color(theme.text_secondary),
                        )
                        .child(
                            text("Remove")
                                .key(format!("compose-remove-{index}"))
                                .role("button")
                                .font(type_::LABEL)
                                .color(theme.text)
                                .px(6.)
                                .py(3.)
                                .on_press(move |s: &mut State, _: &mut Tx| s.remove_file(index)),
                        ),
                );
            }
            pane = pane.child(rows);
        }
        pane = pane
            .child(crate::compose_format::toolbar(
                editor.edit(Field::Body),
                theme,
            ))
            .child(field(s, theme, Field::Body));
    }
    if let Some(dialog) = decision(s, theme) {
        pane = pane.child(dialog);
    }
    pane
}

pub fn drafts(s: &State, theme: &Theme, dark: bool, width: f32, header_padding: f32) -> El {
    let mut list = col().key("draft-rows").w_full();
    for row in &s.writing.rows {
        let id = row.draft.id.clone();
        let subject = if row.draft.subject.trim().is_empty() {
            "(No subject)"
        } else {
            &row.draft.subject
        };
        let details = if let Some(failure) = &row.failure {
            if row.conflict {
                format!("Conflict · {failure}")
            } else {
                failure.clone()
            }
        } else if row.conflict {
            "Conflict with Gmail".into()
        } else {
            row.draft
                .to
                .iter()
                .map(|m| m.address.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        list = list.child(
            col()
                .key(format!("draft-{id}"))
                .role("button")
                .w_full()
                .padding(9.0)
                .fill(if s.writing.selected.as_ref() == Some(&id) {
                    s.settings.accent.color(dark).alpha(0.22)
                } else {
                    theme.card
                })
                .child(
                    text(subject.to_owned())
                        .font(type_::BODY)
                        .color(theme.text)
                        .truncate(),
                )
                .child(
                    text(details)
                        .key(format!("draft-status-{id}"))
                        .font(type_::LABEL)
                        .color(theme.text_secondary)
                        .wrap()
                        .w_full(),
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    let fx = s.choose_draft(&id);
                    keys::apply(s, fx, tx);
                }),
        );
    }
    col()
        .key("drafts")
        .w(width)
        .h_full()
        .fill(theme.card)
        .child(
            crate::view::pane_header("drafts-header", header_padding).child(
                text("Drafts")
                    .key("drafts-title")
                    .font(type_::TITLE)
                    .color(theme.text)
                    .truncate(),
            ),
        )
        .child(if s.writing.rows.is_empty() {
            text("No drafts")
                .key("drafts-empty")
                .padding(12.0)
                .font(type_::BODY)
                .color(theme.text_secondary)
        } else {
            col()
                .key("drafts-viewport")
                .grow(1.0)
                .min_h(0.0)
                .w_full()
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(list)
        })
}

pub fn draft_detail(s: &State, theme: &Theme) -> El {
    let mut pane = col()
        .key("draft-detail")
        .w(0.0)
        .grow(1.0)
        .h_full()
        .gap(10.0)
        .padding(14.0);
    if let Some(row) = s.selected_draft() {
        pane = pane.child(if row.held {
            resolution(
                theme,
                &row.draft.id,
                row.send,
                s.core.is_some() || s.local_drafts.is_some(),
            )
        } else {
            rune::row()
                .child(button(
                    "draft-open",
                    "Open draft",
                    theme,
                    Action::OpenThread,
                ))
                .child(button("draft-discard", "Delete…", theme, Action::Discard))
                .gap(8.0)
        });
    }
    if let Some(dialog) = decision(s, theme) {
        pane = pane.child(dialog);
    }
    pane
}
