//! Rune views. Thin: everything they show is already computed in `State`.

use chrono::Local;
use keymap::Mode;
use rune::tok::{self, Theme, type_};
use rune::{
    Color, Cx, El, GrowthSpec, ScrollSpec, TextStyle, col, el, memo, row, text, text_input,
};

use crate::compose_view;
use crate::dates;
use crate::help;
use crate::keys;
use crate::reader;
use crate::state::{Pane, Pick, State, Sync};

const UNREAD_BOLD: TextStyle = TextStyle::new(13.0, 700.0);
const MAX_LIST_WIDTH: f32 = 368.0;
pub(crate) const PANE_HEADER_HEIGHT: f32 = 56.0;
const STATUS_HEIGHT: f32 = 34.0;
const PANE_HEADER_PADDING: f32 = 16.0;

pub(crate) fn pane_header(key: &'static str, left_padding: f32) -> El {
    row()
        .key(key)
        .w_full()
        .h(PANE_HEADER_HEIGHT)
        .px(PANE_HEADER_PADDING)
        .pl(left_padding)
        .center_y()
        .gap(10.0)
        .window_drag()
}

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    if let Some([_, _, _, h]) = cx.layout("list-viewport") {
        s.list_h.set(h);
    }
    if let Some([_, _, _, h]) = cx.layout("reader-viewport") {
        s.reader_h.set(h);
    }
    let dark = s.settings.theme.dark(cx.system_dark());
    if s.note_theme(dark) {
        // Only recorded here; the next presented frame applies it to the web views.
        crate::web::note_dark(dark);
    }
    let t = tok::theme(dark);
    let full_screen_top = cx.full_screen_top_inset();
    let window = col().w_full().h_full().fill(t.bg).pt(full_screen_top);
    let lights = cx.titlebar_inset();
    let overlay_top = if lights > 0.0 {
        PANE_HEADER_HEIGHT
    } else {
        0.0
    };
    let overlay_height = (cx.window_size().1 - full_screen_top - overlay_top).max(0.0);
    if s.account.hides_mail() {
        return window
            .children((lights > 0.0).then(|| pane_header("account-window-drag", 0.0)))
            .child(
                col()
                    .key("signed-out-content")
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .center()
                    .child(account_panel(s, &t, overlay_height))
                    .children(settings_diagnostic(s, &t)),
            )
            .children(
                s.palette
                    .as_ref()
                    .map(|palette| palette_overlay(s, palette, &t, overlay_top)),
            );
    }
    let window_width = cx.window_size().0;
    let header_padding = lights + PANE_HEADER_PADDING;
    // Drafts and Compose still use a split layout.
    let split_width = (window_width * 0.45)
        .max(header_padding + 90.0)
        .min(MAX_LIST_WIDTH)
        .min(window_width);
    let list_width = if s.writing.editor.is_some() {
        split_width
    } else {
        window_width
    };
    let reader = s.pane == Pane::Reader && s.reader.is_some() && s.writing.editor.is_none();
    let mut content = row().w_full().grow(1.0).min_h(0.0);
    if reader {
        content = content.child(reader::pane(s, &t, dark, header_padding));
    } else if s.writing.drafts {
        content = content.child(compose_view::drafts(
            s,
            &t,
            dark,
            split_width,
            header_padding,
        ));
    } else {
        content = content.child(list_pane(s, &t, dark, list_width, header_padding));
    }
    if s.writing.editor.is_some() {
        content = content.child(compose_view::composer(s, &t, dark));
    } else if s.writing.drafts {
        content = content.child(compose_view::draft_detail(s, &t));
    }
    let mut root = col().w_full().h_full().fill(t.bg).child(content);
    if !s.web.enabled && !s.web.unavailable && crate::web::initialized() {
        root = root.child(
            el().key("reader-host")
                .pin(None, Some(0.0), Some(0.0), None)
                .size(1.0, 1.0)
                .native_view_under(&crate::web::host()),
        );
    }
    // Size the prefetched document like the full-width reader while its host is hidden.
    let mail_height = cx.window_size().1 - full_screen_top - STATUS_HEIGHT;
    crate::web::note_size(
        f64::from(window_width),
        f64::from((mail_height - PANE_HEADER_HEIGHT).max(1.0)),
    );
    if let Some(prompt) = &s.search.prompt {
        root = root.child(search_prompt(prompt, &t));
    }
    if s.mode == Mode::Command && s.palette.is_none() {
        root = root.child(command_line(s, &t));
    }
    root = root.child(status_line(s, &t, dark));
    root = root.children(settings_diagnostic(s, &t));
    if s.picker.is_some() {
        root = root.child(picker_overlay(s, &t, dark, overlay_top));
    }
    if let Some(palette) = &s.palette {
        root = root.child(palette_overlay(s, palette, &t, overlay_top));
    }
    if let Some(dialog) = &s.snoozes.dialog {
        root = root.child(dialog.view(&t, overlay_top, overlay_height, cx.window_size().0));
    }
    if let Some(dialog) = &s.search.saved {
        root = root.child(dialog.view(&t, overlay_top, overlay_height, cx.window_size().0));
    }
    if let Some(panel) = &s.attachments {
        root = root.child(panel.view(&t, overlay_top, overlay_height, cx.window_size().0));
    }
    if s.help {
        root = root.child(help_overlay(s, &t, overlay_top, overlay_height));
    }
    if s.account.blocks_mail() {
        root = root.child(
            el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .fill(Color::BLACK.alpha(0.35))
                .pt(overlay_top)
                .center()
                .child(account_panel(s, &t, overlay_height)),
        );
    } else if s.account.phase == crate::account::Phase::Expired {
        root = root.child(
            row()
                .w_full()
                .gap(10.0)
                .px(12.0)
                .py(4.0)
                .child(
                    text(
                        s.account
                            .problem
                            .map_or("Gmail authorization expired", |problem| problem.message()),
                    )
                    .key("account-error")
                    .font(type_::BODY)
                    .color(t.text)
                    .grow(1.0)
                    .wrap(),
                )
                .children(s.writing.editor.is_none().then(|| {
                    account_button(
                        "account-reconnect",
                        "Reconnect Gmail",
                        &t,
                        State::begin_sign_in,
                    )
                }))
                .children(
                    (s.account.sign_out_failed && s.writing.editor.is_none()).then(|| {
                        account_button(
                            "account-retry-sign-out",
                            "Retry sign-out",
                            &t,
                            State::request_sign_out,
                        )
                    }),
                ),
        );
    }
    if let Some(panel) = &s.settings_panel
        && !s.account.blocks_mail()
    {
        root = root.child(crate::settings_panel::overlay(
            s,
            panel,
            &t,
            dark,
            cx.window_size().0,
            overlay_top,
            overlay_height,
        ));
    }
    window.child(root)
}

