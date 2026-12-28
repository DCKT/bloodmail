//! Local deferral is a projection of Inbox membership, never a Gmail mutation.
use crate::{
    keys,
    reduce::{Effect, now_ms},
    state::{MailboxView, State},
    unified,
};
use chrono::{DateTime, Local, TimeZone};
use keymap::{Code, Key};
use rune::{
    Color, El, Tx, col, el, row, text,
    tok::{Theme, type_},
};
use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    io::{ErrorKind, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

// Limit the extra rows read for a filtered keyset page. Beyond this use
// the ordinary background folder index, retaining it until the next load.
const SPARSE_LIMIT: usize = 128;
type Deadlines = BTreeMap<String, i64>;
const LIMIT: u64 = 1024 * 1024;
const READ_ERROR: &str = "Could not read local snoozes. Check the mailbox files.";
const WRITE_ERROR: &str = "Could not save this snooze. Check the mailbox files.";

fn path(db: &Path) -> std::path::PathBuf {
    let mut name = db.as_os_str().to_owned();
    name.push(".snoozes.json");
    name.into()
}

fn read(db: &Path, owner: &str) -> Result<Deadlines, ()> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path(db))
    {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Deadlines::new()),
        Ok(f) if f.metadata().is_ok_and(|m| m.is_file()) => f,
        _ => return Err(()),
    };
    let mut bytes = Vec::new();
    file.take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ())?;
    if bytes.len() as u64 > LIMIT {
        return Err(());
    }
    let mut data: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| ())?;
    if data["owner"].as_str() != Some(owner) || data.as_object().is_none_or(|obj| obj.len() != 2) {
        return Err(());
    }
    let entries: Deadlines = serde_json::from_value(data["threads"].take()).map_err(|_| ())?;
    if entries.iter().any(|(id, &when)| {
        id.is_empty() || id.contains('|') || DateTime::from_timestamp_millis(when).is_none()
    }) {
        return Err(());
    }
    Ok(entries)
}

fn update(
    db: &Path,
    owner: &str,
    id: &str,
    original: Option<i64>,
    until: Option<i64>,
    now: i64,
) -> Result<(), ()> {
    let mut entries = read(db, owner)?;
    entries.retain(|_, when| *when > now);
    if entries.get(id).copied() != original || id.is_empty() || id.contains('|') {
        return Err(());
    }
    if let Some(deadline) = until {
        if deadline <= now {
            return Err(());
        }
        entries.insert(id.into(), deadline);
    } else {
        entries.remove(id);
    }
    let bytes = serde_json::to_vec(&serde_json::json!({"owner":owner,"threads":entries}))
        .map_err(|_| ())?;
    if bytes.len() as u64 > LIMIT {
        return Err(());
    }
    let mut file = tempfile::NamedTempFile::new_in(db.parent().ok_or(())?).map_err(|_| ())?;
    file.write_all(&bytes).map_err(|_| ())?;
    file.as_file().sync_all().map_err(|_| ())?;
    file.persist(path(db)).map_err(|_| ())?;
    Ok(())
}

#[derive(Default)]
pub(crate) struct Snoozes {
    pub(crate) deadlines: Deadlines,
    pub next: Option<i64>,
    // Once a filtered index has been installed keep using it through the last wake.
    pub indexed: bool,
    // Single-account Inbox stores only the hidden, still-in-Inbox cursors.
    pub hidden: Vec<mail_core::store::Cursor>,
    pub dialog: Option<Dialog>,
}

fn timestamp(ms: i64) -> String {
    Local
        .timestamp_millis_opt(ms)
        .single()
        .map_or_else(String::new, |dt| dt.format("%b %-d %H:%M").to_string())
}

impl Snoozes {
    pub fn label(&self, id: &str) -> String {
        self.deadlines
            .get(id)
            .map_or_else(String::new, |&ms| timestamp(ms))
    }
    fn schedule(&mut self) {
        self.next = self.deadlines.values().copied().min();
    }
}

pub(crate) struct Dialog {
    id: Option<String>,
    epoch: u64,
    selected: usize,
    times: [i64; 3],
}

