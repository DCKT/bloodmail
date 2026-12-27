//! Saved query text belongs to a mailbox scope, never to a particular result set.
use std::{
    collections::HashSet,
    fs::OpenOptions,
    io::{ErrorKind, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use keymap::{Action, Code, Key, Mode};
use rune::{
    Color, El, TextEdit, Tx, col, el, row, text, text_input,
    tok::{Theme, type_},
};
use sha2::{Digest, Sha256};

use crate::{keys, reduce::Effect, state::State};

type Items = Vec<(String, String)>;
type Result<T> = std::result::Result<T, &'static str>;
const READ_ERROR: &str = "Could not read saved searches. Check the local file.";
const WRITE_ERROR: &str = "Could not write saved searches.";
const LIMIT: u64 = 512 * 1024;

fn location(mut sources: Vec<(String, PathBuf)>, unified: bool) -> Option<PathBuf> {
    // All accounts can have a different primary mailbox on the next launch.
    sources.sort();
    let mut path = sources.first()?.1.as_os_str().to_owned();
    path.push(".saved-searches");
    if unified || !sources[0].0.is_empty() {
        let mut digest = Sha256::new();
        digest.update([unified as u8]);
        for (owner, _) in sources {
            digest.update((owner.len() as u64).to_le_bytes());
            digest.update(owner.as_bytes());
        }
        path.push("-");
        for byte in digest.finalize() {
            path.push(format!("{byte:02x}"));
        }
    }
    path.push(".json");
    Some(path.into())
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.trim() == name
        && name.chars().count() <= 80
        && !name.chars().any(char::is_control)
}

fn read(path: &Path) -> Result<Items> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(vec![]),
        Err(_) => return Err(READ_ERROR),
    };
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return Err(READ_ERROR);
    }
    let mut bytes = Vec::new();
    file.take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| READ_ERROR)?;
    if bytes.len() as u64 > LIMIT {
        return Err(READ_ERROR);
    }
    let entries: Items = serde_json::from_slice(&bytes).map_err(|_| READ_ERROR)?;
    let mut names = HashSet::new();
    if entries.iter().any(|(name, query)| {
        !valid_name(name) || query.trim().is_empty() || !names.insert(name.to_lowercase())
    }) {
        return Err(READ_ERROR);
    }
    Ok(entries)
}

fn replace(path: &Path, original: &Items, next: &Items) -> Result<()> {
    let bytes = serde_json::to_vec(next).map_err(|_| WRITE_ERROR)?;
    if bytes.len() as u64 > LIMIT {
        return Err("Saved searches are full. Remove a search first.");
    }
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().ok_or(WRITE_ERROR)?)
        .map_err(|_| WRITE_ERROR)?;
    tmp.write_all(&bytes).map_err(|_| WRITE_ERROR)?;
    tmp.as_file().sync_all().map_err(|_| WRITE_ERROR)?;
    if read(path)? != *original {
        return Err("Saved searches changed. Close and reopen this dialog.");
    }
    tmp.persist(path).map_err(|_| WRITE_ERROR)?;
    Ok(())
}

pub(crate) struct Dialog {
    path: PathBuf,
    items: Items,
    selected: usize,
    naming: Option<(TextEdit, String)>,
    confirming: bool,
    error: Option<&'static str>,
    unified: bool,
}

#[derive(Clone, Copy)]
enum Command {
    Cancel,
    Confirm,
    Move(isize),
    Run(usize),
    Delete(usize),
}

impl Dialog {
    fn save(&self, name: &str, query: &str) -> Result<()> {
        let name = name.trim();
        if !valid_name(name) {
            return Err("Enter a name of 1–80 characters.");
        }
        if self
            .items
            .iter()
            .any(|(n, _)| n.to_lowercase() == name.to_lowercase())
        {
            return Err("This name already exists. Choose a different name.");
        }
        let mut items = self.items.clone();
        items.push((name.into(), query.into()));
        items.sort_by_cached_key(|(name, _)| name.to_lowercase());
        replace(&self.path, &self.items, &items)
    }