fn settings_diagnostic(s: &State, t: &Theme) -> Option<El> {
    s.settings_error.as_ref().map(|message| {
        text(message.clone())
            .key("settings-error")
            .font(type_::LABEL)
            .color(t.text_secondary)
            .px(12.0)
            .py(4.0)
            .wrap()
    })
}

fn account_button(
    key: &'static str,
    title: &str,
    t: &Theme,
    act: fn(&mut State) -> Vec<crate::reduce::Effect>,
) -> El {
    text(title.to_owned())
        .key(key)
        .role("button")
        .font(type_::BODY)
        .color(t.text)
        .fill(t.control_off)
        .px(12.0)
        .py(7.0)
        .radius(5.0)
        .on_press(move |s: &mut State, tx: &mut rune::Tx| {
            let effects = act(s);
            keys::apply(s, effects, tx);
        })
}

fn account_panel(s: &State, t: &Theme, height: f32) -> El {
    use crate::account::Phase;
    let (title, message) = match s.account.phase {
        Phase::Checking => ("Checking account", ""),
        Phase::Authorizing => (
            "Waiting for Google",
            "Complete authorization in your browser. Escape cancels this attempt.",
        ),
        Phase::Finishing => ("Connecting Gmail", "Preparing the local mailbox."),
        Phase::Switching => ("Switching account", "Preparing the local mailbox."),
        Phase::SigningOut => (
            "Signing out",
            "Stopping sync and removing the local credential.",
        ),
        Phase::ConfirmSignOut => (
            "Sign out of rune-mail?",
            "The mailbox will be hidden. Cached mail, drafts and pending work stay on this Mac and can resume after signing back in with the same account. This removes the device credential. Google account access can be revoked separately in your Google account settings.",
        ),
        _ => (
            "Sign in to Gmail",
            "Sign in to sync your mailbox. Signing in opens your browser.",
        ),
    };
    let mut buttons = match s.account.phase {
        Phase::SignedOut => vec![account_button(
            "account-sign-in",
            if s.account.problem.is_some() {
                "Retry sign-in"
            } else {
                "Sign in"
            },
            t,
            State::begin_sign_in,
        )],
        Phase::Authorizing => vec![account_button(
            "account-cancel",
            "Cancel",
            t,
            State::cancel_account_action,
        )],
        Phase::ConfirmSignOut => vec![
            account_button("account-cancel", "Cancel", t, State::cancel_account_action),
            account_button("account-sign-out", "Sign out", t, State::confirm_sign_out),
        ],
        _ => vec![],
    };
    if s.account.phase == Phase::SignedOut && s.account.can_choose() {
        buttons.push(account_button(
            "account-choose",
            "Accounts",
            t,
            State::open_accounts,
        ));
    }
    col().key("account-panel").role("dialog").label(title)
        .modal(false, |s: &mut State| { s.cancel_account_action(); })
        .modal_scope("signed-out-content")
        .w(480.0).max_h(height).scroll(ScrollSpec::default()).padding(20.0).gap(10.0)
        .fill(t.card).radius(10.0).border(1.0, t.card_border)
        .child(text(title).key("account-title").font(type_::TITLE).color(t.text))
        .children(s.account.owner().map(|owner| {
            text(owner.to_owned()).key("account-identity").font(type_::BODY).color(t.text).wrap()
        }))
        .children((!message.is_empty()).then(|| text(message).font(type_::BODY).color(t.text_secondary).wrap()))
        .children(s.account.problem.map(|problem| text(problem.message()).key("account-error").font(type_::BODY).color(t.text).wrap()))
        .children((s.account.problem == Some(crate::account::Problem::Configuration)).then(|| {
            text("Save the downloaded Desktop app JSON as ~/.config/rune-mail/client_secret.json or set RUNE_MAIL_CLIENT_SECRET to the file path.").font(type_::BODY).color(t.text_secondary).wrap()
        }))
        .child(row().gap(8.0).children(buttons))
}

