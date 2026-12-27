use crate::{
    keys,
    reduce::Effect,
    settings::{Accent, Density, MAX_CACHE_DAYS, MAX_SEND_UNDO_SECONDS, Settings, Theme},
    state::State,
};
use keymap::{Code, Key, Mode};
use rune::{
    Color, El, TextStyle, col, row, text,
    tok::{self, type_},
};

impl Accent {
    pub fn color(self, dark: bool) -> Color {
        let (day, night) = match self {
            Self::Indigo => (0x5146ce, 0xafa8ff),
            Self::Jade => (0x00715e, 0x5fdbc2),
            Self::Rose => (0xb62b62, 0xff94be),
            Self::Ocean => (0x0966ae, 0x76c7ff),
        };
        Color::srgb(if dark { night } else { day })
    }
}

#[derive(PartialEq)]
struct Listing {
    epoch: u64,
    total: usize,
    selected: Option<String>,
    index: Option<usize>,
    height: f32,
}

impl Listing {
    fn current(s: &State) -> Self {
        Self {
            epoch: s.listing_epoch,
            total: s.listing_total(),
            selected: s.listing_selected().map(str::to_owned),
            index: s.selected_index(),
            height: s.list_h.get(),
        }
    }
}

pub(crate) struct Panel {
    signature: Option<(String, rune::TextEdit)>,
    viewport: Option<(Listing, f32)>,
    previewed_density: bool,
    original: Settings,
    mail: Settings,
    typing: bool,
    focus: usize,
    error: bool,
    default_app: DefaultApp,
}

#[derive(Clone, Copy, PartialEq)]
enum Choice {
    Theme(Theme),
    Accent(Accent),
    Density(Density),
    Initials(bool),
}
use Choice::{Accent as A, Density as D, Initials as I, Theme as T};
const GROUPS: &[(&str, &[Choice])] = &[
    (
        "Theme",
        &[T(Theme::System), T(Theme::Light), T(Theme::Dark)],
    ),
    (
        "Accent",
        &[
            A(Accent::Indigo),
            A(Accent::Jade),
            A(Accent::Rose),
            A(Accent::Ocean),
        ],
    ),
    (
        "Row spacing",
        &[D(Density::Comfortable), D(Density::Compact)],
    ),
    ("Sender initials", &[I(true), I(false)]),
];

impl Choice {
    fn title(self) -> &'static str {
        match self {
            T(Theme::System) => "System",
            T(Theme::Light) => "Light",
            T(Theme::Dark) => "Dark",
            A(Accent::Indigo) => "Indigo",
            A(Accent::Jade) => "Jade",
            A(Accent::Rose) => "Rose",
            A(Accent::Ocean) => "Ocean",
            D(Density::Comfortable) => "Comfortable",
            D(Density::Compact) => "Compact",
            I(true) => "Show",
            I(false) => "Hide",
        }
    }
    fn selected(self, s: Settings) -> bool {
        match self {
            T(v) => s.theme == v,
            A(v) => s.accent == v,
            D(v) => s.density == v,
            I(v) => s.initials == v,
        }
    }
}

#[derive(Clone, Copy)]
enum Action {
    Focus(usize),
    Clear,
    MakeDefault,
    Alerts(bool),
    Step(usize, i32),
    Select(usize, Choice),
    Reset,
    Cancel,
    Save,
}

const ALERTS: usize = GROUPS.len();
const UNDO: usize = ALERTS + 1;
const CACHE: usize = UNDO + 1;
const DEFAULT_APP: usize = CACHE + 1;
const SIGNATURE: usize = DEFAULT_APP + 1;
const ROWS: usize = SIGNATURE + 1;

#[derive(Clone, Copy, PartialEq)]
enum DefaultApp {
    Unavailable,
    Available,
    Pending,
    Current,
    Failed,
}

impl DefaultApp {
    fn current() -> Self {
        use objc2_foundation::{NSBundle, NSURL, ns_string};
        if cfg!(test) || crate::boot::offline_mode() {
            return Self::Unavailable;
        }
        let bundle = NSBundle::mainBundle();
        if bundle.bundleIdentifier().as_deref() != Some(ns_string!("dev.runemail.app")) {
            return Self::Unavailable;
        }
        let url = NSURL::URLWithString(ns_string!("mailto:")).unwrap();
        let workspace = objc2_app_kit::NSWorkspace::sharedWorkspace();
        if workspace.URLForApplicationToOpenURL(&url).as_deref() == Some(&bundle.bundleURL()) {
            Self::Current
        } else {
            Self::Available
        }
    }

