use keymap::{Action, Mode, Preset};
use rune::TextEdit;

use crate::compose::Field;
use crate::reduce::{Effect, fuzzy_score};
use crate::state::{MailboxView, State};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Palette,
    Labels,
    Accounts,
    SendFrom,
    DraftAccount,
    CommandLine,
}

#[derive(Clone, PartialEq, Eq)]
pub enum Target {
    View(MailboxView),
    Action(Action),
    RemoveFile(usize),
    Preset(Preset),
    SignIn,
    Accounts,
    AddAccount,
    SwitchAccount(String),
    AllAccounts,
    ComposeFrom(String),
    DraftsFor(String),
    SignOut,
}

pub struct Row {
    pub title: String,
    pub detail: String,
    pub target: Target,
    score: usize,
}

pub const MAX_ROWS: usize = 8;

pub struct Palette {
    pub source: Source,
    pub edit: TextEdit,
    pub labels: Vec<MailboxView>,
    pub(crate) mailto: Option<mail_core::Draft>,
    previous_mode: Mode,
    previous_field: Option<Field>,
}

const VIEWS: &[MailboxView] = &[
    MailboxView::Inbox,
    MailboxView::Snoozed,
    MailboxView::Starred,
    MailboxView::Sent,
    MailboxView::AllMail,
    MailboxView::Spam,
    MailboxView::Trash,
];

const MAIL_COMMANDS: &[(&str, Action)] = &[
    ("Compose", Action::Compose),
    ("Search", Action::Search),
    ("Help", Action::Help),
    ("Archive thread", Action::Archive),
    ("Trash thread", Action::Trash),
    ("Mark as spam", Action::Spam),
    ("Toggle star", Action::Star),
    ("Mark as read", Action::MarkRead),
    ("Mark as unread", Action::MarkUnread),
    ("Add label", Action::Label),
    ("Move to label", Action::Move),
    ("Undo", Action::Undo),
];

const EDITOR_COMMANDS: &[(&str, Action)] = &[
    ("Save draft", Action::SaveDraft),
    ("Send draft", Action::Send),
    ("Discard draft", Action::Discard),
    ("Close composer", Action::CloseComposer),
    ("Attach files", Action::AttachFiles),
];

impl State {
    pub(crate) fn navigation_labels(&self) -> Vec<MailboxView> {
        self.db
            .as_ref()
            .and_then(|db| db.labels().ok())
            .unwrap_or_default()
            .into_iter()
            .filter(|label| {
                !matches!(
                    label.id.as_str(),
                    "INBOX" | "STARRED" | "SENT" | "SPAM" | "TRASH" | "DRAFT"
                )
            })
            .map(|label| MailboxView::Label {
                id: label.id,
                name: label.name,
            })
            .collect()
    }

    pub(crate) fn open_accounts(&mut self) -> Vec<Effect> {
        if !self.account.can_choose() || !self.writing.can_change_account() {
            return vec![];
        }
        self.open_palette(Source::Accounts)
    }

    pub(crate) fn open_palette(&mut self, source: Source) -> Vec<Effect> {
        if self.palette.is_some()
            || self.picker.is_some()
            || self.search.prompt.is_some()
            || self.writing.decision.is_some()
            || (source == Source::Labels && self.writing.editor.is_some())
        {
            return vec![];
        }
        let previous_field = self
            .writing
            .editor
            .as_ref()
            .and_then(|editor| editor.focused);
        self.palette = Some(Palette {
            source,
            edit: TextEdit::new(""),
            labels: if matches!(source, Source::Palette | Source::Labels)
                && self.writing.editor.is_none()
            {
                self.navigation_labels()
            } else {
                vec![]
            },
            mailto: None,
            previous_mode: self.mode,
            previous_field,
        });
        self.completion_choice = None;
        self.mode = Mode::Command;
        self.engine.reset();
        self.dirty = true;
        vec![Effect::FocusPalette]
    }

    pub fn close_palette(&mut self) -> Vec<Effect> {
        let Some(palette) = self.palette.take() else {
            return vec![];
        };
        self.completion_choice = None;
        self.mode = if palette.previous_mode == Mode::Visual && self.visual.is_none() {
            Mode::Normal
        } else {
            palette.previous_mode
        };
        self.engine.reset();
        self.dirty = true;
        if let Some(field) = palette.previous_field {
            vec![Effect::FocusComposer(field)]
        } else {
            vec![Effect::Blur]
        }
    }

    fn completion_input(&self) -> (&str, Source) {
        self.palette
            .as_ref()
            .map_or((&self.cmdline.text, Source::CommandLine), |palette| {
                (&palette.edit.text, palette.source)
            })
    }