/// `g<index>` into a stack buffer: keys of rows outside the window, no allocation.
fn gap_key(i: usize) -> heapless_key::Key {
    heapless_key::Key::new(i)
}

mod heapless_key {
    pub struct Key {
        buf: [u8; 24],
        len: usize,
    }
    impl Key {
        pub fn new(mut i: usize) -> Key {
            let mut digits = [0u8; 20];
            let mut n = 0;
            loop {
                digits[n] = b'0' + (i % 10) as u8;
                n += 1;
                i /= 10;
                if i == 0 {
                    break;
                }
            }
            let mut buf = [0u8; 24];
            buf[0] = b'g';
            for k in 0..n {
                buf[1 + k] = digits[n - 1 - k];
            }
            Key { buf, len: n + 1 }
        }
    }
    impl std::ops::Deref for Key {
        type Target = str;
        fn deref(&self) -> &str {
            std::str::from_utf8(&self.buf[..self.len]).unwrap_or("g")
        }
    }
}

fn list_pane(s: &State, t: &Theme, dark: bool, width: f32, header_padding: f32) -> El {
    use crate::search::{RemoteStatus, Status};
    let body = if s.listing_total() == 0 {
        let msg = if let Some(results) = &s.search.results {
            match &results.status {
                Status::Loading => "Searching cached mail…".into(),
                Status::Local if results.remote_status == RemoteStatus::Complete => {
                    "No results".into()
                }
                Status::Local => "No local results".into(),
                Status::Error(error) => format!("Local search failed: {error}"),
            }
        } else if s.mailbox_index_pending {
            "Loading mailbox…".into()
        } else {
            match &s.sync {
                Sync::SignedOut => "Not signed in: run `rmail login`".to_string(),
                Sync::Syncing | Sync::Starting => "Syncing...".into(),
                _ => format!("No messages in {}", s.mailbox.title()),
            }
        };
        col().key("list-empty").w_full().grow(1.0).center().child(
            text(msg)
                .key("list-state")
                .font(type_::BODY)
                .color(t.text_secondary)
                .wrap(),
        )
    } else {
        let visual = s.visual_bounds();
        let height = s.settings.density.row_height();
        let wide = width >= 760.0;
        let wide_subject_width = wide.then(|| (width * 0.29).min(420.).round() as u16);
        let inbox = s.uses_inbox_slots();
        let today = dates::local_day(s.now_ms);
        let list = col()
            // Rune retains measured heights per growth stack. Different densities
            // need independent stacks or old measurements shift restored offsets.
            .key(match s.settings.density {
                crate::settings::Density::Comfortable => "rows",
                crate::settings::Density::Compact => "compact-rows",
            })
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows_key_with(
                s.listing_total(),
                height,
                |s: &State, i, emit| match s.row_at(i).filter(|_| !s.uses_inbox_slots()) {
                    Some(t) => emit(&t.id),
                    None => emit(&gap_key(i)),
                },
                move |s: &State, i| match s.row_at(i) {
                    Some(thread) => {
                        let row = thread_row(
                            s,
                            i,
                            dark,
                            wide_subject_width,
                            visual.is_some_and(|(start, end)| (start..=end).contains(&i)),
                        );
                        if inbox {
                            col()
                                .w_full()
                                .children(inbox_section(s, i, thread.last_date, today).map(
                                    |section| {
                                        text(section.label(today))
                                            .key(format!("date-section-{i}"))
                                            .role("heading")
                                            .level(2)
                                            .w_full()
                                            .h(26.)
                                            .pt(6.)
                                            .px(if wide { 24. } else { 16. })
                                            .font(type_::LABEL)
                                            .color(tok::theme(dark).text_secondary)
                                    },
                                ))
                                .child(row.key(&thread.id))
                        } else {
                            row
                        }
                    }
                    // Between the loaded window and a jump target: filled in as it nears.
                    None => el().h(height).w_full(),
                },
            )
            // A far jump shapes the destination band in one frame. These
            // mostly fixed-height rows need only a small margin around the viewport.
            .virtual_overscan(0.5, 0.2)
            .virtual_rows_version(if s.uses_inbox_slots() {
                (
                    true,
                    s.listing_epoch,
                    dark,
                    s.settings.accent,
                    s.settings.initials,
                    (s.settings.density, wide, today),
                )
            } else {
                (
                    false,
                    s.rows_rev,
                    dark,
                    s.settings.accent,
                    s.settings.initials,
                    (s.settings.density, wide, today),
                )
            })
            .on_visible_rows(|s: &mut State, r| s.on_visible(r));
        col()
            .key("list-viewport")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(list)
    };
    let mut list = col().key("list").w(width).h_full().fill(t.card);
    let settings_button = || settings_button(s, t, dark, width >= 600.);
    if let Some(results) = &s.search.results {
        let scope = if results.remote_status == RemoteStatus::Unavailable {
            "Local search"
        } else {
            "Search"
        };
        let title = if results.local_count() >= crate::search::RESULT_LIMIT as usize {
            if results.remote_status == RemoteStatus::Unavailable {
                format!("{scope} · first {}", crate::search::RESULT_LIMIT)
            } else {
                format!("{scope} · first {} local", crate::search::RESULT_LIMIT)
            }
        } else {
            scope.into()
        };
        let mut header = col()
            .w_full()
            .pb(10.0)
            .gap(4.0)
            .child(
                pane_header("search-header", header_padding)
                    .child(
                        text(title)
                            .key("search-title")
                            .font(type_::TITLE)
                            .color(t.text)
                            .truncate()
                            .grow(1.),
                    )
                    .children(
                        s.mailbox_idle()
                            .then(|| crate::saved_search::bookmark(s, t)),
                    )
                    .children(s.mailbox_idle().then(settings_button)),
            )
            .child(
                row()
                    .w_full()
                    .center_y()
                    .px(PANE_HEADER_PADDING)
                    .gap(8.)
                    .child(
                        text(results.query.clone())
                            .key("search-query")
                            .font(type_::BODY)
                            .color(t.text_secondary)
                            .grow(1.)
                            .min_w(0.)
                            .truncate(),
                    )
                    .children(
                        s.mailbox_idle()
                            .then(|| crate::saved_search::save_button(s, t)),
                    ),
            );
        let remote_status = match results.remote_status {
            RemoteStatus::Loading => Some("Searching Gmail…"),
            RemoteStatus::Failed => Some("Gmail results may be incomplete"),
            _ => None,
        };
        if let Some(msg) = remote_status {
            header = header.child(
                text(msg)
                    .key("remote-search-state")
                    .font(type_::LABEL)
                    .color(t.text_secondary)
                    .px(PANE_HEADER_PADDING),
            );
        }
        if !results.hits.is_empty() && matches!(results.status, Status::Error(_)) {
            header = header.child(
                text("Local search failed")
                    .font(type_::LABEL)
                    .color(t.text_secondary)
                    .px(PANE_HEADER_PADDING),
            );
        }
        list = list.child(header);
    } else {
        list = list.child(
            pane_header("mailbox-header", header_padding)
                .child(
                    text(s.mailbox.title())
                        .key("mailbox-title")
                        .role("heading")
                        .level(1)
                        .font(TextStyle::new(21., 700.))
                        .color(t.text)
                        .truncate()
                        .grow(1.),
                )
                .children(crate::snooze::header(s, t))
                .children(
                    s.mailbox_idle()
                        .then(|| crate::saved_search::bookmark(s, t)),
                )
                .children(s.mailbox_idle().then(settings_button)),
        );
    }
    list.child(body)
}