    fn request(&mut self, handle: rune::AppHandle<State>) {
        use objc2_foundation::{NSBundle, NSError, ns_string};
        if !matches!(self, Self::Available | Self::Failed) {
            return;
        }
        *self = Self::Pending;
        let done = block2::RcBlock::new(move |error: *mut NSError| {
            let success = error.is_null();
            handle.update(move |s, _| {
                if let Some(panel) = &mut s.settings_panel {
                    panel.default_app = if success { Self::Current } else { Self::Failed };
                }
            });
        });
        objc2_app_kit::NSWorkspace::sharedWorkspace()
            .setDefaultApplicationAtURL_toOpenURLsWithScheme_completionHandler(
                &NSBundle::mainBundle().bundleURL(),
                ns_string!("mailto"),
                Some(&done),
            );
    }
}

impl Panel {
    pub(crate) fn editing_signature(&self) -> bool {
        self.focus == SIGNATURE && self.signature.is_some()
    }

    fn number(&mut self, row: usize) -> (&mut u32, u32, u32) {
        match row {
            UNDO => (&mut self.mail.send_undo_seconds, 0, MAX_SEND_UNDO_SECONDS),
            CACHE => (&mut self.mail.cache_days, 1, MAX_CACHE_DAYS),
            _ => unreachable!(),
        }
    }
}

impl State {
    pub(crate) fn mailbox_idle(&self) -> bool {
        self.mode == Mode::Normal
            && self.attachments.is_none()
            && self.settings_panel.is_none()
            && !self.help
            && !self.account.blocks_mail()
            && self.picker.is_none()
            && self.palette.is_none()
            && self.snoozes.dialog.is_none()
            && self.search.saved.is_none()
            && self.search.prompt.is_none()
            && self.writing.decision.is_none()
            && self.writing.editor.is_none()
            && !self.writing.drafts
    }
    pub(crate) fn remember_list_offset(&mut self, offset: f32) {
        let listing = Listing::current(self);
        if let Some(panel) = self.settings_panel.as_mut()
            && !panel.previewed_density
        {
            panel.viewport = Some((listing, offset));
        }
    }

