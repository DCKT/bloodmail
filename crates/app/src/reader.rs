//! The reader pane. `body` is the one place slice C swaps for a hosted native view; the header
//! and the per-message cards stay ours.

use rune::tok::{self, Theme, type_};
use rune::{El, ScrollSpec, TextStyle, col, el, memo, row, text};

use crate::dates;
use crate::state::{BodyState, Pane, Reader, State};
use crate::text::{body_text, display_name};
use chrono::Local;

pub fn pane(s: &State, t: &Theme, dark: bool, header_padding: f32) -> El {
    let r = s.reader.as_ref().expect("reader shown");
    let sum = &r.detail.summary;
    let back = row()
        .key("reader-back")
        .role("button")
        .label("Back to list")
        .help("Back to list")
        .center_y()
        .px(10.)
        .py(6.)
        .radius(8.)
        .fill(t.bg)
        .hover(t.hover)
        .child(text("‹  Back").font(type_::BODY).color(t.text))
        .on_press(|s: &mut State, tx: &mut rune::Tx| {
            if s.mailbox_idle() {
                let fx = s.apply_action(keymap::Action::BackToList, 1, false);
                crate::keys::apply(s, fx, tx);
            }
        });
    let head = crate::view::pane_header("reader-head", header_padding)
        .fill(t.card)
        .child(back)
        .child(
            col()
                .grow(1.)
                .min_w(0.)
                .gap(2.)
                .child(
                    text(sum.subject.clone())
                        .key("reader-subject")
                        .font(TextStyle::new(19., 650.))
                        .color(t.text)
                        .truncate(),
                )
                .child(
                    row()
                        .gap(10.0)
                        .center_y()
                        .child(
                            text(format!(
                                "{} message{}",
                                r.detail.messages.len(),
                                if r.detail.messages.len() == 1 {
                                    ""
                                } else {
                                    "s"
                                }
                            ))
                            .key("reader-count")
                            .font(type_::LABEL)
                            .color(t.text_secondary),
                        )
                        .children(crate::attachments::button(r, t))
                        .children(crate::unified::split(&sum.id).0.map(|owner| {
                            text(owner.to_owned())
                                .key("reader-account")
                                .font(type_::LABEL)
                                .color(t.text_secondary)
                                .min_w(0.)
                                .truncate()
                        })),
                ),
        )
        .children(crate::snooze::header(s, t))
        .children(
            s.mailbox_idle()
                .then(|| crate::saved_search::bookmark(s, t)),
        )
        .children(
            s.mailbox_idle()
                .then(|| crate::view::settings_button(s, t, dark, false)),
        );
    col()
        .key("reader")
        .grow(1.)
        .h_full()
        .min_w(0.)
        .fill(t.bg)
        .child(head)
        .child(body(s, r, t, dark))
}

/// The viewport under the reader header: the hosted document, an empty viewport while it is still
/// on its way (plain text would be gone in a few milliseconds), or the plain-text stack.
fn body(s: &State, r: &Reader, t: &Theme, dark: bool) -> El {
    let viewport = el()
        .key("reader-viewport")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .fill(t.bg);
    if s.web_shown() || s.web_pending() {
        viewport.native_view_under(&crate::web::host())
    } else {
        viewport.child(plain_scroll(s, r, dark))
    }
}

fn plain_scroll(s: &State, r: &Reader, dark: bool) -> El {
    let focused = s.pane == Pane::Reader;
    let mut stack = col().w_full().gap(8.0).padding(16.0);
    for (i, m) in r.detail.messages.iter().enumerate() {
        let expanded = r.expanded.contains(&m.id);
        let cursor = i == r.cursor && focused;
        let bs = s.bodies.get(&m.id).cloned();
        let rev = r.msg_rev.get(&m.id).copied().unwrap_or(0);
        let version = (
            s.account.core_epoch,
            rev,
            expanded,
            cursor,
            dark,
            s.settings.accent,
            bs.clone(),
        );
        stack = stack.child(memo(format!("msg-{}", m.id), version, || {
            message_card(
                m,
                expanded,
                cursor,
                bs.as_ref(),
                &tok::theme(dark),
                s.settings.accent.color(dark),
            )
        }));
    }
    col()
        .key(crate::surface::key_for(
            &r.detail.summary.id,
            s.account.core_epoch,
        ))
        .w_full()
        .h_full()
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(stack)
}

fn message_card(
    m: &mail_core::store::StoredMessage,
    expanded: bool,
    cursor: bool,
    bs: Option<&BodyState>,
    t: &Theme,
    accent: rune::Color,
) -> El {
    let mut card = col()
        .w_full()
        .padding(16.0)
        .gap(6.0)
        .radius(12.0)
        .fill(t.card)
        .border(
            if cursor { 2.0 } else { 1.0 },
            if cursor { accent } else { t.card_border },
        );
    let unread = m.unread();
    let name = display_name(&m.from);
    let header = row()
        .w_full()
        .gap(8.0)
        .child(
            text(name)
                .key(format!("from-{}", m.id))
                .font(if unread {
                    rune::TextStyle::new(13.0, 700.0)
                } else {
                    type_::TITLE
                })
                .color(t.text)
                .grow(1.0)
                .truncate(),
        )
        .child(
            text(dates::full(m.internal_date, &Local))
                .font(type_::LABEL)
                .color(t.text_secondary),
        );
    card = card.child(header);
    if !expanded {
        return card.child(
            text(m.snippet.clone())
                .key(format!("snippet-{}", m.id))
                .font(type_::LABEL)
                .color(t.text_secondary)
                .truncate(),
        );
    }
    card = card.child(
        text(format!("to {}", m.to))
            .font(type_::LABEL)
            .color(t.text_secondary)
            .truncate(),
    );
    match &m.body {
        Some(b) => {
            card = card.child(
                text(body_text(b.text.as_deref()))
                    .key(format!("body-{}", m.id))
                    .font(type_::BODY)
                    .color(t.text)
                    .wrap()
                    .selectable(true)
                    .w_full(),
            );
            if !b.attachment_names.is_empty() {
                card = card.child(
                    text(format!(
                        "Attachments: {}",
                        b.attachment_names
                            .iter()
                            .map(|name| crate::attachments::safe_name(name))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ))
                    .font(type_::LABEL)
                    .color(t.text_secondary)
                    .truncate(),
                );
            }
        }
        None => {
            let (note, id) = match bs {
                Some(BodyState::Failed { offline: true }) => {
                    ("Not downloaded (offline)", "body-failed")
                }
                Some(BodyState::Failed { offline: false }) => {
                    ("Could not load this message", "body-failed")
                }
                Some(BodyState::Stopped) => ("Not loaded (sync stopped)", "body-failed"),
                Some(BodyState::Queued) | Some(BodyState::Loading) | None => {
                    ("Loading...", "body-loading")
                }
            };
            card = card
                .child(
                    text(m.snippet.clone())
                        .font(type_::BODY)
                        .color(t.text_secondary)
                        .wrap()
                        .w_full(),
                )
                .child(
                    text(note)
                        .key(format!("{id}-{}", m.id))
                        .font(type_::LABEL)
                        .color(accent),
                );
        }
    }
    card
}