pub(crate) fn settings_button(s: &State, t: &Theme, dark: bool, show_text: bool) -> El {
    let accent = s.settings.accent.color(dark);
    row()
        .key("customize")
        .role("button")
        .label("Settings")
        .help("Settings")
        .help_keys(["⌘", ","])
        .center_y()
        .gap(6.)
        .px(10.)
        .py(6.)
        .radius(8.)
        .fill(t.bg)
        .hover(t.hover)
        .child(rune::icon(&SLIDERS, 16.).color(accent))
        .children(show_text.then(|| text("Settings").font(type_::LABEL).color(t.text)))
        .children(show_text.then(|| text("⌘,").font(type_::LABEL).color(t.text_secondary)))
        .on_press(|s: &mut State, tx: &mut rune::Tx| {
            let fx = s.open_settings();
            keys::apply(s, fx, tx);
        })
}

static SLIDERS: rune::Icon = rune::Icon {
    name: "sliders",
    view: 24.,
    body: r#"<path d="M3 7H6M12 7H21M3 17H12M18 17H21" stroke="currentColor" stroke-width="2" stroke-linecap="round"/><circle cx="9" cy="7" r="3" fill="none" stroke="currentColor" stroke-width="2"/><circle cx="15" cy="17" r="3" fill="none" stroke="currentColor" stroke-width="2"/>"#,
};

fn search_prompt(prompt: &crate::search::Prompt, t: &Theme) -> El {
    row()
        .key("search-prompt")
        .w_full()
        .h(34.0)
        .px(12.0)
        .gap(8.0)
        .center_y()
        .fill(t.control_off)
        .child(text("Search").font(type_::BODY).color(t.text))
        .child(
            text_input(&prompt.edit, type_::BODY)
                .key("search-input")
                .label("Search cached mail")
                .single_line()
                .grow(1.0)
                .on_edit_opt(|s: &mut State| {
                    s.search.prompt.as_mut().map(|prompt| &mut prompt.edit)
                })
                .on_focus_change(|s: &mut State, focused, _| s.search_focus(focused)),
        )
}

// Bound first-draw shaping work. Each field fades at the available width after shaping once.
const WHO_CHARS: usize = 64;
const SUBJECT_CHARS: usize = 88;
const SNIPPET_CHARS: usize = 88;

fn inbox_section(
    s: &State,
    i: usize,
    timestamp: i64,
    today: chrono::NaiveDate,
) -> Option<dates::InboxSection> {
    let section = dates::InboxSection::at(timestamp, today, &Local)?;
    if i == 0 {
        return Some(section);
    }
    // At a paging edge the previous row may be unknown. Wait until it is loaded.
    let previous = s.row_at(i - 1)?;
    (dates::InboxSection::at(previous.last_date, today, &Local) != Some(section)).then_some(section)
}