    fn delete(&mut self) -> Result<()> {
        let mut items = self.items.clone();
        items.remove(self.selected);
        replace(&self.path, &self.items, &items)?;
        self.items = items;
        self.selected = self.selected.min(self.items.len().saturating_sub(1));
        self.confirming = false;
        Ok(())
    }
}

impl State {
    fn saved_location(&self) -> Option<PathBuf> {
        let sources = if self.unified.enabled {
            self.mailbox_sources()
                .into_iter()
                .map(|(owner, _)| {
                    Some((
                        owner?.to_ascii_lowercase(),
                        self.mailbox_path(owner)?.clone(),
                    ))
                })
                .collect::<Option<Vec<_>>>()?
        } else {
            let owner = match self.account.owner() {
                Some(owner) => owner.to_owned(),
                None => self.db.as_ref()?.account().ok()?.unwrap_or_default(),
            };
            vec![(owner.to_ascii_lowercase(), self.db_path.clone()?)]
        };
        location(sources, self.unified.enabled)
    }

    pub(crate) fn open_saved_searches(&mut self, save: bool) -> Vec<Effect> {
        if !self.mailbox_idle() {
            return vec![];
        }
        let naming = if save {
            let Some(results) = self.search.results.as_ref() else {
                self.notice = Some("Run a search first".into());
                return vec![];
            };
            Some((TextEdit::new(""), results.query.clone()))
        } else {
            None
        };
        let Some(path) = self.saved_location() else {
            self.notice = Some("Saved searches unavailable for this mailbox".into());
            return vec![];
        };
        let (items, error) = match read(&path) {
            Ok(items) => (items, None),
            Err(error) => (vec![], Some(error)),
        };
        self.engine.reset();
        self.search.saved = Some(Dialog {
            path,
            items,
            selected: 0,
            naming: if error.is_none() { naming } else { None },
            confirming: false,
            error,
            unified: self.unified.enabled,
        });
        self.dirty = true;
        if save && error.is_none() {
            vec![Effect::FocusSavedName]
        } else {
            vec![Effect::Blur]
        }
    }

    pub(crate) fn saved_search_key(&mut self, key: Key, repeat: bool) -> (bool, Vec<Effect>) {
        let Some(d) = self.search.saved.as_ref() else {
            return (false, vec![]);
        };
        if !key.mods().is_none() {
            return (false, vec![]);
        }
        let action = match key.code() {
            Code::Esc if !repeat => Command::Cancel,
            Code::Enter if !repeat && d.naming.is_none() && !d.confirming => {
                Command::Run(d.selected)
            }
            Code::Enter if !repeat => Command::Confirm,
            Code::Enter | Code::Esc => return (true, vec![]),
            _ if d.naming.is_some() => return (false, vec![]),
            _ if d.confirming => return (true, vec![]),
            Code::Char('j') | Code::Down | Code::Tab => Command::Move(1),
            Code::Char('k') | Code::Up => Command::Move(-1),
            Code::Delete | Code::Backspace if !repeat => Command::Delete(d.selected),
            _ => return (true, vec![]),
        };
        (true, self.saved_command(action))
    }

    fn saved_command(&mut self, action: Command) -> Vec<Effect> {
        let Some(mut d) = self.search.saved.take() else {
            return vec![];
        };
        self.dirty = true;
        if self.account.blocks_mail() || self.saved_location().as_ref() != Some(&d.path) {
            return vec![Effect::Blur];
        }
        let browsing = d.naming.is_none() && !d.confirming;
        match action {
            Command::Cancel if d.confirming => {
                d.confirming = false;
                d.error = None;
            }
            Command::Cancel => return vec![Effect::Blur],
            Command::Move(delta) if browsing => {
                d.selected = d
                    .selected
                    .saturating_add_signed(delta)
                    .min(d.items.len().saturating_sub(1))
            }
            Command::Delete(i) if browsing && i < d.items.len() => {
                d.selected = i;
                d.confirming = true;
            }
            Command::Run(i) if browsing && i < d.items.len() => {
                return self.submit_search(&d.items[i].1);
            }
            Command::Confirm if d.confirming => d.error = d.delete().err(),
            Command::Confirm => {
                if let Some((name, query)) = &d.naming {
                    match d.save(&name.text, query) {
                        Ok(()) => {
                            self.notice = Some("Search saved".into());
                            return vec![Effect::Blur];
                        }
                        Err(error) => d.error = Some(error),
                    }
                }
            }
            _ => {}
        }
        let refocus = d.error.is_some() && d.naming.is_some();
        self.search.saved = Some(d);
        if refocus {
            vec![Effect::FocusSavedName]
        } else {
            vec![]
        }
    }
}