fn choices(now: i64) -> [i64; 3] {
    const HOUR: i64 = 3_600_000;
    let tomorrow = Local
        .timestamp_millis_opt(now)
        .single()
        .and_then(|dt| dt.date_naive().succ_opt())
        .and_then(|d| d.and_hms_opt(9, 0, 0))
        .and_then(|d| Local.from_local_datetime(&d).earliest())
        .map_or(now + 24 * HOUR, |dt| dt.timestamp_millis());
    [now + HOUR, tomorrow, now + 7 * 24 * HOUR]
}

impl State {
    pub(crate) fn sparse_snoozed_view(&self) -> bool {
        self.mailbox == MailboxView::Snoozed && self.snoozes.deadlines.len() <= SPARSE_LIMIT
    }

    pub(crate) fn load_snoozes(&mut self) {
        let now = now_ms();
        let mut snoozes = Snoozes::default();
        let mut failed = false;
        for (owner, store) in self.mailbox_sources() {
            let Some(db) = self.mailbox_path(owner) else {
                continue;
            };
            let Ok(Some(address)) = store.account() else {
                continue;
            };
            if owner
                .or(self.account.owner())
                .is_some_and(|o| !o.eq_ignore_ascii_case(&address))
            {
                continue;
            }
            let Ok(entries) = read(db, &address) else {
                failed = true;
                continue;
            };
            for (id, when) in entries {
                if when > now {
                    let id = match owner {
                        Some(o) => unified::qualified(o, &id),
                        None => id,
                    };
                    snoozes.deadlines.insert(id, when);
                }
            }
        }
        snoozes.schedule();
        snoozes.indexed = snoozes.deadlines.len() > SPARSE_LIMIT;
        self.snoozes = snoozes;
        if failed {
            self.notice = Some(READ_ERROR.into())
        }
    }

    pub(crate) fn in_snooze_scope(&self, id: &str) -> bool {
        match self.mailbox {
            MailboxView::Inbox => !self.snoozes.deadlines.contains_key(id),
            MailboxView::Snoozed => self.snoozes.deadlines.contains_key(id),
            _ => true,
        }
    }

    pub(crate) fn wake_snoozes(&mut self, now: i64) -> Option<Vec<Effect>> {
        if self.snoozes.next.is_none_or(|when| when > now) {
            return None;
        }
        let mut ids = Vec::new();
        self.snoozes.deadlines.retain(|id, when| {
            if *when <= now {
                ids.push(id.clone());
                false
            } else {
                true
            }
        });
        self.snoozes.schedule();
        self.snoozes
            .hidden
            .retain(|c| self.snoozes.deadlines.contains_key(&c.thread_id));
        if matches!(self.mailbox, MailboxView::Inbox | MailboxView::Snoozed) {
            self.patch_rows(&ids);
            self.rows_rev += 1;
            self.dirty = true;
        }
        let mut fx = vec![];
        if self.search.results.is_none() && self.mailbox == MailboxView::Snoozed {
            if self
                .reader_thread_id()
                .is_some_and(|id| ids.iter().any(|expired| expired == id))
            {
                self.reader = None;
                self.attachments = None;
                self.pane = crate::state::Pane::List;
                self.engine.reset();
                fx.extend(self.web_close());
            }
            if self
                .picker
                .as_ref()
                .is_some_and(|p| p.targets.iter().any(|id| ids.contains(id)))
            {
                self.picker_cancel();
                fx.push(Effect::Blur);
            }
        }
        Some(fx)
    }

    fn snooze_target(&self) -> Option<&str> {
        let id = self.listing_selected()?;
        if self
            .reader
            .as_ref()
            .is_some_and(|r| r.detail.summary.id != id)
        {
            return None;
        }
        Some(id)
    }

    fn store_snooze(&self, id: &str, until: Option<i64>) -> Result<(), ()> {
        let (owner, raw) = unified::split(id);
        if owner.is_some() != self.unified.enabled {
            return Err(());
        }
        let db = self.mailbox_path(owner).ok_or(())?;
        let store = self.mailbox_store(owner).ok_or(())?;
        let address = store.account().map_err(|_| ())?.ok_or(())?;
        if owner
            .or(self.account.owner())
            .is_some_and(|o| !o.eq_ignore_ascii_case(&address))
        {
            return Err(());
        }
        if self
            .list_by_ids(self.mailbox.scope(), &[id.to_owned()])
            .map_err(|_| ())?
            .is_empty()
        {
            return Err(());
        }
        update(
            db,
            &address,
            raw,
            self.snoozes.deadlines.get(id).copied(),
            until,
            now_ms(),
        )
    }