fn thread_row(
    s: &State,
    i: usize,
    dark: bool,
    wide_subject_width: Option<u16>,
    in_visual: bool,
) -> El {
    let wide = wide_subject_width.is_some();
    let th = s.row_at(i).expect("checked by the caller");
    let sel = s.listing_selected() == Some(th.id.as_str());
    let marked = s.listing_marked().contains(&th.id);
    let excerpt = s
        .search
        .results
        .as_ref()
        .and_then(|results| results.hits.get(i))
        .map_or(th.snippet.as_str(), |hit| hit.excerpt.as_str());
    let search = s.search.results.is_some();
    let epoch = s.listing_epoch;
    let remote = s
        .search
        .results
        .as_ref()
        .is_some_and(|results| i >= results.local_count());
    let owner = crate::unified::split(&th.id).0;
    let wake = !search && s.mailbox == crate::state::MailboxView::Snoozed;
    let date = if wake {
        s.snoozes.label(&th.id)
    } else {
        dates::relative(th.last_date, s.now_ms, &Local)
    };
    let version = (
        sel,
        marked,
        in_visual,
        dark,
        &date,
        th.unread_count,
        th.message_count,
        excerpt,
        (
            search,
            remote,
            epoch,
            s.settings.accent,
            s.settings.initials,
            s.settings.density,
        ),
        &th.senders,
        &th.subject,
        (s.pane == Pane::Reader, wide_subject_width),
    );
    memo(th.id.clone(), version, || {
        let t = tok::theme(dark);
        let unread = th.unread();
        let style = TextStyle::new(13., if unread { 700. } else { 550. });
        let who = if th.message_count > 1 {
            format!(
                "{} ({})",
                crate::text::clip(&th.senders, WHO_CHARS),
                th.message_count
            )
        } else {
            crate::text::clip(&th.senders, WHO_CHARS)
        };
        let id = th.id.clone();
        // selection beats the visual range, the range beats marks
        let fill = if sel {
            if s.pane == Pane::List {
                s.settings.accent.color(dark).alpha(0.15)
            } else {
                t.control_off
            }
        } else if in_visual {
            s.settings.accent.color(dark).alpha(0.12)
        } else if marked {
            t.control_off
        } else {
            t.card
        };
        // `✓` marks a marked thread, `▶` one inside the visual range
        let marker = if marked {
            "✓"
        } else if in_visual {
            "▶"
        } else {
            ""
        };
        let subject = || {
            text(crate::text::clip(&th.subject, SUBJECT_CHARS))
                .font(if unread { style } else { type_::BODY })
                .color(t.text)
                .truncate_fade()
        };
        let compact = s.settings.density == crate::settings::Density::Compact;
        let accent = s.settings.accent.color(dark);
        let sender = text(who).font(style).color(t.text).truncate_fade();
        let indicator = if !marker.is_empty() {
            Some(
                text(marker)
                    .key(format!("rowmark-{}", th.id))
                    .font(type_::LABEL)
                    .color(accent),
            )
        } else {
            unread.then(|| el().size(7., 7.).radius(4.).fill(accent))
        };
        let remote_badge = remote.then(|| {
            text("Gmail")
                .key(format!("remote-{}", th.id))
                .font(type_::LABEL)
                .color(t.text_secondary)
        });
        let date = text(date.clone())
            .key(if wake {
                format!("snooze-until-{}", th.id)
            } else {
                format!("date-{}", th.id)
            })
            .font(type_::LABEL)
            .color(t.text_secondary);
        let account_width = if wide { 132. } else { 160. };
        let account = owner.map(|owner| {
            text(owner.to_owned())
                .key(format!("owner-{}", th.id))
                .label(owner)
                .font(type_::LABEL)
                .color(t.text_secondary)
                .max_w(account_width)
                .truncate()
        });
        let snippet = || {
            text(crate::text::clip(excerpt, SNIPPET_CHARS))
                .font(if wide {
                    TextStyle::new(13., 400.)
                } else {
                    type_::LABEL
                })
                .color(t.text_secondary)
                .truncate_fade()
        };
        let content = if let Some(subject_width) = wide_subject_width {
            row()
                .grow(1.)
                .min_w(0.)
                .center_y()
                .gap(12.)
                .child(
                    row()
                        .w(180.)
                        .gap(6.)
                        .center_y()
                        .child(sender.grow(1.).min_w(0.))
                        .children(indicator),
                )
                .child(
                    row()
                        .grow(1.)
                        .min_w(0.)
                        .center_y()
                        .gap(10.)
                        .child(subject().max_w(f32::from(subject_width)).min_w(0.))
                        .child(snippet().grow(1.).min_w(0.)),
                )
                .children(remote_badge)
                .child(
                    col()
                        .w(if owner.is_some() { account_width } else { 96. })
                        .items_end()
                        .child(date)
                        .children(account),
                )
        } else {
            col()
                .grow(1.)
                .min_w(0.)
                .child(
                    row()
                        .w_full()
                        .gap(8.)
                        .center_y()
                        .child(sender.grow(1.))
                        .children(indicator)
                        .children(remote_badge)
                        .child(date),
                )
                .children((!compact).then(subject))
                .child(
                    row()
                        .w_full()
                        .gap(8.)
                        .center_y()
                        .child(
                            if compact { subject() } else { snippet() }
                                .grow(1.)
                                .min_w(0.),
                        )
                        .children(account),
                )
        };
        row()
            .w_full()
            .h(s.settings.density.row_height())
            .px(if wide { 16. } else { 8. })
            .center_y()
            .child(
                row()
                    .w_full()
                    .h(s.settings.density.row_height() - 8.)
                    .center_y()
                    .gap(8.)
                    .px(8.)
                    .radius(10.)
                    .fill(fill)
                    .hover(t.hover)
                    .on_press(move |s: &mut State, tx: &mut rune::Tx| {
                        if s.listing_epoch != epoch || s.writing.drafts {
                            return;
                        }
                        let fx = s.click_thread(&id);
                        keys::apply(s, fx, tx);
                    })
                    .children(
                        s.settings
                            .initials
                            .then(|| crate::avatar::view(&th.id, &th.senders, compact)),
                    )
                    .child(content),
            )
    })
}