fn open_button(s: &State, t: &Theme, save: bool) -> El {
    let (key, title, action) = if save {
        ("save-search", "Save search", Action::SaveSearch)
    } else {
        ("saved-searches", "Saved searches", Action::SavedSearches)
    };
    let hint = crate::help::bound(s.engine.keymap(), Mode::Normal, s.ctx(), action)
        .map_or_else(|| title.into(), |binding| format!("{title} · {binding}"));
    row()
        .key(key)
        .label(title)
        .role("button")
        .help(hint)
        .center()
        .px(7.)
        .py(5.)
        .radius(7.)
        .fill(t.bg)
        .hover(t.hover)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            let fx = s.open_saved_searches(save);
            keys::apply(s, fx, tx);
        })
}

pub(crate) fn bookmark(s: &State, t: &Theme) -> El {
    static BOOKMARK: rune::Icon = rune::Icon {
        name: "saved-searches",
        view: 24.,
        body: r#"<path d="M6 4Q6 3 7 3H17Q18 3 18 4V21L12 17L6 21Z" stroke="currentColor" fill="none" stroke-width="1.8" stroke-linejoin="round"/>"#,
    };
    open_button(s, t, false).child(rune::icon(&BOOKMARK, 16.).color(t.text))
}

pub(crate) fn save_button(s: &State, t: &Theme) -> El {
    open_button(s, t, true).child(text("Save").font(type_::LABEL).color(t.text))
}

fn button(key: impl Into<String>, label: &str, t: &Theme, action: Command) -> El {
    row()
        .key(key.into())
        .label(label.to_owned())
        .role("button")
        .px(10.)
        .py(6.)
        .radius(6.)
        .fill(t.control_off)
        .hover(t.hover)
        .child(text(label.to_owned()).font(type_::LABEL).color(t.text))
        .on_press(move |s: &mut State, tx: &mut Tx| {
            let fx = s.saved_command(action);
            keys::apply(s, fx, tx);
        })
}