    pub(crate) fn open_settings(&mut self) -> Vec<Effect> {
        if self.mailbox_idle() {
            self.engine.reset();
            let signature = self.signature_owner(None).map(|owner| {
                let text = self.signatures.get(&owner).cloned().unwrap_or_default();
                (owner, rune::TextEdit::new(text))
            });
            self.settings_panel = Some(Panel {
                signature,
                viewport: None,
                previewed_density: false,
                original: self.settings,
                mail: self.settings,
                typing: false,
                focus: 0,
                error: false,
                default_app: DefaultApp::current(),
            });
            return vec![Effect::CaptureListOffset];
        }
        vec![]
    }
    pub(crate) fn settings_key(&mut self, key: Key, repeat: bool) -> Vec<Effect> {
        let Some(panel) = self.settings_panel.as_mut() else {
            return vec![];
        };
        let group = panel.focus;
        let action = match key.code() {
            Code::Enter if group == SIGNATURE && key.mods().cmd && !repeat => Action::Save,
            Code::Tab if key.mods().shift => Action::Focus((group + ROWS - 1) % ROWS),
            _ if !key.mods().is_none() => return vec![],
            Code::Up | Code::Char('k') => Action::Focus((group + ROWS - 1) % ROWS),
            Code::Down | Code::Char('j') | Code::Tab => Action::Focus((group + 1) % ROWS),
            Code::Char('s') => Action::Focus(SIGNATURE),
            Code::Char('[') => Action::Focus(0),
            Code::Char(']') => Action::Focus(ALERTS),
            Code::Space if group == ALERTS => Action::Alerts(!panel.mail.notifications),
            Code::Space if group == DEFAULT_APP && !repeat => Action::MakeDefault,
            Code::Char(c @ '0'..='9') if matches!(group, UNDO | CACHE) => {
                let append = panel.typing;
                let (value, min, max) = panel.number(group);
                let prefix = if append { *value * 10 } else { 0 };
                let next = prefix + c.to_digit(10).unwrap();
                *value = next.clamp(min, max);
                panel.typing = next >= min;
                return vec![];
            }
            Code::Backspace if matches!(group, UNDO | CACHE) => {
                let (value, min, _) = panel.number(group);
                let shorter = *value / 10;
                *value = shorter.max(min);
                panel.typing = shorter > 0;
                return vec![];
            }
            Code::Left | Code::Right | Code::Char('h' | 'l')
                if matches!(group, ALERTS | UNDO | CACHE) =>
            {
                let right = matches!(key.code(), Code::Right | Code::Char('l'));
                if group == ALERTS {
                    Action::Alerts(right)
                } else {
                    Action::Step(group, if right { 1 } else { -1 })
                }
            }
            Code::Left | Code::Right | Code::Char('h' | 'l') if group < GROUPS.len() => {
                let choices = GROUPS[group].1;
                let index = choices
                    .iter()
                    .position(|v| v.selected(self.settings))
                    .unwrap();
                let delta = if matches!(key.code(), Code::Left | Code::Char('h')) {
                    choices.len() - 1
                } else {
                    1
                };
                Action::Select(group, choices[(index + delta) % choices.len()])
            }
            Code::Enter if !repeat => Action::Save,
            Code::Esc if !repeat => Action::Cancel,
            Code::Char('r') if group != SIGNATURE => Action::Reset,
            _ => return vec![],
        };
        self.customize(action)
    }
    fn customize(&mut self, action: Action) -> Vec<Effect> {
        let active = if matches!(action, Action::Save) {
            self.signature_owner(None)
        } else {
            None
        };
        let Some(panel) = self.settings_panel.as_mut() else {
            return vec![];
        };
        let before = self.settings.density;
        panel.typing = false;
        match action {
            Action::MakeDefault => {
                panel.focus = DEFAULT_APP;
                if let Some(handle) = self.unread_handle.clone() {
                    panel.default_app.request(handle);
                }
            }
            Action::Focus(index) => {
                panel.focus = index;
                if panel.editing_signature() {
                    return vec![Effect::FocusSignature];
                }
            }
            Action::Clear => {
                if let Some((_, edit)) = &mut panel.signature {
                    *edit = rune::TextEdit::new("");
                    return vec![Effect::FocusSignature];
                }
            }
            Action::Alerts(enabled) => {
                panel.focus = ALERTS;
                panel.mail.notifications = enabled;
                if enabled && panel.original.notifications {
                    crate::notifications::check_permission(true);
                }
            }
            Action::Step(index, delta) => {
                panel.focus = index;
                let (value, min, max) = panel.number(index);
                *value = value.saturating_add_signed(delta).clamp(min, max);
            }
            Action::Select(index, choice) => {
                panel.focus = index;
                match choice {
                    T(v) => self.settings.theme = v,
                    A(v) => self.settings.accent = v,
                    D(v) => self.settings.density = v,
                    I(v) => self.settings.initials = v,
                }
            }
            Action::Reset => {
                if panel.focus >= ALERTS {
                    panel.mail = Settings::default();
                } else {
                    self.settings = Settings {
                        notifications: self.settings.notifications,
                        send_undo_seconds: self.settings.send_undo_seconds,
                        cache_days: self.settings.cache_days,
                        ..Settings::default()
                    };
                }
            }
            Action::Cancel => {
                self.settings = panel.original;
                let viewport = panel.viewport.take();
                let previewed = panel.previewed_density;
                self.settings_panel = None;
                if previewed {
                    if let Some((listing, y)) = viewport
                        && listing == Listing::current(self)
                    {
                        return vec![Effect::RestoreListOffset(y)];
                    }
                    return self.reveal_after_preview();
                }
            }
            Action::Save => {
                let next = Settings {
                    notifications: panel.mail.notifications,
                    send_undo_seconds: panel.mail.send_undo_seconds,
                    cache_days: panel.mail.cache_days,
                    ..self.settings
                };
                let change = panel.signature.as_ref().and_then(|(owner, edit)| {
                    let original = self.signatures.get(owner).map_or("", String::as_str);
                    (original != edit.text).then_some(crate::settings::SignatureChange {
                        owner,
                        original,
                        text: &edit.text,
                    })
                });
                if change
                    .as_ref()
                    .is_some_and(|c| Some(c.owner) != active.as_deref() || c.text.contains('\0'))
                {
                    panel.error = true;
                    return vec![];
                }
                if let Some(path) = &self.settings_path {
                    match next.save_changes(path, panel.original, change) {
                        Ok(loaded) => {
                            self.settings_error = loaded.diagnostic;
                            self.signatures = loaded.signatures;
                        }
                        Err(()) => {
                            panel.error = true;
                            return vec![];
                        }
                    }
                } else if let Some(change) = change {
                    let owner = change.owner.to_owned();
                    let text = change.text.to_owned();
                    if text.trim().is_empty() {
                        self.signatures.remove(&owner);
                    } else {
                        self.signatures.insert(owner, text);
                    }
                }
                if next.send_undo_seconds != panel.original.send_undo_seconds {
                    for core in self.core.iter().chain(
                        self.unified
                            .sessions
                            .values()
                            .filter_map(|session| session.core.as_ref()),
                    ) {
                        core.set_send_delay(next.send_delay());
                    }
                }
                if next.notifications && !panel.original.notifications {
                    crate::notifications::check_permission(true);
                }
                let previewed = panel.previewed_density;
                self.settings = next;
                self.settings_panel = None;
                if previewed {
                    return self.reveal_after_preview();
                }
            }
        }
        if before != self.settings.density {
            if let Some(panel) = self.settings_panel.as_mut() {
                panel.previewed_density = true;
            }
            return self.reveal_after_preview();
        }
        vec![]
    }