fn command_line(s: &State, t: &Theme) -> El {
    let input = row()
        .key("command-line")
        .w_full()
        .h(28.0)
        .px(12.0)
        .gap(6.0)
        .center_y()
        .fill(t.control_off)
        .child(text(":").font(type_::BODY).color(t.text))
        .child(
            text_input(&s.cmdline, type_::BODY)
                .key("cmdline")
                .label("Command line")
                .single_line()
                .grow(1.0)
                .on_edit(|s: &mut State| &mut s.cmdline)
                .on_focus_change(|s: &mut State, focused, _| {
                    if !focused {
                        s.focus_lost_command_line();
                    }
                }),
        );
    col()
        .w_full()
        .fill(t.control_off)
        .children(
            (!s.cmdline.text.trim().is_empty() || s.completion_selected().is_some())
                .then(|| completion_choices(s, t)),
        )
        .child(input)
}

fn completion_choices(s: &State, t: &Theme) -> El {
    let selected = s.completion_selected();
    let start = selected
        .unwrap_or(0)
        .saturating_sub(crate::palette::MAX_ROWS - 1);
    let rows = s.completion_rows();
    let active = !rows.is_empty();
    col()
        .key("completion-rows")
        .w_full()
        .gap(2.0)
        .children(
            rows.into_iter()
                .enumerate()
                .skip(start)
                .take(crate::palette::MAX_ROWS)
                .map(|(index, candidate)| {
                    let target = candidate.target;
                    row()
                        .key(format!("completion-{index}"))
                        .w_full()
                        .gap(12.0)
                        .px(8.0)
                        .py(4.0)
                        .fill(if selected == Some(index) {
                            t.control_off
                        } else {
                            t.card
                        })
                        .child(
                            text(candidate.title)
                                .font(type_::BODY)
                                .color(t.text)
                                .truncate()
                                .grow(1.0),
                        )
                        .child(
                            text(candidate.detail)
                                .font(type_::LABEL)
                                .color(t.text_secondary)
                                .truncate(),
                        )
                        .on_press(move |s: &mut State, tx: &mut rune::Tx| {
                            let effects = s.choose_completion_target(target.clone());
                            keys::apply(s, effects, tx);
                        })
                }),
        )
        .children(active.then(|| {
            text("↑ ↓ or Tab to select · Enter to confirm")
                .font(type_::LABEL)
                .color(t.text_secondary)
                .px(8.0)
        }))
}

fn palette_overlay(s: &State, palette: &crate::palette::Palette, t: &Theme, top: f32) -> El {
    let title = match palette.source {
        crate::palette::Source::Labels => "Go to label",
        crate::palette::Source::Accounts => "Accounts",
        crate::palette::Source::SendFrom => "Send from",
        crate::palette::Source::DraftAccount => "Drafts for",
        _ => "Command palette",
    };
    let dialog = col()
        .key("command-palette")
        .role("dialog")
        .label(title)
        .modal(false, |s: &mut State| {
            s.close_palette();
        })
        .w(420.0)
        .padding(14.0)
        .gap(8.0)
        .fill(t.card)
        .radius(10.0)
        .border(1.0, t.card_border)
        .child(text(title).font(type_::TITLE).color(t.text))
        .child(
            text_input(&palette.edit, type_::BODY)
                .key("palette-input")
                .label(title)
                .single_line()
                .on_edit_opt(|s: &mut State| s.palette.as_mut().map(|palette| &mut palette.edit))
                .on_focus_change(|s: &mut State, focused, tx| {
                    if !focused {
                        let effects = s.close_palette();
                        keys::apply(s, effects, tx);
                    }
                }),
        )
        .child(completion_choices(s, t));
    el().key("palette-scrim")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .pt(top)
        .fill(Color::BLACK.alpha(0.35))
        .center()
        .child(dialog)
}