impl Dialog {
    pub(crate) fn view(&self, t: &Theme, top: f32, height: f32, width: f32) -> El {
        let title = if self.confirming {
            "Delete saved search?"
        } else if self.naming.is_some() {
            "Save search"
        } else {
            "Saved searches"
        };
        let label = |value: String| {
            text(value)
                .font(type_::LABEL)
                .color(t.text_secondary)
                .truncate()
        };
        let mut dialog = col()
            .key("saved-dialog")
            .role("dialog")
            .label(title)
            .modal_tx(false, |s: &mut State, tx: &mut Tx| {
                let fx = s.saved_command(Command::Cancel);
                keys::apply(s, fx, tx);
            })
            .w((width - 24.).clamp(200., 500.))
            .max_h(height)
            .scroll(rune::ScrollSpec::default())
            .gap(8.)
            .padding(16.)
            .radius(12.)
            .fill(t.card)
            .border(1., t.card_border)
            .child(text(title).font(type_::TITLE).color(t.text))
            .child(label(if self.unified {
                "All accounts".into()
            } else {
                "This mailbox".into()
            }));
        let mut controls = row().center_y().gap(8.);
        let mut cancel = "Cancel";
        if let Some((edit, query)) = &self.naming {
            dialog = dialog.child(label(query.clone()).key("saved-query")).child(
                text_input(edit, type_::BODY)
                    .key("saved-name")
                    .label("Name")
                    .single_line()
                    .w_full()
                    .padding(8.)
                    .fill(t.bg)
                    .radius(6.)
                    .on_edit_opt(|s: &mut State| {
                        Some(&mut s.search.saved.as_mut()?.naming.as_mut()?.0)
                    }),
            );
            controls = controls.child(button("saved-save", "Save", t, Command::Confirm));
        } else if self.confirming {
            let (name, query) = &self.items[self.selected];
            dialog = dialog
                .child(
                    text(name.clone())
                        .font(type_::BODY)
                        .color(t.text)
                        .truncate(),
                )
                .child(label(query.clone()));
            controls = controls.child(button("saved-confirm", "Delete", t, Command::Confirm));
        } else {
            cancel = "Close";
            if self.items.is_empty() {
                if self.error.is_none() {
                    dialog = dialog.child(label(
                        "No saved searches. Run a search and choose Save.".into(),
                    ));
                }
            } else {
                dialog = dialog.child(label(
                    "↑ ↓ to select · Enter to run · Delete to remove".into(),
                ));
                let page = (((height - 175.) / 60.) as usize).clamp(1, 8);
                let start = self.selected / page * page;
                for (i, (name, query)) in self.items.iter().enumerate().skip(start).take(page) {
                    let selected = i == self.selected;
                    dialog = dialog.child(
                        row()
                            .w_full()
                            .h(52.)
                            .center_y()
                            .gap(8.)
                            .px(8.)
                            .radius(7.)
                            .fill(if selected { t.control_off } else { t.card })
                            .child(
                                col()
                                    .key(format!("saved-run-{i}"))
                                    .role("button")
                                    .label(name.clone())
                                    .grow(1.)
                                    .min_w(0.)
                                    .gap(3.)
                                    .hover(t.hover)
                                    .child(
                                        text(name.clone())
                                            .key(format!("saved-title-{i}"))
                                            .font(type_::BODY)
                                            .color(t.text)
                                            .truncate(),
                                    )
                                    .child(label(query.clone()).key(format!("saved-query-{i}")))
                                    .on_press(move |s: &mut State, tx: &mut Tx| {
                                        let fx = s.saved_command(Command::Run(i));
                                        keys::apply(s, fx, tx);
                                    }),
                            )
                            .child(button(
                                format!("saved-delete-{i}"),
                                "Delete",
                                t,
                                Command::Delete(i),
                            )),
                    );
                }
                if self.items.len() > page {
                    controls = controls
                        .child(button("saved-up", "↑", t, Command::Move(-1)))
                        .child(button("saved-down", "↓", t, Command::Move(1)));
                }
            }
        }
        if let Some(error) = self.error {
            dialog = dialog.child(
                text(error)
                    .key("saved-error")
                    .font(type_::BODY)
                    .color(t.text)
                    .wrap(),
            );
        }
        controls =
            controls
                .child(el().grow(1.))
                .child(button("saved-cancel", cancel, t, Command::Cancel));
        el().key("saved-scrim")
            .pin(Some(0.), Some(0.), Some(0.), Some(0.))
            .pt(top)
            .center()
            .fill(Color::BLACK.alpha(0.35))
            .child(dialog.child(controls))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Keys, Sync};
    use mail_core::store::Store;
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
    };

    fn fixture() -> (tempfile::TempDir, State) {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("mail.db");
        crate::fixture::generate(&db, 4, 1_750_000_000_000).unwrap();
        let mut s = State::new(
            Some(Store::open_readonly(&db).unwrap()),
            None,
            Sync::Local,
            Keys::defaults(),
        );
        s.db_path = Some(db);
        (dir, s)
    }

    fn name(s: &mut State, value: &str) {
        s.search.saved.as_mut().unwrap().naming.as_mut().unwrap().0 = TextEdit::new(value);
    }

    #[test]
    fn exact_query_persists_privately_and_duplicate_save_never_overwrites() {
        let (_dir, mut s) = fixture();
        let query = r#"subject:"word one"   -label:ignored"#;
        let path = s.saved_location().unwrap();
        s.submit_search(query);
        assert_eq!(s.open_saved_searches(true), [Effect::FocusSavedName]);
        name(&mut s, "  ");
        assert_eq!(s.saved_command(Command::Confirm), [Effect::FocusSavedName]);
        assert!(!path.exists());
        name(&mut s, "  Reading  ");
        s.saved_command(Command::Confirm);
        assert!(s.search.saved.is_none());
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        s.submit_search("other");
        s.open_saved_searches(true);
        name(&mut s, "reading");
        s.saved_command(Command::Confirm);
        assert!(s.search.saved.as_ref().unwrap().error.is_some());
        s.saved_command(Command::Cancel);
        assert_eq!(
            read(&path).unwrap(),
            [("Reading".to_owned(), query.to_owned())]
        );
        s.open_saved_searches(false);
        s.saved_search_key(Key::plain(Code::Delete), false);
        s.saved_search_key(Key::plain(Code::Esc), false);
        assert_eq!(read(&path).unwrap().len(), 1);
        s.saved_search_key(Key::plain(Code::Backspace), false);
        s.saved_search_key(Key::plain(Code::Enter), false);
        assert!(read(&path).unwrap().is_empty());
        assert_eq!(s.search.results.as_ref().unwrap().query, "other");
    }

    #[test]
    fn corrupt_symlinked_and_changed_files_are_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("searches");
        let empty = vec![];
        let next = vec![("First".into(), "subject:test".into())];
        for invalid in ["{", "{}", "[[\"a\",\"\"]]", "[[\"A\",\"b\"],[\"a\",\"c\"]]"] {
            fs::write(&path, invalid).unwrap();
            assert!(read(&path).is_err());
            assert!(replace(&path, &empty, &next).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), invalid);
        }
        let link = dir.path().join("link");
        fs::write(&path, "[]").unwrap();
        symlink(&path, &link).unwrap();
        assert!(read(&link).is_err());
        assert!(replace(&link, &empty, &next).is_err());
        assert!(link.is_symlink());
        assert_eq!(fs::read_to_string(&path).unwrap(), "[]");
        replace(&path, &empty, &next).unwrap();
        assert!(replace(&path, &empty, &empty).is_err());
        assert_eq!(read(&path).unwrap(), next);
    }

    #[test]
    fn mailbox_scope_is_independent_of_primary_and_distinct_from_each_subset() {
        let a = ("one@example.invalid".into(), PathBuf::from("a.db"));
        let b = ("two@example.invalid".into(), PathBuf::from("b.db"));
        let ab = location(vec![a.clone(), b.clone()], true);
        assert_eq!(ab, location(vec![b.clone(), a.clone()], true));
        assert_ne!(ab, location(vec![a.clone()], false));
        assert_ne!(ab, location(vec![a.clone()], true));
        assert_ne!(
            ab,
            location(
                vec![a.clone(), ("third@example.invalid".into(), b.1.clone())],
                true
            )
        );
        assert_ne!(
            location(vec![a.clone()], false),
            location(vec![(b.0, a.1)], false)
        );
    }

    #[test]
    fn only_a_run_action_from_the_list_can_submit_a_query() {
        let (_dir, mut s) = fixture();
        let path = s.saved_location().unwrap();
        replace(
            &path,
            &vec![],
            &vec![
                ("First".into(), "first".into()),
                ("Second".into(), "second".into()),
            ],
        )
        .unwrap();
        s.open_saved_searches(false);
        s.saved_command(Command::Delete(0));
        s.saved_command(Command::Run(0));
        assert!(s.search.results.is_none());
        s.saved_command(Command::Confirm);
        s.saved_command(Command::Confirm);
        assert!(s.search.results.is_none());
        s.saved_search_key(Key::plain(Code::Enter), false);
        assert_eq!(s.search.results.as_ref().unwrap().query, "second");
    }

    #[test]
    fn switching_databases_drops_stale_run_and_save() {
        let (a, mut s) = fixture();
        let (_b, other) = fixture();
        let path = s.saved_location().unwrap();
        replace(&path, &vec![], &vec![("first".into(), "query".into())]).unwrap();
        s.open_saved_searches(false);
        s.db_path = other.db_path.clone();
        assert_eq!(s.saved_command(Command::Run(0)), [Effect::Blur]);
        assert!(s.search.results.is_none());
        assert!(s.search.saved.is_none());
        s.submit_search("test");
        s.open_saved_searches(true);
        name(&mut s, "second");
        s.db_path = Some(a.path().join("mail.db"));
        s.saved_command(Command::Confirm);
        assert_eq!(read(&path).unwrap().len(), 1);
        assert!(!other.saved_location().unwrap().exists());
    }
}