    fn reveal_after_preview(&self) -> Vec<Effect> {
        self.listing_selected()
            .map(|id| vec![Effect::ScrollList(id.into())])
            .unwrap_or_default()
    }
}

fn button(label: &'static str, color: Color, fill: Color, action: Action) -> El {
    row()
        .key(format!("appearance-{label}"))
        .label(label)
        .role("button")
        .center()
        .h(32.)
        .px(10.)
        .radius(8.)
        .fill(fill)
        .hover(color.alpha(0.08))
        .child(text(label).font(TextStyle::new(13., 600.)).color(color))
        .on_press(move |s: &mut State, tx: &mut rune::Tx| {
            let fx = s.customize(action);
            keys::apply(s, fx, tx);
        })
}

fn mail_options(panel: &Panel, t: &tok::Theme, accent: Color) -> El {
    let mut rows = col().key("mail-options").w_full().min_h(290.).gap(12.);
    for (index, label, hint) in [
        (
            ALERTS,
            "New mail notifications",
            "Show unread Inbox counts while inactive. Choose On and save to check macOS permission.",
        ),
        (
            UNDO,
            "Undo send",
            "Type a delay of 0–300 seconds for new messages. Choose 0 to send immediately.",
        ),
        (
            CACHE,
            "Sync history",
            "Choose 1–3650 days for the next initial or full sync after restart. Existing mail stays on disk.",
        ),
        (
            DEFAULT_APP,
            "Default email app",
            match panel.default_app {
                DefaultApp::Unavailable => {
                    "Open the installed rune-mail.app to change this macOS setting."
                }
                DefaultApp::Current => "macOS opens email links in rune-mail.",
                DefaultApp::Pending => "Waiting for macOS…",
                DefaultApp::Failed => {
                    "macOS didn’t change the default email app. You can try again."
                }
                DefaultApp::Available => {
                    "Click or press Space to change where macOS opens email links. Takes effect immediately."
                }
            },
        ),
    ] {
        let focused = panel.focus == index;
        let mut controls = row().center_y().gap(4.).padding(3.).radius(10.).fill(t.bg);
        if focused {
            controls = controls.border(1.5, accent);
        }
        if index == DEFAULT_APP {
            controls = match panel.default_app {
                DefaultApp::Available | DefaultApp::Failed => controls.child(
                    button("Make default", t.bg, accent, Action::MakeDefault).key("make-default"),
                ),
                DefaultApp::Current => {
                    controls.child(text("Default").px(8.).font(type_::LABEL).color(accent))
                }
                _ => rune::el(),
            };
        } else if index == ALERTS {
            controls = controls.role("radiogroup").label(label);
            for (name, enabled) in [("Off", false), ("On", true)] {
                let active = panel.mail.notifications == enabled;
                controls = controls.child(
                    button(
                        name,
                        if active { accent } else { t.text_secondary },
                        if active { t.card } else { t.bg },
                        Action::Alerts(enabled),
                    )
                    .role("radio")
                    .checked(active),
                );
            }
        } else {
            let (n, unit) = if index == UNDO {
                (panel.mail.send_undo_seconds, "sec")
            } else {
                (panel.mail.cache_days, "days")
            };
            let step = |name, delta| {
                button(name, t.text, t.card, Action::Step(index, delta))
                    .key(format!("settings-{index}-{delta}"))
                    .label(format!(
                        "{} {label}",
                        if delta < 0 { "Decrease" } else { "Increase" }
                    ))
            };
            controls = controls
                .child(step("−", -1))
                .child(
                    row()
                        .w(84.)
                        .h(32.)
                        .center()
                        .role("button")
                        .label(format!("{label}, {n} {unit}"))
                        .key(format!("settings-value-{index}"))
                        .child(
                            text(format!("{n} {unit}"))
                                .font(TextStyle::new(14., 600.))
                                .color(if focused { accent } else { t.text }),
                        )
                        .on_press(move |s: &mut State, _: &mut rune::Tx| {
                            s.customize(Action::Focus(index));
                        }),
                )
                .child(step("+", 1));
        }
        rows = rows.child(
            col()
                .w_full()
                .gap(5.)
                .child(
                    row()
                        .w_full()
                        .center_y()
                        .child(
                            text(label)
                                .font(TextStyle::new(14., 600.))
                                .color(if focused { accent } else { t.text }),
                        )
                        .child(rune::el().grow(1.))
                        .child(controls),
                )
                .child(text(hint).wrap().font(type_::LABEL).color(t.text_secondary)),
        );
    }
    rows
}