fn status_line(s: &State, t: &Theme, dark: bool) -> El {
    let mode = match s.mode {
        Mode::Normal => "NORMAL",
        Mode::Visual => "VISUAL",
        Mode::Insert => "INSERT",
        Mode::Command => "COMMAND",
        Mode::Hint => "HINT",
    };
    let sync = match &s.sync {
        Sync::Starting => "Starting".to_string(),
        Sync::Idle => "Synced".into(),
        Sync::Syncing => "Syncing".into(),
        Sync::Offline => "Offline".into(),
        Sync::Error(e) => format!("Error: {e}"),
        Sync::SignedOut => "Signed out".into(),
        Sync::Local => "Local".into(),
    };
    let warn = Color {
        r: 0.86,
        g: 0.3,
        b: 0.25,
        a: 1.0,
    };
    let (msg, msg_color) = match (
        &s.config_error,
        &s.notice,
        s.send_toast().or_else(|| s.toast_text()),
    ) {
        // the undo toast outranks a transient notice
        (_, _, Some(toast)) => (toast, s.settings.accent.color(dark)),
        (_, Some(n), _) => (n.clone(), s.settings.accent.color(dark)),
        (Some(e), None, _) => (e.clone(), warn),
        _ => (String::new(), t.text_secondary),
    };
    let sync_color = if matches!(s.sync, Sync::Error(_) | Sync::SignedOut) {
        warn
    } else {
        t.text_secondary
    };
    row()
        .key("status")
        .w_full()
        .h(STATUS_HEIGHT)
        .px(12.0)
        .gap(14.0)
        .center_y()
        .fill(t.card)
        .child(
            text(mode)
                .px(8.)
                .py(3.)
                .radius(6.)
                .fill(s.settings.accent.color(dark).alpha(0.12))
                .key("status-mode")
                .font(type_::SECTION)
                .color(s.settings.accent.color(dark)),
        )
        .child(
            text(s.pending_text())
                .key("status-pending")
                .font(type_::LABEL)
                .color(t.text),
        )
        .child(
            text(s.ops_text())
                .key("status-ops")
                .font(type_::LABEL)
                .color(t.text_secondary),
        )
        .child(match &s.web.link_status {
            Some(ls) => link_status(s, ls, t, dark, warn),
            None => text(msg)
                .key("status-notice")
                .font(type_::LABEL)
                .color(msg_color)
                .truncate()
                .grow(1.0),
        })
        .child(
            text(s.position_text())
                .key("status-pos")
                .font(type_::LABEL)
                .color(t.text_secondary),
        )
        .child(
            text(if s.writing.drafts {
                "Drafts"
            } else if s.search.results.is_some() {
                "Search"
            } else {
                s.mailbox.title()
            })
            .key("status-mailbox")
            .font(type_::LABEL)
            .color(t.text_secondary)
            .truncate(),
        )
        .children(s.account.owner().map(|owner| {
            let shown = if s.writing.drafts || s.writing.editor.is_some() {
                s.writing.owner.as_deref().unwrap_or(owner)
            } else if s.unified.enabled {
                "All accounts"
            } else {
                owner
            };
            text(shown.to_owned())
                .key("status-account")
                .role("button")
                .label(format!("Accounts. {shown}"))
                .font(type_::LABEL)
                .color(t.text)
                .truncate()
                .on_press(|s: &mut State, tx: &mut rune::Tx| {
                    let effects = s.open_accounts();
                    keys::apply(s, effects, tx);
                })
        }))
        .child(
            text(sync)
                .key("status-sync")
                .font(type_::LABEL)
                .color(sync_color),
        )
        .child(
            text(match s.unread_count() {
                Some(n) => format!("{n} unread"),
                None if s.unread_failed => String::new(),
                None => "... unread".into(),
            })
            .key("status-unread")
            .font(type_::LABEL)
            .color(t.text_secondary),
        )
}