    pub fn completion_rows(&self) -> Vec<Row> {
        let (input, source) = self.completion_input();
        let needle = input.trim().to_lowercase();
        let mut rows = Vec::new();
        let mut add = |title: &str, detail: &str, aliases: &[&str], target| {
            let score = std::iter::once(title)
                .chain(aliases.iter().copied())
                .filter_map(|text| {
                    let text = text.to_lowercase();
                    if needle == text {
                        Some(0)
                    } else {
                        fuzzy_score(&text, &needle).map(|score| score + 1)
                    }
                })
                .min();
            if let Some(score) = score {
                rows.push(Row {
                    title: title.into(),
                    detail: detail.into(),
                    target,
                    score,
                });
            }
        };
        if matches!(source, Source::SendFrom | Source::DraftAccount) {
            for (owner, _) in self.mailbox_sources() {
                let Some(owner) = owner else { continue };
                if source == Source::SendFrom && self.mailbox_core(Some(owner)).is_none() {
                    continue;
                }
                let target = if source == Source::SendFrom {
                    Target::ComposeFrom(owner.into())
                } else {
                    Target::DraftsFor(owner.into())
                };
                add(owner, "", &[], target);
            }
            rows.sort_by_key(|row| row.score);
            return rows;
        }
        if source == Source::Accounts {
            if !self.unified.enabled && self.account.mailboxes.len() > 1 {
                add(
                    "All accounts",
                    "Mailbox",
                    &["Unified inbox"],
                    Target::AllAccounts,
                );
            }
            for entry in &self.account.mailboxes {
                let current = self.account.owner() == Some(&entry.owner);
                let detail = match (current, self.account.phase) {
                    (true, crate::account::Phase::Connected) if self.unified.enabled => {
                        "View only this account"
                    }
                    (true, crate::account::Phase::Connected) => continue,
                    (true, _) => "Reconnect",
                    _ => "Switch account",
                };
                add(
                    &entry.owner,
                    detail,
                    &[],
                    Target::SwitchAccount(entry.owner.clone()),
                );
            }
            add(
                "Add Gmail account",
                "Account",
                &["Add account"],
                Target::AddAccount,
            );
            rows.sort_by_key(|row| row.score);
            return rows;
        }
        let open = self.writing.editor.is_none() && self.writing.decision.is_none();
        if open {
            for view in VIEWS {
                if source != Source::Labels || *view != MailboxView::AllMail {
                    add(
                        view.title(),
                        "View",
                        &[&format!("Go to {}", view.title())],
                        Target::View(view.clone()),
                    );
                }
            }
            add(
                "Drafts",
                "View",
                &["Go to Drafts"],
                Target::Action(Action::GoDrafts),
            );
            let labels = self
                .palette
                .as_ref()
                .map_or_else(|| self.command_labels.as_slice(), |p| p.labels.as_slice());
            for view in labels {
                if let MailboxView::Label { id, name } = view {
                    add(name, id, &[id], Target::View(view.clone()));
                }
            }
        }
        if source != Source::Labels {
            if open {
                if source == Source::Palette && !self.writing.drafts {
                    if self.search.results.is_none()
                        && matches!(self.mailbox, MailboxView::Inbox | MailboxView::Snoozed)
                    {
                        add(
                            if self.mailbox == MailboxView::Inbox {
                                "Snooze"
                            } else {
                                "Unsnooze"
                            },
                            "Command",
                            &[],
                            Target::Action(Action::Snooze),
                        );
                    }
                    add(
                        "Saved searches",
                        "Command",
                        &[],
                        Target::Action(Action::SavedSearches),
                    );
                    if self.search.results.is_some() {
                        add(
                            "Save search",
                            "Command",
                            &[],
                            Target::Action(Action::SaveSearch),
                        );
                    }
                }
                for &(title, action) in MAIL_COMMANDS {
                    if !self.writing.drafts
                        || matches!(action, Action::Compose | Action::Help | Action::Undo)
                    {
                        add(title, "Command", &[], Target::Action(action));
                    }
                }
            } else if self.writing.decision.is_none() {
                for &(title, action) in EDITOR_COMMANDS {
                    add(title, "Command", &[], Target::Action(action));
                }
                if let Some(editor) = &self.writing.editor
                    && !editor.held
                    && editor.loading_files.is_none()
                {
                    for (i, file) in editor.draft.attachments.iter().enumerate() {
                        add(
                            &format!("Remove file {} · {}", i + 1, file.name()),
                            &format!("{} bytes", file.bytes().len()),
                            &[],
                            Target::RemoveFile(i),
                        );
                    }
                }
            }
            if open {
                if self.account.can_choose() && self.writing.can_change_account() {
                    add(
                        "Accounts",
                        "Account",
                        &["Switch account", "Add account"],
                        Target::Accounts,
                    );
                }
                if matches!(self.account.phase, crate::account::Phase::Expired) {
                    add("Reconnect Gmail", "Account", &["Sign in"], Target::SignIn);
                }
                if matches!(
                    self.account.phase,
                    crate::account::Phase::Connected | crate::account::Phase::Expired
                ) {
                    add("Sign out", "Account", &[], Target::SignOut);
                }
                for (preset, title, command) in [
                    (Preset::Vim, "Switch to Vim", "set keymap=vim"),
                    (Preset::Gmail, "Switch to Gmail", "set keymap=gmail"),
                ] {
                    let name = if source == Source::CommandLine {
                        command
                    } else {
                        title
                    };
                    add(
                        name,
                        "Session preset",
                        &[command, title],
                        Target::Preset(preset),
                    );
                }
            }
        }
        rows.sort_by_key(|row| row.score);
        rows
    }

