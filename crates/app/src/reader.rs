//! The reader pane. `body` is the one place slice C swaps for a hosted native view; the header
//! and the per-message cards stay ours.

use rune::tok::{self, Theme, type_};
use rune::{El, ScrollSpec, TextStyle, col, el, memo, row, text};

use crate::dates;
use crate::state::{BodyState, Pane, Reader, State};
use crate::text::{body_text, display_name};
use chrono::Local;

pub fn pane(s: &State, t: &Theme, dark: bool) -> El {
    let mut base = col().key("reader").grow(1.0).h_full().min_w(0.0).fill(t.bg);
    // Until the pool attaches, a 1x1 host is mounted: the window adopts the container only after a
    // frame that contains it. After that the host is mounted only in the viewport, because Rune
    // resizes the views to its container and a mounted 1x1 host would shrink them (an unmounted
    // container is just hidden, and `in_window` stays true).
    if crate::web::initialized() && !s.web.enabled && !s.web.unavailable {
        base = base.child(
            el().key("reader-host")
                .size(1.0, 1.0)
                .native_view_under(&crate::web::host()),
        );
    }
    let Some(r) = &s.reader else {
        static MAIL: rune::Icon = rune::Icon {
            name: "mail-outline",
            view: 24.,
            body: r#"<rect x="2" y="4.5" width="20" height="15" rx="3" fill="none" stroke="currentColor" stroke-width="1.6"/><path d="M3 6L11 12Q12 13 13 12L21 6" fill="none" stroke="currentColor" stroke-width="1.6"/>"#,
        };
        let accent = s.settings.accent.color(dark);
        let shortcuts = memo(
            "mail-shortcuts",
            (dark, s.preset == keymap::Preset::Vim),
            || {
                let mut shortcuts = col().gap(10.).w(220.).py(12.);
                use keymap::{Action, Context, Mode};
                for (label, action) in [
                    ("Open conversation", Action::OpenThread),
                    ("Compose", Action::Compose),
                    ("Search mail", Action::Search),
                    ("Command palette", Action::Palette),
                ] {
                    if let Some(binding) =
                        crate::help::bound(s.engine.keymap(), Mode::Normal, Context::List, action)
                    {
                        let binding = match binding.as_str() {
                            "<D-k>" => "⌘K",
                            "<Enter>" => "↵",
                            _ => &binding,
                        };
                        shortcuts = shortcuts.child(
                            row()
                                .w_full()
                                .center_y()
                                .child(
                                    text(label)
                                        .font(type_::BODY)
                                        .color(t.text_secondary)
                                        .grow(1.),
                                )
                                .child(
                                    text(binding.to_owned())
                                        .font(type_::LABEL)
                                        .color(t.text)
                                        .px(8.)
                                        .py(4.)
                                        .fill(t.card)
                                        .radius(6.)
                                        .border(1., t.card_border),
                                ),
                        );
                    }
                }
                shortcuts
            },
        );
        return base
            .child(
                el().key("reader-window-drag")
                    .pin(Some(0.0), Some(0.0), Some(0.0), None)
                    .h(crate::view::PANE_HEADER_HEIGHT)
                    .window_drag(),
            )
            .center()
            .gap(12.)
            .child(
                el().size(64., 64.)
                    .radius(20.)
                    .center()
                    .fill(accent.alpha(0.12))
                    .child(rune::icon(&MAIL, 34.).color(accent)),
            )
            .child(
                text("Select a conversation")
                    .key("reader-empty")
                    .font(TextStyle::new(22., 650.))
                    .color(t.text),
            )
            .child(shortcuts);
    };
    let sum = &r.detail.summary;
    let head = col()
        .key("reader-head")
        .w_full()
        .px(22.0)
        .py(14.0)
        .gap(2.0)
        .fill(t.card)
        .window_drag()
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
                        .truncate()
                })),
        );
    base.child(head).child(body(s, r, t, dark))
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