/// The label picker: a filter field over the account's labels; Enter takes
/// the best match, Esc cancels, click works too.
fn picker_overlay(s: &State, t: &Theme, dark: bool, top: f32) -> El {
    let Some(p) = &s.picker else {
        return el().key("picker");
    };
    let title = match p.pick {
        Pick::AddLabel => "Add label",
        Pick::MoveToLabel => "Move to label",
    };
    let targets = p.targets.len();
    let mut list = col().w_full().gap(2.0);
    for (i, (id, name)) in s.picker_rows().into_iter().take(12).enumerate() {
        list = list.child(
            text(name.clone())
                .key(format!("pick-row-{i}"))
                .font(if i == 0 { UNREAD_BOLD } else { type_::BODY })
                .color(if i == 0 {
                    s.settings.accent.color(dark)
                } else {
                    t.text
                })
                .w_full()
                .truncate()
                .on_press({
                    // Enter applies the best match; a click applies this one
                    let targets = p.targets.clone();
                    let id = id.clone();
                    let pick = p.pick;
                    let epoch = s.listing_epoch;
                    move |s: &mut State, tx: &mut rune::Tx| {
                        if s.listing_epoch != epoch
                            || !s.picker.as_ref().is_some_and(|picker| {
                                picker.pick == pick
                                    && std::sync::Arc::ptr_eq(&picker.targets, &targets)
                            })
                        {
                            return;
                        }
                        let fx = s.picker_choose(&id, &targets, pick);
                        keys::apply(s, fx, tx);
                    }
                }),
        );
    }
    if s.picker_rows().is_empty() {
        list = list.child(
            text("no label matches")
                .key("pick-none")
                .font(type_::BODY)
                .color(t.text_secondary),
        );
    }
    let dialog = col()
        .key("picker")
        .role("dialog")
        .label(title)
        .modal(true, |s: &mut State| s.picker_cancel())
        .w(360.0)
        .padding(16.0)
        .gap(8.0)
        .fill(t.card)
        .radius(10.0)
        .border(1.0, t.card_border)
        .child(
            text(format!(
                "{title} · {targets} thread{}",
                if targets == 1 { "" } else { "s" }
            ))
            .key("picker-title")
            .font(type_::TITLE)
            .color(t.text),
        )
        .child(
            text_input(&p.filter, type_::BODY)
                .key("label-filter")
                .label("Filter labels")
                .single_line()
                .grow(1.0)
                .on_edit(|s: &mut State| match s.picker.as_mut() {
                    Some(p) => &mut p.filter,
                    None => unreachable!("the field exists only while the picker is open"),
                })
                .on_focus_change(|s: &mut State, focused, _| {
                    // the mode follows focus, like the command line
                    if !focused {
                        s.picker_cancel();
                    }
                }),
        )
        .child(
            text("Enter applies the highlighted label · Esc cancels")
                .key("picker-hint")
                .font(type_::LABEL)
                .color(t.text_secondary),
        )
        .child(
            col()
                .key("picker-scroll")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .max_h(240.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(list),
        );
    el().key("picker-scrim")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .pt(top)
        .center()
        .fill(Color::BLACK.alpha(0.35))
        .child(dialog)
}

fn help_overlay(s: &State, t: &Theme, top: f32, height: f32) -> El {
    let mut content = col().w_full().gap(4.0);
    for sec in help::sections(s.engine.keymap()) {
        content = content.child(
            text(sec.title)
                .font(type_::SECTION)
                .color(t.text_secondary)
                .py(6.0),
        );
        for (keys, action, ok) in sec.rows {
            let c = if ok { t.text } else { t.text_secondary };
            let label = if ok {
                action
            } else {
                format!("{action} (unavailable)")
            };
            content = content.child(
                row()
                    .w_full()
                    .gap(12.0)
                    .child(text(keys).font(type_::MONO_CAPTION).color(c).w(110.0))
                    .child(text(label).font(type_::BODY).color(c)),
            );
        }
    }
    content = content.child(
        text(help::switch_guidance(s.engine.keymap(), s.preset))
            .key("help-switch-back")
            .font(type_::LABEL)
            .color(t.text_secondary)
            .wrap()
            .w_full()
            .py(8.0),
    ).child(
        text("To set your startup preset, use preset = \"vim\" or preset = \"gmail\" in ~/.config/rune-mail/keys.toml (or the file set by RUNE_MAIL_KEYS).")
            .key("help-persistence")
            .font(type_::LABEL)
            .color(t.text_secondary)
            .wrap()
            .w_full(),
    );
    let dialog = col()
        .key("help")
        .role("dialog")
        .label("Keyboard shortcuts")
        .modal(true, |s: &mut State| {
            s.close_help();
        })
        .w(460.0)
        .h(height.min(520.0))
        .padding(16.0)
        .gap(8.0)
        .fill(t.card)
        .radius(10.0)
        .border(1.0, t.card_border)
        .child(
            text(format!("Keyboard shortcuts ({})", s.preset))
                .key("help-title")
                .font(type_::TITLE)
                .color(t.text),
        )
        .child(
            text("↑ ↓, Page Up/Down, Home/End · Esc to close")
                .font(type_::LABEL)
                .color(t.text_secondary),
        )
        .child(
            col()
                .key("help-scroll")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(content),
        );
    el().key("help-scrim")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .pt(top)
        .center()
        .fill(Color::BLACK.alpha(0.35))
        .child(dialog)
}

/// A chosen link: its host with the registrable domain in bold, then why it needs care.
fn link_status(s: &State, ls: &crate::links::LinkStatus, t: &Theme, dark: bool, warn: Color) -> El {
    let confirm = matches!(
        s.web.hint.as_ref().map(|h| &h.phase),
        Some(crate::webstate::HintPhase::Confirm(_))
    );
    let mut r = row()
        .key("status-notice")
        .grow(1.0)
        .min_w(0.0)
        .gap(0.0)
        .center_y()
        .child(
            text("link: ")
                .key("status-link-prefix")
                .font(type_::LABEL)
                .color(t.text_secondary),
        )
        .child(
            text(ls.before.clone())
                .key("status-link-before")
                .font(type_::LABEL)
                .color(t.text),
        );
    if !ls.bold.is_empty() {
        r = r.child(
            text(ls.bold.clone())
                .key("status-link-bold")
                .font(UNREAD_BOLD)
                .color(t.text),
        );
    }
    if !ls.after.is_empty() {
        r = r.child(text(ls.after.clone()).font(type_::LABEL).color(t.text));
    }
    if let Some(w) = &ls.warn {
        r = r.child(
            text(format!(
                "  {w}{}",
                if confirm {
                    ": Enter opens, Esc cancels"
                } else {
                    ""
                }
            ))
            .key("status-link-warn")
            .font(type_::LABEL)
            .color(warn),
        );
    }
    let _ = dark;
    r
}