pub(crate) fn overlay(
    s: &State,
    panel: &Panel,
    t: &tok::Theme,
    dark: bool,
    width: f32,
    top: f32,
    height: f32,
) -> El {
    let accent = s.settings.accent.color(dark);
    let mut dialog = col()
        .key("appearance")
        .role("dialog")
        .label("Settings")
        .modal_tx(false, |s: &mut State, tx: &mut rune::Tx| {
            let fx = s.customize(Action::Cancel);
            keys::apply(s, fx, tx);
        })
        .w(width.min(484.))
        .max_h(height)
        .scroll(rune::ScrollSpec::default())
        .padding(20.)
        .gap(12.)
        .fill(t.card)
        .radius(18.)
        .border(1., t.card_border)
        .child(
            text("Settings")
                .font(TextStyle::new(21., 700.))
                .color(t.text),
        );
    let signature = panel.focus == SIGNATURE;
    let mail = (ALERTS..SIGNATURE).contains(&panel.focus);
    let mut tabs = row().w_full().gap(4.).padding(4.).radius(11.).fill(t.bg);
    for (label, index, active) in [
        ("Appearance", 0, !mail && !signature),
        ("Mail", ALERTS, mail),
        ("Signature", SIGNATURE, signature),
    ] {
        tabs = tabs.child(
            button(
                label,
                if active { accent } else { t.text_secondary },
                if active { t.card } else { t.bg },
                Action::Focus(index),
            )
            .role("tab")
            .checked(active)
            .grow(1.),
        );
    }
    dialog = dialog.child(tabs.role("tablist").label("Settings sections"));
    if signature {
        if let Some((owner, edit)) = &panel.signature {
            dialog = dialog
                .child(
                    text(owner.clone())
                        .key("signature-owner")
                        .font(type_::BODY)
                        .color(t.text)
                        .truncate(),
                )
                .child(
                    text("Added to new mail, replies and forwards. Leave blank for no signature.")
                        .font(type_::LABEL)
                        .color(t.text_secondary)
                        .wrap(),
                )
                .child(
                    col()
                        .key("signature-scroll")
                        .w_full()
                        .h(146.)
                        .padding(8.)
                        .radius(8.)
                        .fill(t.bg)
                        .scroll(rune::ScrollSpec::default())
                        .child(
                            rune::text_input(edit, type_::BODY)
                                .key("signature-input")
                                .label("Signature")
                                .w_full()
                                .return_inserts_newline(true)
                                .on_edit_opt(|s: &mut State| {
                                    Some(&mut s.settings_panel.as_mut()?.signature.as_mut()?.1)
                                }),
                        ),
                );
        } else {
            dialog = dialog.child(
                text("Select an individual mailbox with a known address to edit its signature.")
                    .key("signature-unavailable")
                    .font(type_::BODY)
                    .color(t.text)
                    .wrap(),
            );
        }
    } else if mail {
        dialog = dialog.child(mail_options(panel, t, accent));
    } else {
        for (i, (label, choices)) in GROUPS.iter().enumerate() {
            let mut options = row()
                .role("radiogroup")
                .label(*label)
                .w_full()
                .gap(4.)
                .padding(4.)
                .radius(11.)
                .fill(t.bg);
            for &choice in *choices {
                let selected = choice.selected(s.settings);
                let ink = if selected { accent } else { t.text_secondary };
                let mut item = button(
                    choice.title(),
                    ink,
                    if selected { t.card } else { t.bg },
                    Action::Select(i, choice),
                )
                .role("radio")
                .checked(selected)
                .grow(1.);
                if let A(a) = choice {
                    item = item
                        .gap(6.)
                        .child(rune::el().size(10., 10.).radius(5.).fill(a.color(dark)));
                }
                if selected {
                    item = item.border(
                        if panel.focus == i { 1.5 } else { 1. },
                        if panel.focus == i {
                            accent
                        } else {
                            t.separator
                        },
                    );
                }
                options = options.child(item);
            }
            dialog = dialog.child(
                col()
                    .key(format!("settings-group-{i}"))
                    .w_full()
                    .gap(6.)
                    .child(
                        text(*label)
                            .font(TextStyle::new(13., 600.))
                            .color(if panel.focus == i { accent } else { t.text }),
                    )
                    .child(options),
            );
        }
    }
    dialog = dialog
        .child(
            text(if panel.error {
                "Couldn’t save. Check settings.toml and folder permissions."
            } else if panel.editing_signature() {
                "↵  New line     Tab  Next tab     Esc  Cancel     ⌘↵  Apply"
            } else {
                "[ ]  Tabs     s  Signature     ↑ ↓  Move     ← →  Change     Esc  Cancel     ↵  Apply"
            })
            .key("appearance-hint")
            .color(if panel.error {
                accent
            } else {
                t.text_secondary
            })
            .font(type_::LABEL)
            .wrap(),
        )
        .child(
            row()
                .w_full()
                .gap(8.)
                .children((!signature).then(||button("Reset tab", t.text_secondary, t.card, Action::Reset)))
                .children(panel.editing_signature().then(||button("Clear", t.text_secondary, t.card, Action::Clear)))
                .child(rune::el().grow(1.))
                .child(button("Cancel", t.text, t.control_off, Action::Cancel))
                .child(button(
                    if s.settings_path.is_some() {
                        "Save"
                    } else {
                        "Apply for session"
                    },
                    t.bg,
                    accent,
                    Action::Save,
                )),
        );
    rune::el()
        .pin(Some(0.), Some(0.), Some(0.), Some(0.))
        .pt(top)
        .center()
        .fill(Color::BLACK.alpha(0.28))
        .child(dialog)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Keys, Sync};

    #[test]
    fn unavailable_signature_does_not_reset_mail() {
        let mut s = State::new(None, None, Sync::Local, Keys::defaults());
        s.settings.cache_days = 117;
        s.open_settings();
        s.settings_key(Key::char('s'), false);
        s.settings_key(Key::char('r'), false);
        let panel = s.settings_panel.as_ref().unwrap();
        assert_eq!(panel.focus, SIGNATURE);
        assert!(panel.signature.is_none());
        assert_eq!(panel.mail.cache_days, 117);
    }

    #[test]
    fn density_cancel_restores_only_the_original_listing_position() {
        let mut s = State::new(None, None, Sync::Local, Keys::defaults());
        s.selected = Some("initial".into());
        let preview = |s: &mut State| {
            assert_eq!(s.open_settings(), vec![Effect::CaptureListOffset]);
            s.remember_list_offset(128.5);
            s.customize(Action::Select(2, D(Density::Compact)));
        };

        preview(&mut s);
        s.customize(Action::Select(2, D(Density::Comfortable)));
        assert_eq!(
            s.customize(Action::Cancel),
            vec![Effect::RestoreListOffset(128.5)]
        );

        preview(&mut s);
        s.selected = Some("next".into());
        assert_eq!(
            s.customize(Action::Cancel),
            vec![Effect::ScrollList("next".into())]
        );

        preview(&mut s);
        s.total += 1;
        assert_eq!(
            s.customize(Action::Cancel),
            vec![Effect::ScrollList("next".into())]
        );

        preview(&mut s);
        s.listing_epoch += 1;
        assert_eq!(
            s.customize(Action::Cancel),
            vec![Effect::ScrollList("next".into())]
        );
    }
}