    pub fn completion_selected(&self) -> Option<usize> {
        let (input, _) = self.completion_input();
        self.completion_choice
            .as_ref()
            .filter(|(text, _)| text == input)
            .map(|(_, index)| *index)
    }

    pub(crate) fn step_completion(&mut self, reverse: bool) {
        let count = self.completion_rows().len();
        if count == 0 {
            return;
        }
        let index = match self.completion_selected() {
            None if reverse => count - 1,
            None => 0,
            Some(i) if reverse => (i + count - 1) % count,
            Some(i) => (i + 1) % count,
        };
        self.completion_choice = Some((self.completion_input().0.to_owned(), index));
        self.dirty = true;
    }

    pub(crate) fn completion_target(&self) -> Option<Target> {
        let rows = self.completion_rows();
        if let Some(index) = self.completion_selected() {
            return rows.into_iter().nth(index).map(|row| row.target);
        }
        let (input, source) = self.completion_input();
        if input.trim().is_empty() {
            return (matches!(
                source,
                Source::Accounts | Source::SendFrom | Source::DraftAccount
            ) && rows.len() == 1)
                .then(|| rows[0].target.clone());
        }
        let first = rows.first()?;
        if rows.get(1).is_some_and(|row| row.score == first.score) {
            return None;
        }
        match &first.target {
            Target::View(_) | Target::Action(Action::GoDrafts) => Some(first.target.clone()),
            Target::Preset(_) if source == Source::Palette && first.score == 0 => {
                Some(first.target.clone())
            }
            Target::AddAccount | Target::SwitchAccount(_) | Target::AllAccounts
                if source == Source::Accounts =>
            {
                Some(first.target.clone())
            }
            Target::ComposeFrom(_) | Target::DraftsFor(_) => Some(first.target.clone()),
            Target::Accounts | Target::SignIn | Target::SignOut
                if source == Source::Palette && first.score == 0 =>
            {
                Some(first.target.clone())
            }
            Target::Action(action)
                if source == Source::Palette
                    && first.score == 0
                    && !crate::reduce::is_destructive(*action) =>
            {
                Some(first.target.clone())
            }
            _ => None,
        }
    }

    pub fn choose_completion_target(&mut self, target: Target) -> Vec<Effect> {
        if self.mode != Mode::Command {
            return vec![];
        }
        if !self
            .completion_rows()
            .iter()
            .any(|row| row.target == target)
        {
            return vec![];
        }
        let mailto = self.palette.as_mut().and_then(|p| p.mailto.take());
        let mut effects = if self.palette.is_some() {
            self.close_palette()
        } else {
            self.leave_command()
        };
        if let (Target::ComposeFrom(owner), Some(draft)) = (&target, mailto) {
            if self.set_writing_owner(Some(owner.clone())) {
                effects.extend(self.begin_mailto(draft));
            }
        } else {
            effects.extend(self.run_completion(target));
        }
        effects
    }

    pub(crate) fn run_completion(&mut self, target: Target) -> Vec<Effect> {
        match target {
            Target::View(view) => self.show_mailbox(view),
            Target::Action(action) => self.apply_action(action, 1, false),
            Target::RemoveFile(index) => {
                self.remove_file(index);
                vec![]
            }
            Target::SignIn => self.begin_sign_in(),
            Target::Accounts => self.open_accounts(),
            Target::AddAccount => self.add_account(),
            Target::AllAccounts => self.show_all_accounts(),
            Target::ComposeFrom(owner) => self.compose_from(owner),
            Target::DraftsFor(owner) => self.drafts_for(owner),
            Target::SwitchAccount(email) => self.switch_account(&email),
            Target::SignOut => self.request_sign_out(),
            Target::Preset(preset) => {
                self.set_keymap(preset);
                vec![]
            }
        }
    }

    pub(crate) fn direct_view(&mut self, name: &str) -> Vec<Effect> {
        if self.writing.editor.is_some() || self.writing.decision.is_some() {
            return vec![];
        }
        if name.eq_ignore_ascii_case("drafts") || name.eq_ignore_ascii_case("draft") {
            return self.show_drafts();
        }
        if let Some(view) = VIEWS
            .iter()
            .find(|view| view.title().eq_ignore_ascii_case(name))
        {
            return self.show_mailbox(view.clone());
        }
        let labels = self.navigation_labels();
        let mut matching = labels
            .iter()
            .filter(|view| view.title().eq_ignore_ascii_case(name));
        let by_name = matching.next().filter(|_| matching.next().is_none());
        let exact = labels
            .iter()
            .find(|view| matches!(view, MailboxView::Label { id, .. } if id == name))
            .or(by_name);
        if let Some(view) = exact {
            return self.show_mailbox(view.clone());
        }
        self.notice = Some("Choose a mailbox or label from the suggestions".into());
        vec![]
    }
}