    fn defer(&mut self, id: String, until: Option<i64>) -> Vec<Effect> {
        if self.snooze_target() != Some(&id) || self.store_snooze(&id, until).is_err() {
            self.notice = Some(WRITE_ERROR.into());
            return vec![];
        }
        if let Some(when) = until {
            self.snoozes.deadlines.insert(id.clone(), when);
        } else {
            self.snoozes.deadlines.remove(&id);
        }
        self.snoozes.schedule();
        if !self.uses_mailbox_index() && self.snoozes.deadlines.len() > SPARSE_LIMIT {
            self.snoozes.indexed = true;
            self.reload_list();
        } else {
            self.remove_deferred_row(id);
        }
        self.notice = Some(until.map_or_else(
            || "Returned to Inbox".into(),
            |ms| format!("Snoozed until {}", timestamp(ms)),
        ));
        self.show_mailbox(self.mailbox.clone())
    }

    pub(crate) fn toggle_snooze(&mut self) -> Vec<Effect> {
        if !self.mailbox_idle() || self.search.results.is_some() {
            return vec![];
        }
        let id = self.snooze_target().map(str::to_owned);
        match self.mailbox {
            MailboxView::Snoozed => {
                if let Some(id) = id {
                    self.defer(id, None)
                } else {
                    self.show_mailbox(MailboxView::Inbox)
                }
            }
            MailboxView::Inbox => {
                self.engine.reset();
                self.snoozes.dialog = Some(Dialog {
                    selected: if id.is_some() { 0 } else { 3 },
                    id,
                    epoch: self.listing_epoch,
                    times: choices(now_ms()),
                });
                self.dirty = true;
                vec![Effect::Blur]
            }
            _ => vec![],
        }
    }

    pub(crate) fn snooze_key(&mut self, key: Key, repeat: bool) -> Vec<Effect> {
        let Some(d) = self.snoozes.dialog.as_mut() else {
            return vec![];
        };
        if !key.mods().is_none() {
            return vec![];
        }
        let choice = match key.code() {
            Code::Down | Code::Char('j') | Code::Tab if d.id.is_some() => {
                d.selected = (d.selected + 1) % 4;
                self.dirty = true;
                return vec![];
            }
            Code::Up | Code::Char('k') if d.id.is_some() => {
                d.selected = (d.selected + 3) % 4;
                self.dirty = true;
                return vec![];
            }
            Code::Enter if !repeat => d.selected,
            Code::Esc if !repeat => 4,
            Code::Char(c @ '1'..='3') if !repeat => (c as usize) - ('1' as usize),
            _ => return vec![],
        };
        self.choose_snooze(choice)
    }

    fn choose_snooze(&mut self, index: usize) -> Vec<Effect> {
        let Some(d) = self.snoozes.dialog.take() else {
            return vec![];
        };
        self.dirty = true;
        if !self.mailbox_idle()
            || d.epoch != self.listing_epoch
            || self.mailbox != MailboxView::Inbox
            || self.search.results.is_some()
        {
            return vec![];
        }
        match (index, d.id) {
            (3, _) => self.show_mailbox(MailboxView::Snoozed),
            (0..=2, Some(id)) => self.defer(id, Some(d.times[index])),
            _ => vec![],
        }
    }
}

pub(crate) fn header(s: &State, t: &Theme) -> Option<El> {
    if !s.mailbox_idle() {
        return None;
    }
    static CLOCK: rune::Icon = rune::Icon {
        name: "snooze",
        view: 24.,
        body: r#"<circle cx="12" cy="12" r="9" stroke="currentColor" fill="none" stroke-width="1.8"/><path d="M12 6V12L16 14" stroke="currentColor" fill="none" stroke-width="1.8" stroke-linecap="round"/>"#,
    };
    let (key, title) = match s.mailbox {
        MailboxView::Inbox => ("snooze-button", "Snooze or view Snoozed"),
        MailboxView::Snoozed if s.listing_selected().is_some() => ("unsnooze-button", "Unsnooze"),
        MailboxView::Snoozed => ("snooze-inbox", "Return to Inbox"),
        _ => return None,
    };
    let epoch = s.listing_epoch;
    let selected = s.listing_selected().map(str::to_owned);
    Some(
        row()
            .key(key)
            .label(title)
            .role("button")
            .help(title)
            .center()
            .px(6.)
            .py(5.)
            .radius(7.)
            .fill(t.bg)
            .hover(t.hover)
            .child(rune::icon(&CLOCK, 16.).color(t.text))
            .on_press(move |s: &mut State, tx: &mut Tx| {
                if epoch == s.listing_epoch && selected.as_deref() == s.listing_selected() {
                    let fx = s.toggle_snooze();
                    keys::apply(s, fx, tx);
                }
            }),
    )
}

impl Dialog {
    pub fn view(&self, t: &Theme, top: f32, height: f32, width: f32) -> El {
        let button = |key: String, title: String, index: usize| {
            row()
                .key(key)
                .role("button")
                .label(title.clone())
                .w_full()
                .padding(10.)
                .radius(7.)
                .fill(if self.selected == index {
                    t.control_off
                } else {
                    t.bg
                })
                .hover(t.hover)
                .child(text(title).font(type_::BODY).color(t.text).wrap())
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    let fx = s.choose_snooze(index);
                    keys::apply(s, fx, tx);
                })
        };
        let mut panel = col()
            .key("snooze-dialog")
            .label("Snooze")
            .role("dialog")
            .modal_tx(false, |s: &mut State, tx: &mut Tx| {
                let fx = s.choose_snooze(4);
                keys::apply(s, fx, tx);
            })
            .w((width - 24.).clamp(200., 420.))
            .max_h(height)
            .scroll(rune::ScrollSpec::default())
            .gap(8.)
            .padding(16.)
            .radius(12.)
            .fill(t.card)
            .border(1., t.card_border)
            .child(text("Snooze on this Mac").font(type_::TITLE).color(t.text));
        if self.id.is_some() {
            for (i, name) in ["In one hour", "Tomorrow", "In one week"]
                .iter()
                .enumerate()
            {
                panel = panel.child(button(
                    format!("snooze-{i}"),
                    format!("{}  {name} · {}", i + 1, timestamp(self.times[i])),
                    i,
                ));
            }
        }
        panel = panel
            .child(button("snooze-view".into(), "View Snoozed".into(), 3))
            .child(button("snooze-cancel".into(), "Cancel".into(), 4));
        el().pin(Some(0.), Some(0.), Some(0.), Some(0.))
            .pt(top)
            .center()
            .fill(Color::BLACK.alpha(0.35))
            .child(panel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        fixture,
        state::{Keys, Sync},
    };
    use keymap::Action;
    use mail_core::store::Store;
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
    };

    fn mailbox() -> (tempfile::TempDir, State) {
        mailbox_with_rows(7)
    }

    fn mailbox_with_rows(rows: usize) -> (tempfile::TempDir, State) {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("mail.db");
        fixture::generate_spaced(&db, rows, 1_750_000_000_000, Some(0)).unwrap();
        let mut s = State::new(
            Some(Store::open_readonly(&db).unwrap()),
            None,
            Sync::Local,
            Keys::defaults(),
        );
        s.db_path = Some(db);
        s.load_unread_sync();
        (dir, s)
    }

    fn defer_selected(s: &mut State) -> (String, i64) {
        let id = s.listing_selected().unwrap().to_string();
        s.toggle_snooze();
        s.choose_snooze(0);
        assert!(s.listing_index_of(&id).is_none());
        (id, s.snoozes.next.unwrap())
    }

    #[test]
    fn sparse_pages_keep_visible_ranks_and_bounded_windows_across_ties() {
        let (_d, mut s) = mailbox_with_rows(1100);
        let all =
            s.db.as_ref()
                .unwrap()
                .list_threads(MailboxView::Inbox.scope(), 1100, None)
                .unwrap();
        let deadline = now_ms() + 60_000;
        for i in [0, 40, 100, 101, 600, 900, 1099] {
            s.snoozes.deadlines.insert(all[i].id.clone(), deadline);
        }
        for id in ["s00000", "missing"] {
            s.snoozes.deadlines.insert(id.into(), deadline);
        }
        s.snoozes.schedule();
        let expected = all
            .iter()
            .filter(|r| s.in_snooze_scope(&r.id))
            .collect::<Vec<_>>();
        assert_eq!(expected.len(), 1093);
        s.reload_list();
        assert_eq!(s.total, expected.len());
        assert_eq!(
            s.unread_count(),
            Some(expected.iter().filter(|r| r.unread()).count())
        );
        assert!(!s.uses_mailbox_index());
        for i in [1092, 0, 550, 1092, 0] {
            s.ensure_loaded(i);
            let start = s.win.base;
            for _ in 0..3 {
                s.reload_list();
                assert_eq!((s.win.base, s.win.rows.len()), (start, 100));
                assert_eq!(s.win.get(i).unwrap().id, expected[i].id);
            }
            assert_eq!(s.index_of(&expected[420].id), Some(420));
        }
        let steps = (0..expected.len()).step_by(50);
        for i in steps.clone().chain(steps.rev()) {
            s.ensure_loaded(i);
            assert!(s.win.rows.len() <= 500);
            assert_eq!(s.win.get(i).unwrap().id, expected[i].id);
            for (p, row) in s.win.rows.iter().enumerate() {
                assert_eq!(row.id, expected[s.win.base + p].id);
            }
        }
        s.wake_snoozes(deadline);
        assert_eq!(s.total, all.len());
        assert_eq!(
            s.unread_count(),
            Some(all.iter().filter(|r| r.unread()).count())
        );
    }

    #[test]
    fn sparse_snooze_filters_late_unread_and_ignores_removed_mail_on_wake() {
        let (_d, mut s) = mailbox();
        let unread = s.unread_ids.take().unwrap();
        let (id, deadline) = defer_selected(&mut s);
        assert!(!s.mailbox_index_pending && !s.uses_mailbox_index());
        assert!(!s.set_unread(unread.iter().cloned().collect()));
        assert_eq!(
            s.unread_count(),
            Some(unread.len() - usize::from(unread.contains(&id)))
        );
        let (other, second) = defer_selected(&mut s);
        let mut writer = Store::open(s.db_path.as_ref().unwrap()).unwrap();
        writer.delete_thread(&id).unwrap();
        for msg in writer.thread_outline(&other).unwrap() {
            writer
                .apply_label_change(&msg.id, &[], &["INBOX".to_string()])
                .unwrap();
        }
        s.patch_rows(&[id.clone(), other.clone()]);
        assert_eq!(s.total, 5);
        s.wake_snoozes(deadline.max(second));
        assert_eq!(s.total, 5);
        assert!(s.index_of(&id).is_none());
        assert!(s.index_of(&other).is_none());
    }

    #[test]
    fn crossing_sparse_limit_in_unified_reloads_single_mailbox_and_wakes_during_load() {
        let (_d, mut s) = mailbox_with_rows(SPARSE_LIMIT + 10);
        let db = s.db_path.clone().unwrap();
        let deadline = now_ms() + 60_000;
        let entries = (0..SPARSE_LIMIT)
            .map(|i| (format!("t{i:05}"), deadline))
            .collect::<Deadlines>();
        let owner = "me@example.com";
        fs::write(
            path(&db),
            serde_json::json!({"owner":owner, "threads":entries}).to_string(),
        )
        .unwrap();
        s.unified.sessions.insert(
            owner.into(),
            unified::Session {
                path: db.clone(),
                store: Store::open_readonly(&db).unwrap(),
                core: None,
            },
        );
        s.unified.enabled = true;
        s.reset_mailbox_scope(MailboxView::Inbox);
        assert_eq!(s.total, 10);
        let (id, _) = defer_selected(&mut s);
        assert!(id.contains('|'));
        s.unified.enabled = false;
        s.reset_mailbox_scope(MailboxView::Inbox);
        assert!(s.uses_mailbox_index());
        assert_eq!(s.total, 9);
        assert!(s.snoozes.deadlines.keys().all(|id| !id.contains('|')));
        let snapshot = s.unified_index().unwrap();
        s.mailbox_index_pending = true;
        s.unread_ids = None;
        s.wake_snoozes(deadline);
        s.install_mailbox_index(snapshot.into());
        assert_eq!(s.total, SPARSE_LIMIT + 9);
        let last = s.snoozes.next.unwrap();
        s.wake_snoozes(last);
        assert_eq!(s.total, SPARSE_LIMIT + 10);
        assert_eq!(
            s.unread_count(),
            Some(
                s.db.as_ref()
                    .unwrap()
                    .unread_thread_ids(MailboxView::Inbox.scope())
                    .unwrap()
                    .len()
            )
        );
    }

    #[test]
    fn dense_inbox_pages_across_hidden_runs_and_returns_early_after_restart() {
        let (_d, mut s) = mailbox_with_rows(1000);
        let all =
            s.db.as_ref()
                .unwrap()
                .list_threads(MailboxView::Inbox.scope(), 1000, None)
                .unwrap();
        let deadline = now_ms() + 600_000;
        let hidden = (0..180)
            .chain(300..450)
            .chain(953..1000)
            .map(|i| (all[i].id.clone(), deadline))
            .collect::<Deadlines>();
        fs::write(
            path(s.db_path.as_ref().unwrap()),
            serde_json::json!({"owner":"me@example.com", "threads":hidden}).to_string(),
        )
        .unwrap();
        s.reset_mailbox_scope(MailboxView::Inbox);
        s.on_visible(0..10);
        let visible = all
            .iter()
            .filter(|row| !hidden.contains_key(&row.id))
            .collect::<Vec<_>>();
        assert_eq!(s.total, visible.len());
        assert_eq!(s.snoozes.hidden.len(), 377);
        assert!(s.mailbox_index.is_empty());
        assert_eq!(
            s.unread_count(),
            Some(visible.iter().filter(|r| r.unread()).count())
        );
        for i in [622, 0, 110, 119, 120, 310, 350, 301, 55, 622] {
            s.ensure_loaded(i);
            assert_eq!(s.win.get(i).unwrap().id, visible[i].id);
            for (p, row) in s.win.rows.iter().enumerate() {
                assert_eq!(row.id, visible[s.win.base + p].id);
            }
            assert_eq!(s.index_of(&visible[420].id), Some(420));
        }
        s.show_mailbox(MailboxView::Snoozed);
        assert_eq!(s.total, 377);
        assert_eq!(s.listing_selected(), Some(all[0].id.as_str()));
        s.toggle_snooze();
        assert_eq!(s.total, 376);
        s.reset_mailbox_scope(MailboxView::Inbox);
        assert_eq!(s.total, 624);
        assert_eq!(s.listing_selected(), Some(all[0].id.as_str()));
        s.wake_snoozes(deadline);
        assert_eq!(s.total, 1000);
        assert_eq!(
            s.unread_count(),
            Some(all.iter().filter(|r| r.unread()).count())
        );
    }

    #[test]
    fn dense_snapshot_reconciles_archives_deletion_and_hidden_reordering() {
        let (_d, mut s) = mailbox_with_rows(450);
        let deadline = now_ms() + 600_000;
        s.snoozes.indexed = true;
        s.snoozes.deadlines = (0..150).map(|i| (format!("t{i:05}"), deadline)).collect();
        s.snoozes.schedule();
        let snapshot = s.unified_index().unwrap();
        assert_eq!(snapshot.len(), 150);
        s.mailbox_index_pending = true;
        s.unread_ids = None;
        let mut writer = Store::open(s.db_path.as_ref().unwrap()).unwrap();
        writer.delete_thread("t00000").unwrap();
        for msg in writer.thread_outline("t00001").unwrap() {
            writer
                .apply_label_change(&msg.id, &[], &["INBOX".to_string()])
                .unwrap();
        }
        s.patch_rows(&["t00000".into(), "t00001".into()]);
        s.install_mailbox_index(snapshot.into());
        assert_eq!(s.snoozes.hidden.len(), 148);
        assert_eq!(s.total, 300);
        let id = "t00002";
        let moved = mail_core::store::NewMessage {
            id: "new-message".into(),
            thread_id: id.into(),
            internal_date: now_ms() + 1_000_000,
            snippet: String::new(),
            subject: String::new(),
            from: String::new(),
            to: String::new(),
            cc: String::new(),
            date_header: String::new(),
            labels: vec!["INBOX".into(), "UNREAD".into()],
        };
        writer.upsert_thread(id, None, &[moved]).unwrap();
        s.patch_rows(&[id.into()]);
        assert_eq!(s.snoozes.hidden[0].thread_id, id);
        assert_eq!(s.total, 300);
        assert_eq!(s.index_of(id), None);
        s.wake_snoozes(deadline);
        assert_eq!(s.total, 448);
        assert_eq!(s.index_of(id), Some(0));
        assert_eq!(s.index_of("t00000"), None);
        assert_eq!(s.index_of("t00001"), None);
    }

    #[test]
    fn unified_snoozed_filters_deadlines_by_owner_before_lookup() {
        let (_d, s) = mailbox();
        let store = s.db.as_ref().unwrap();
        let a = "a@example.com";
        let b = "b@example.com";
        let ids = [
            unified::qualified(a, "t00000"),
            unified::qualified(b, "t00000"),
            unified::qualified(a, "t00001"),
            unified::qualified(b, "missing"),
        ];
        let rows = unified::read_index(
            [(Some(a), store), (Some(b), store)],
            MailboxView::Snoozed.scope(),
            Some(&ids),
        )
        .unwrap();
        assert_eq!(rows.len(), 3);
        for id in &ids[..3] {
            assert!(rows.iter().any(|(cursor, _)| cursor.thread_id == *id));
        }
    }

    #[test]
    fn wake_at_exact_deadline_restores_inbox_and_counts() {
        let (_d, mut s) = mailbox();
        let unread = s.unread_count();
        let (id, deadline) = defer_selected(&mut s);
        assert_eq!(s.total, 6);
        s.patch_rows(std::slice::from_ref(&id));
        assert_eq!(s.total, 6);
        assert!(s.wake_snoozes(deadline - 1).is_none());
        assert!(s.wake_snoozes(deadline).is_some());
        assert_eq!(s.total, 7);
        assert_eq!(s.listing_index_of(&id), Some(0));
        assert_eq!(s.unread_count(), unread);
        assert!(s.snoozes.next.is_none());
    }

    #[test]
    fn expiry_closes_the_snoozed_reader_without_stealing_search_focus() {
        for search in [false, true] {
            let (_d, mut s) = mailbox();
            let (id, deadline) = defer_selected(&mut s);
            s.show_mailbox(MailboxView::Snoozed);
            s.apply_action(Action::OpenThread, 1, false);
            assert_eq!(s.reader_thread_id(), Some(id.as_str()));
            if search {
                s.submit_search("is:unread");
            }
            s.wake_snoozes(deadline);
            assert_eq!(s.total, 0);
            if search {
                assert_eq!(s.search.results.as_ref().unwrap().query, "is:unread");
                s.dismiss_search();
            }
            assert!(s.reader.is_none());
            assert!(s.listing_selected().is_none());
        }
    }

    #[test]
    fn expiry_leaves_all_mail_unchanged() {
        let (_d, mut s) = mailbox();
        let (id, deadline) = defer_selected(&mut s);
        s.show_mailbox(MailboxView::AllMail);
        let before = (s.total, s.selected.clone(), s.unread_count());
        assert!(s.listing_index_of(&id).is_some());
        s.wake_snoozes(deadline);
        assert_eq!(before, (s.total, s.selected.clone(), s.unread_count()));
        s.show_mailbox(MailboxView::Inbox);
        assert_eq!(s.total, 7);
    }

    #[test]
    fn stale_dialog_and_invalid_sidecars_leave_mail_visible() {
        let (dir, mut s) = mailbox();
        s.toggle_snooze();
        s.listing_epoch += 1;
        s.choose_snooze(0);
        let file = path(s.db_path.as_ref().unwrap());
        assert!(!file.exists());
        for malformed in [
            "{",
            r#"{"owner":"other","threads":{}}"#,
            r#"{"owner":"me@example.com","threads":{"id":"invalid"}}"#,
        ] {
            fs::write(&file, malformed).unwrap();
            s.toggle_snooze();
            s.choose_snooze(0);
            assert_eq!(s.notice.as_deref(), Some(WRITE_ERROR));
            assert_eq!(s.total, 7);
            assert_eq!(fs::read_to_string(&file).unwrap(), malformed);
        }
        fs::remove_file(&file).unwrap();
        symlink(dir.path().join("missing"), &file).unwrap();
        s.toggle_snooze();
        s.choose_snooze(0);
        assert!(file.is_symlink());
        fs::remove_file(&file).unwrap();
        defer_selected(&mut s);
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
}
