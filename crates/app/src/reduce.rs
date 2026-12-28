//! Pure reducers: events from the core and actions from the key engine change `State` and return
//! effects for the Rune glue to perform. Nothing here touches Rune.

use std::collections::{BTreeSet, HashMap, HashSet};

use keymap::{Action, Command, Key, Keymap, Mode, Outcome, Preset, parse_command};
use mail_core::actor::{Event, SyncState};
use mail_core::store::{Cursor, ThreadSummary, UNDO_WINDOW_MS};
use mail_core::{GroupId, Op};

use crate::state::{
    BodyState, MailboxView, PAGE, Pane, Pick, Picker, Reader, State, Sync, TOAST_MS, Toast,
    UNDO_HISTORY_LIMIT, Visual,
};

/// Points per `j`/`k` press in the reader.
pub const LINE_STEP: f32 = 48.0;
/// Body requests the app keeps in flight; the core queues 4 + 16 and evicts the oldest.
pub const MAX_BODY_REQUESTS: usize = 4;

/// What the reader surface (Rune scroll column today, a hosted web view in slice C) and the
/// glue must do. Reducers never touch either directly.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    ScrollList(String),
    CaptureListOffset,
    RestoreListOffset(f32),
    ShiftListRows(i64),
    ScrollReaderBy(f32),
    ScrollReaderTop,
    ScrollReaderBottom,
    ScrollMessage(String),
    /// `Reader.expanded` changed: a web page needs the new set pushed.
    ReaderExpansion,
    /// `Reader.cursor` changed: the page marks that message.
    PushCursor,
    FetchBody(String),
    /// Build the thread's document off the main thread and load it into `slot`.
    LoadThread {
        slot: usize,
        id: String,
        rev: u64,
        /// Message id and the reason its body could not be fetched.
        fails: Vec<(String, String)>,
    },
    /// Show this slot's web view (and hide the other).
    Promote(usize),
    /// Hide every web view (back to the list, or the reader is not showing a document).
    HideWeb,
    /// Clear the previous mailbox's pages and link tables from the native views.
    ClearWeb,
    /// Hide one view: its WebContent process died while the other slot may be on screen.
    HideSlot(usize),
    /// Remember the reading position of this slot's document (a rebuild is coming).
    SavePosition {
        slot: usize,
        rev: u64,
    },
    /// Append messages `from..` of the thread to a ready document (a new message arrived).
    AppendMessages {
        slot: usize,
        rev: u64,
        from: usize,
        /// Whether each appended message starts expanded.
        open: Vec<bool>,
    },
    /// Arm the short wait before a still-loading document gives way to the plain-text reader.
    SchedulePending,
    /// Swap one message of a ready document for a freshly built one.
    ReplaceMessage {
        slot: usize,
        rev: u64,
        id: String,
        index: usize,
        open: bool,
        fail: Option<String>,
    },
    /// Appearance changed (true: dark).
    SetTheme(bool),
    /// Arm the debounce that prefetches the list selection.
    SchedulePrefetch,
    HintsCollect,
    HintsShow(Vec<String>),
    HintsFilter(String),
    HintsClear,
    /// Open link `n` of `slot`'s document in the default handler, once the page confirms that the
    /// link is still the one its label sat on. `url` is the canonical URL from the link table.
    OpenLink {
        slot: usize,
        n: usize,
        url: String,
    },
    FocusCmdline,
    FocusPalette,
    ScrollHelp(crate::help::Scroll),
    /// Focus the label picker's filter field.
    FocusPicker,
    FocusSearch,
    FocusSavedName,
    FocusSignature,
    RunSearch {
        generation: u64,
        query: String,
    },
    CancelSearch,
    RunRemoteSearch {
        generation: u64,
        query: String,
    },
    CancelRemoteSearch,
    RevealBodyCaret,
    FocusComposer(crate::compose::Field),
    Blur,
    Quit,
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn key_of(t: &ThreadSummary) -> (i64, &str) {
    (t.last_date, t.id.as_str())
}

fn cursor_key(cursor: &Cursor) -> (i64, &str) {
    (cursor.last_date, cursor.thread_id.as_str())
}

fn direct_view_name(line: &str) -> Option<&str> {
    match line
        .trim()
        .trim_start_matches(':')
        .trim()
        .split_once(char::is_whitespace)
    {
        Some(("view" | "go", name)) => Some(name.trim()),
        _ => None,
    }
}

const WINDOW_LIMIT: usize = 5 * PAGE as usize;

impl State {
    pub(crate) fn uses_mailbox_index(&self) -> bool {
        self.snoozes.indexed || self.uses_visible_index()
    }

    fn uses_visible_index(&self) -> bool {
        self.unified.enabled || self.mailbox != MailboxView::Inbox
    }

    fn dense_inbox(&self) -> bool {
        self.snoozes.indexed && !self.uses_visible_index()
    }

    // ---- listing window -------------------------------------------------

    // Sparse snoozes do not require copying all Inbox IDs. A deleted or
    // archived thread must not reduce Inbox ranks or totals.
    fn hidden_inbox_rows(&self) -> mail_core::Result<Vec<ThreadSummary>> {
        let Some(db) = &self.db else {
            return Ok(vec![]);
        };
        if self.snoozes.deadlines.is_empty() {
            return Ok(vec![]);
        }
        let ids = self.snoozes.deadlines.keys().cloned().collect::<Vec<_>>();
        db.list_threads_by_ids(MailboxView::Inbox.scope(), &ids)
    }

    // Use the label index to skip hidden IDs. Only fetch summaries for
    // the requested visible page, even across a long run of deferred rows.
    fn dense_page(&self, start: usize, limit: u32) -> mail_core::Result<Vec<ThreadSummary>> {
        let Some(db) = &self.db else {
            return Ok(vec![]);
        };
        let hidden = &self.snoozes.hidden;
        let scope = self.mailbox.scope();
        let total = self.total + hidden.len();
        let Some(first) = db.thread_cursor_at_in(scope, start as u64, total as u64)? else {
            return Ok(vec![]);
        };
        let mut skip = hidden.partition_point(|c| cursor_key(c) > cursor_key(&first));
        let mut next = first.thread_id;
        let mut ids = Vec::with_capacity(limit as usize);
        // Read a bounded number of IDs per query. thread_ids_from includes
        // its starting key, so carry the extra key over to the next batch.
        let chunk = limit.max(PAGE);
        while ids.len() < limit as usize {
            let mut batch = db.thread_ids_from(scope, &next, chunk + 1)?;
            let more = if batch.len() > chunk as usize {
                batch.pop()
            } else {
                None
            };
            for id in batch {
                if !self.in_snooze_scope(&id) {
                    continue;
                }
                if skip > 0 {
                    skip -= 1;
                } else {
                    ids.push(id);
                    if ids.len() == limit as usize {
                        break;
                    }
                }
            }
            let Some(cursor) = more else { break };
            next = cursor;
        }
        db.list_threads_by_ids(scope, &ids)
    }

    fn inbox_page(&self, start: usize, limit: u32) -> mail_core::Result<Vec<ThreadSummary>> {
        if self.dense_inbox() {
            return self.dense_page(start, limit);
        }
        let Some(db) = &self.db else {
            return Ok(vec![]);
        };
        let scope = self.mailbox.scope();
        let hidden = self.hidden_inbox_rows()?;
        // A visible offset can be at most hidden.len() positions past
        // the same raw offset. Read the bounded overlap once, then trim.
        let after = if start == 0 {
            None
        } else {
            let Some(cursor) = db.thread_cursor_at_in(
                scope,
                start as u64 - 1,
                (self.total + hidden.len()) as u64,
            )?
            else {
                return Ok(vec![]);
            };
            Some(cursor)
        };
        let skip = after.as_ref().map_or(0, |c| {
            hidden.iter().filter(|r| key_of(r) >= cursor_key(c)).count()
        });
        let rows = db.list_threads(
            scope,
            limit.saturating_add(hidden.len() as u32),
            after.as_ref(),
        )?;
        if hidden.is_empty() {
            return Ok(rows);
        }
        Ok(rows
            .into_iter()
            .filter(|row| self.in_snooze_scope(&row.id))
            .skip(skip)
            .take(limit as usize)
            .collect())
    }

    /// Loads `limit` rows starting at listing index `start` as the new window.
    fn load_window(&mut self, start: usize, limit: u32) {
        if self.db.is_none() {
            return;
        }
        let rows = if self.uses_visible_index() {
            let ids = self
                .mailbox_index
                .iter()
                .skip(start)
                .take(limit as usize)
                .map(|cursor| cursor.thread_id.clone())
                .collect::<Vec<_>>();
            self.list_by_ids(self.mailbox.scope(), &ids)
        } else {
            self.inbox_page(start, limit)
        };
        match rows {
            Ok(rows) => {
                self.win.base = start;
                self.win.rows = rows;
                self.rows_rev += 1;
                self.dirty = true;
            }
            Err(_) => self.notice = Some("could not read the mailbox".into()),
        }
    }

    // A keyboard jump can reveal its target at either end of the viewport.
    // Leave room for partial rows and a few steps before paging again.
    fn page_len(&self) -> usize {
        if self.visible_rows.is_empty() || !self.uses_inbox_slots() {
            return PAGE as usize;
        }
        let visible = self.visible_rows.len().min(PAGE as usize);
        (2 * (visible + 4)).clamp(24, PAGE as usize)
    }

    fn replace_window(&mut self, center: usize) {
        let page = self.page_len();
        let start = center
            .saturating_sub(page / 2)
            .min(self.total.saturating_sub(page));
        self.load_window(start, page as u32);
    }

    fn extend_down(&mut self) -> bool {
        let Some(db) = &self.db else { return false };
        if self.win.end() >= self.total {
            return false;
        }
        let limit = self.page_len();
        let page = if self.uses_visible_index() {
            let ids = self
                .mailbox_index
                .iter()
                .skip(self.win.end())
                .take(limit)
                .map(|cursor| cursor.thread_id.clone())
                .collect::<Vec<_>>();
            self.list_by_ids(self.mailbox.scope(), &ids)
        } else if self.dense_inbox() {
            self.dense_page(self.win.end(), limit as u32)
        } else {
            let after = self.win.rows.last().map(ThreadSummary::cursor);
            db.list_threads(
                self.mailbox.scope(),
                limit as u32 + self.snoozes.deadlines.len() as u32,
                after.as_ref(),
            )
        };
        let Ok(page) = page else {
            return false;
        };
        let have: HashSet<&str> = self.win.rows.iter().map(|r| r.id.as_str()).collect();
        let fresh: Vec<_> = page
            .into_iter()
            .filter(|t| !have.contains(t.id.as_str()) && self.in_snooze_scope(&t.id))
            .take(limit)
            .collect();
        let grew = !fresh.is_empty();
        self.win.rows.extend(fresh);
        if grew {
            let trim = self.win.rows.len().saturating_sub(WINDOW_LIMIT);
            self.win.rows.drain(..trim);
            self.win.base += trim;
            self.rows_rev += 1;
            self.dirty = true;
        }
        grew
    }

    fn extend_up(&mut self) -> bool {
        let Some(db) = &self.db else { return false };
        let Some(first) = self.win.rows.first() else {
            return false;
        };
        if self.win.base == 0 {
            return false;
        }
        let limit = self.page_len();
        let page = if self.uses_visible_index() {
            let start = self.win.base.saturating_sub(limit);
            let ids = self.mailbox_index[start..self.win.base]
                .iter()
                .map(|cursor| cursor.thread_id.clone())
                .collect::<Vec<_>>();
            self.list_by_ids(self.mailbox.scope(), &ids)
        } else if self.dense_inbox() {
            let len = limit.min(self.win.base);
            self.dense_page(self.win.base - len, len as u32)
        } else {
            db.list_threads_before(
                self.mailbox.scope(),
                limit as u32 + self.snoozes.deadlines.len() as u32,
                &first.cursor(),
            )
        };
        let Ok(page) = page else {
            return false;
        };
        let have: HashSet<&str> = self.win.rows.iter().map(|r| r.id.as_str()).collect();
        let mut fresh: Vec<_> = page
            .into_iter()
            .filter(|t| !have.contains(t.id.as_str()) && self.in_snooze_scope(&t.id))
            .collect();
        // Keep the nearest visible page above the first cursor.
        fresh.drain(..fresh.len().saturating_sub(limit));
        if fresh.is_empty() {
            return false;
        }
        self.win.base = self.win.base.saturating_sub(fresh.len());
        self.win.rows.splice(0..0, fresh);
        self.win.rows.truncate(WINDOW_LIMIT);
        self.rows_rev += 1;
        self.dirty = true;
        true
    }

    /// Makes listing index `i` part of the window: by paging when it is near, by a jump when not.
    pub(crate) fn ensure_loaded(&mut self, i: usize) {
        if self.search.results.is_some() {
            return;
        }
        if self.win.rows.is_empty() {
            self.replace_window(i);
            return;
        }
        let span = 2 * self.page_len();
        if i >= self.win.base && i < self.win.end() {
            return;
        }
        if i >= self.win.end() && i < self.win.end() + span {
            while i >= self.win.end() && self.extend_down() {}
        } else if i < self.win.base && i + span >= self.win.base {
            while i < self.win.base && self.extend_up() {}
        } else {
            self.replace_window(i);
        }
    }

    /// The listing index of `id`, from the window or, outside it, one rank query.
    pub fn index_of(&self, id: &str) -> Option<usize> {
        if self.mailbox_index_pending {
            return None;
        }
        if let Some(p) = self.win.pos_of(id) {
            return Some(self.win.base + p);
        }
        let t = self
            .list_by_ids(self.mailbox.scope(), &[id.to_string()])
            .ok()?
            .pop()?;
        if self.uses_visible_index() {
            let rank = self
                .mailbox_index
                .partition_point(|cursor| cursor_key(cursor) > key_of(&t));
            return self
                .mailbox_index
                .get(rank)
                .filter(|key| key.thread_id == id)
                .map(|_| rank);
        }
        let rank = self
            .db
            .as_ref()?
            .thread_rank(self.mailbox.scope(), &t.cursor())
            .ok()? as usize;
        if self.dense_inbox() {
            let above = self
                .snoozes
                .hidden
                .partition_point(|c| cursor_key(c) > key_of(&t));
            return Some(rank.saturating_sub(above));
        }
        let skip = self
            .hidden_inbox_rows()
            .ok()?
            .iter()
            .filter(|r| key_of(r) > key_of(&t))
            .count();
        Some(rank.saturating_sub(skip))
    }

    fn selection_visible(&self) -> bool {
        self.selected
            .as_deref()
            .and_then(|id| self.win.pos_of(id))
            .is_some_and(|position| {
                !self.uses_inbox_slots()
                    || self.visible_rows.is_empty()
                    || self.visible_rows.contains(&(self.win.base + position))
            })
    }

    pub fn listing_index_of(&self, id: &str) -> Option<usize> {
        match &self.search.results {
            Some(results) => results.hits.iter().position(|hit| hit.thread.id == id),
            None => self.index_of(id),
        }
    }

    pub fn selected_index(&self) -> Option<usize> {
        self.listing_index_of(self.listing_selected()?)
    }

    fn set_listing_selected(&mut self, id: String, index: usize) {
        if let Some(results) = &mut self.search.results {
            results.selected = Some(id);
        } else {
            self.selected = Some(id);
            self.sel_hint = index;
        }
    }

    pub fn show_mailbox(&mut self, mailbox: MailboxView) -> Vec<Effect> {
        self.set_mailbox(mailbox, false)
    }

    pub(crate) fn reset_mailbox_scope(&mut self, mailbox: MailboxView) -> Vec<Effect> {
        self.load_snoozes();
        self.search.saved = None;
        self.bodies.clear();
        self.undo_history.clear();
        self.undo_groups.clear();
        self.unified.inverses.clear();
        self.set_writing_owner(None);
        self.reload_outbox();
        self.toast = None;
        self.web.reset_mailbox();
        self.writing.reply_request = None;
        self.writing.forwarding = None;
        let mut effects = self.set_mailbox(mailbox, true);
        effects.push(Effect::ClearWeb);
        effects
    }

    fn set_mailbox(&mut self, mailbox: MailboxView, refresh: bool) -> Vec<Effect> {
        if self.writing.editor.is_some() || self.writing.decision.is_some() {
            return vec![];
        }
        let mut effects = self.leave_search(false);
        self.listing_epoch = self.listing_epoch.wrapping_add(1);
        self.rows_rev += 1;
        self.writing.drafts = false;
        self.writing.reply_request = None;
        self.writing.forwarding = None;
        self.reader = None;
        self.pane = Pane::List;
        self.mode = Mode::Normal;
        self.visual = None;
        self.picker = None;
        self.engine.reset();
        self.dirty = true;
        if refresh || self.mailbox != mailbox {
            self.mailbox = mailbox;
            self.unread_epoch = self.unread_epoch.wrapping_add(1);
            self.unread_ids = None;
            self.unread_touched.clear();
            self.unread_stale = false;
            self.unread_failed = false;
            self.mailbox_index.clear();
            self.mailbox_index_pending = false;
            self.win = Default::default();
            self.total = 0;
            self.selected = None;
            self.sel_hint = 0;
            self.marked.clear();
            self.reload_list();
            if !self.uses_mailbox_index() {
                self.unread_stale = false;
                if !self.start_mailbox_load() {
                    self.load_unread_sync();
                }
            }
        }
        effects.extend(self.web_close());
        effects.push(Effect::Blur);
        if let Some(id) = self.listing_selected() {
            effects.push(Effect::ScrollList(id.into()));
        }
        self.reveal_selection = false;
        effects.extend(self.web_note_selection());
        effects
    }

    fn select_at(&mut self, i: usize) -> Vec<Effect> {
        let total = self.listing_total();
        if total == 0 {
            return vec![];
        }
        let i = i.min(total - 1);
        self.ensure_loaded(i);
        let Some(t) = self.row_at(i) else {
            return vec![];
        };
        let id = t.id.clone();
        self.set_listing_selected(id.clone(), i);
        let mut fx = vec![Effect::ScrollList(id)];
        fx.extend(self.web_note_selection());
        fx
    }

    fn move_selection(&mut self, delta: i64) -> Vec<Effect> {
        let cur = self.selected_index().unwrap_or(0) as i64;
        self.select_at((cur + delta).max(0) as usize)
    }

    /// `on_visible_rows`: keyset paging as the viewport nears the window's edges, a jump when it
    /// left the window altogether. True when the rows changed.
    pub fn on_visible(&mut self, range: std::ops::Range<usize>) -> bool {
        if self.search.results.is_some() || self.total == 0 || range.is_empty() {
            return false;
        }
        self.visible_rows = range.clone();
        let (b, e) = (self.win.base, self.win.end());
        if range.end <= b || range.start >= e {
            self.replace_window((range.start + range.end) / 2);
            return true;
        }
        let mut changed = false;
        // A half-page threshold after a centered jump would fetch both
        // adjacent pages immediately, even when the viewport is covered.
        let margin = if self.uses_inbox_slots() {
            2
        } else {
            PAGE as usize / 2
        };
        if range.end + margin >= e && e < self.total {
            changed |= self.extend_down();
        }
        if range.start < b + margin && b > 0 {
            changed |= self.extend_up();
        }
        changed
    }

    /// First load and `full_reload`: re-reads the window where it is and recounts.
    pub fn reload_list(&mut self) {
        if self.uses_mailbox_index() {
            self.mailbox_index_pending = true;
            self.unread_epoch = self.unread_epoch.wrapping_add(1);
            self.mailbox_index.clear();
            self.total = 0;
            self.win = Default::default();
            self.unread_ids = None;
            self.unread_touched.clear();
            self.rows_rev += 1;
            self.dirty = true;
            if self.sparse_snoozed_view() {
                let ids = self.snoozes.deadlines.keys().cloned().collect::<Vec<_>>();
                match self.list_by_ids(self.mailbox.scope(), &ids) {
                    Ok(rows) => self.install_mailbox_index(
                        rows.into_iter()
                            .map(|r| (r.cursor(), r.unread()))
                            .collect::<Vec<_>>()
                            .into(),
                    ),
                    Err(_) => self.unread_load_failed(),
                }
            } else if !self.start_mailbox_load() {
                match self.unified_index() {
                    Ok(rows) => self.install_mailbox_index(rows.into()),
                    Err(_) => self.unread_load_failed(),
                }
            }
            return;
        }
        let was_visible = self.selection_visible();
        if !self.refresh_inbox_window() {
            return;
        }
        if self.unread_ids.is_some() {
            self.load_unread_sync();
        } else {
            self.unread_stale = true;
        }
        self.fix_selection(was_visible);
        self.prune_marks();
    }

    pub fn load_unread_sync(&mut self) {
        if let Some(db) = &self.db {
            let ids = db
                .unread_thread_ids(self.mailbox.scope())
                .unwrap_or_default();
            self.unread_stale = false;
            self.set_unread(ids);
        }
    }

    pub(crate) fn snapshot_deadlines(&self) -> Option<Vec<String>> {
        (self.dense_inbox() || self.mailbox == MailboxView::Snoozed)
            .then(|| self.snoozes.deadlines.keys().cloned().collect())
    }

    pub(crate) fn start_mailbox_load(&self) -> bool {
        let (Some(path), Some(handle)) = (&self.db_path, &self.unread_handle) else {
            return false;
        };
        let deadlines = if self.mailbox_index_pending {
            self.snapshot_deadlines()
        } else {
            None
        };
        if self.unified.enabled || deadlines.is_some() {
            let sources = self
                .listing_sources()
                .filter_map(|(owner, _)| {
                    Some((self.mailbox_path(owner)?.clone(), owner.map(str::to_owned)))
                })
                .collect();
            crate::boot::load_index_in_background(
                sources,
                deadlines,
                handle.clone(),
                self.mailbox.clone(),
                self.unread_epoch,
            );
            return true;
        }
        crate::boot::load_mailbox_in_background(
            self.uses_visible_index(),
            path.clone(),
            handle.clone(),
            self.mailbox.clone(),
            self.unread_epoch,
        );
        true
    }

    pub(crate) fn install_mailbox_index(&mut self, snapshot: crate::boot::MailboxIndex) {
        self.mailbox_index_pending = false;
        self.unread_failed = false;
        let mut snapshot = snapshot;
        if self.dense_inbox() {
            // A wake or sync may have happened while the worker was reading.
            self.snoozes.hidden = snapshot.cursors;
            self.snoozes
                .hidden
                .retain(|c| self.snoozes.deadlines.contains_key(&c.thread_id));
            let touched = std::mem::take(&mut self.unread_touched);
            let changed = touched.iter().map(String::as_str).collect();
            if self.update_hidden(&changed).is_err() || !self.refresh_inbox_window() {
                self.unread_load_failed();
                return;
            }
            self.fix_selection(true);
            self.prune_marks();
            self.unread_stale = false;
            if !self.start_mailbox_load() {
                self.load_unread_sync();
            }
            return;
        }
        if matches!(self.mailbox, MailboxView::Inbox | MailboxView::Snoozed) {
            snapshot
                .cursors
                .retain(|c| self.in_snooze_scope(&c.thread_id));
            snapshot.unread.retain(|id| self.in_snooze_scope(id));
        }
        self.mailbox_index = snapshot.cursors;
        self.unread_ids = Some(snapshot.unread);
        self.total = self.mailbox_index.len();
        let touched: Vec<_> = std::mem::take(&mut self.unread_touched)
            .into_iter()
            .collect();
        if !touched.is_empty() {
            self.patch_rows(&touched);
        }
        self.replace_window(self.sel_hint.min(self.total.saturating_sub(1)));
        self.fix_selection(true);
        self.prune_marks();
        self.dirty = true;
    }

    /// Installs the unread set loaded in the background, then re-reads the threads that changed
    /// while it loaded. True when a full reload happened meanwhile: the caller loads again.
    pub fn set_unread(&mut self, ids: Vec<String>) -> bool {
        if std::mem::take(&mut self.unread_stale) {
            self.unread_touched.clear();
            return true;
        }
        let mut set: HashSet<String> = ids.into_iter().collect();
        let touched: Vec<String> = std::mem::take(&mut self.unread_touched)
            .into_iter()
            .collect();
        if !touched.is_empty()
            && let Some(db) = &self.db
            && let Ok(fresh) = db.list_threads_by_ids(self.mailbox.scope(), &touched)
        {
            for id in &touched {
                if fresh.iter().any(|t| &t.id == id && t.unread()) {
                    set.insert(id.clone());
                } else {
                    set.remove(id);
                }
            }
        }
        if self.mailbox == MailboxView::Inbox {
            for id in self.snoozes.deadlines.keys() {
                set.remove(id);
            }
        }
        self.unread_ids = Some(set);
        self.dirty = true;
        false
    }

    pub fn unread_load_failed(&mut self) {
        self.mailbox_index_pending = false;
        self.unread_failed = true;
        self.notice = Some("could not count unread threads".into());
        self.dirty = true;
    }

    fn update_hidden(&mut self, touched: &HashSet<&str>) -> mail_core::Result<()> {
        let Some(db) = &self.db else { return Ok(()) };
        let ids = touched
            .iter()
            .filter(|id| self.snoozes.deadlines.contains_key(**id))
            .map(|&id| id.to_owned())
            .collect::<Vec<_>>();
        if ids.is_empty() {
            return Ok(());
        }
        let fresh = db.list_threads_by_ids(self.mailbox.scope(), &ids)?;
        self.snoozes
            .hidden
            .retain(|c| !touched.contains(c.thread_id.as_str()));
        self.snoozes
            .hidden
            .extend(fresh.iter().map(ThreadSummary::cursor));
        self.snoozes
            .hidden
            .sort_unstable_by(|a, b| cursor_key(b).cmp(&cursor_key(a)));
        Ok(())
    }

    fn refresh_inbox_window(&mut self) -> bool {
        let Some(db) = &self.db else { return false };
        let anchor = self
            .win
            .rows
            .first()
            .filter(|_| self.win.base > 0)
            .map(ThreadSummary::cursor);
        let limit = self.win.rows.len().clamp(PAGE as usize, WINDOW_LIMIT) as u32;
        if self.dense_inbox() {
            let Ok(raw) = db.count_threads(self.mailbox.scope()) else {
                return false;
            };
            self.total = (raw as usize).saturating_sub(self.snoozes.hidden.len());
            self.replace_window(self.sel_hint.min(self.total.saturating_sub(1)));
            return true;
        }
        let Ok(hidden) = self.hidden_inbox_rows() else {
            return false;
        };
        let Ok((total, base, mut rows)) = db.thread_window(
            self.mailbox.scope(),
            anchor.as_ref(),
            limit.saturating_add(hidden.len() as u32),
        ) else {
            self.notice = Some("could not read the mailbox".into());
            return false;
        };
        let above = rows.first().map_or(0, |first| {
            hidden.iter().filter(|r| key_of(r) > key_of(first)).count()
        });
        rows.retain(|row| self.in_snooze_scope(&row.id));
        self.total = (total as usize).saturating_sub(hidden.len());
        self.win.base = (base as usize).saturating_sub(above);
        // thread_window backs up near the tail. Discard excess rows before
        // the anchor there, otherwise discard overfetch at the end.
        if let Some(anchor) = anchor {
            let before = rows.partition_point(|r| key_of(r) > cursor_key(&anchor));
            let trim = before.min(rows.len().saturating_sub(limit as usize));
            rows.drain(..trim);
            self.win.base += trim;
        }
        rows.truncate(limit as usize);
        self.win.rows = rows;
        self.rows_rev += 1;
        self.dirty = true;
        true
    }

    /// A local snooze (or early return) removes exactly the selected row
    /// from the current view. Leave unrelated sync changes to their hints.
    pub(crate) fn remove_deferred_row(&mut self, id: String) {
        let Some(pos) = self.win.pos_of(&id) else {
            self.patch_rows(&[id]);
            return;
        };
        let index = self.win.base + pos;
        if self.uses_visible_index() {
            if self
                .mailbox_index
                .get(index)
                .is_none_or(|c| c.thread_id != id)
            {
                self.patch_rows(&[id]);
                return;
            }
            self.mailbox_index.remove(index);
        } else if self.dense_inbox() {
            let cursor = self.win.rows[pos].cursor();
            let at = self
                .snoozes
                .hidden
                .partition_point(|c| cursor_key(c) > cursor_key(&cursor));
            self.snoozes.hidden.insert(at, cursor);
        }
        self.win.rows.remove(pos);
        self.total = self.total.saturating_sub(1);
        self.marked.remove(&id);
        if let Some(unread) = self.unread_ids.as_mut() {
            unread.remove(&id);
        } else {
            self.unread_touched.insert(id);
        }
        self.rows_rev += 1;
        self.dirty = true;
        self.selected = None;
        self.sel_hint = index;
        self.fix_selection(true);
    }

    /// Update hinted unread and marked IDs and reconcile the listing window.
    pub fn patch_rows(&mut self, ids: &[String]) -> bool {
        if self.unread_ids.is_none() {
            self.unread_touched.extend(ids.iter().cloned());
        }
        if self.mailbox_index_pending {
            return false;
        }
        let touched: HashSet<_> = ids.iter().map(String::as_str).collect();
        if self.dense_inbox() && self.update_hidden(&touched).is_err() {
            return false;
        }
        let Some(db) = &self.db else { return false };
        let ids: Vec<_> = touched.iter().map(|id| (*id).to_owned()).collect();
        let Ok(fresh) = self.list_by_ids(self.mailbox.scope(), &ids) else {
            return false;
        };
        let was_visible = self.selection_visible();
        let mut changed = false;
        let fresh_unread: HashSet<&str> = fresh
            .iter()
            .filter(|t| t.unread())
            .map(|t| t.id.as_str())
            .collect();
        if let Some(u) = &mut self.unread_ids {
            for id in &ids {
                let unread = fresh_unread.contains(id.as_str());
                changed |= if unread {
                    u.insert(id.clone())
                } else {
                    u.remove(id)
                };
            }
        }
        let members: HashSet<_> = fresh.iter().map(|row| row.id.as_str()).collect();
        let old_mark_count = self.marked.len();
        self.marked
            .retain(|id| !touched.contains(id.as_str()) || members.contains(id.as_str()));
        changed |= self.marked.len() != old_mark_count;
        if self.uses_visible_index() {
            if fresh.is_empty()
                && !self
                    .mailbox_index
                    .iter()
                    .any(|cursor| touched.contains(cursor.thread_id.as_str()))
            {
                return changed;
            }
            self.mailbox_index
                .retain(|cursor| !touched.contains(cursor.thread_id.as_str()));
            self.mailbox_index
                .extend(fresh.iter().map(ThreadSummary::cursor));
            self.mailbox_index
                .sort_by(|a, b| cursor_key(b).cmp(&cursor_key(a)));
            self.total = self.mailbox_index.len();
            let start = self
                .index_of_first()
                .unwrap_or(self.win.base)
                .min(self.total.saturating_sub(1));
            self.load_window(start, (self.win.rows.len() as u32).max(PAGE));
            self.fix_selection(was_visible);
            return true;
        }
        let idset: HashSet<&str> = ids.iter().map(String::as_str).collect();
        let fresh_by_id: HashMap<&str, &ThreadSummary> =
            fresh.iter().map(|t| (t.id.as_str(), t)).collect();
        let below = self.total.saturating_sub(self.win.end());
        let at_end = below == 0;
        let before = self.win.rows.len();
        let mut stale = Vec::new();
        self.win.rows.retain(|r| {
            if !idset.contains(r.id.as_str()) {
                return true;
            }
            match fresh_by_id.get(r.id.as_str()) {
                Some(f) if **f == *r => true,
                _ => {
                    stale.push(r.id.clone());
                    false
                }
            }
        });
        changed |= self.win.rows.len() != before;
        let present: HashSet<&str> = self.win.rows.iter().map(|r| r.id.as_str()).collect();
        let to_insert: Vec<ThreadSummary> = fresh
            .iter()
            .filter(|t| !present.contains(t.id.as_str()))
            .cloned()
            .collect();
        for t in to_insert {
            let pos = self.win.rows.partition_point(|r| key_of(r) > key_of(&t));
            let len = self.win.rows.len();
            let fits = if len == 0 || pos == 0 {
                self.win.base == 0
            } else if pos == len {
                at_end
            } else {
                true
            };
            if fits {
                self.win.rows.insert(pos, t);
                changed = true;
            }
        }
        let (hidden, above) = if self.dense_inbox() {
            let hidden = &self.snoozes.hidden;
            (
                hidden.len(),
                self.win.rows.first().map_or(0, |row| {
                    hidden.partition_point(|c| cursor_key(c) > key_of(row))
                }),
            )
        } else {
            let Ok(hidden) = self.hidden_inbox_rows() else {
                return false;
            };
            (
                hidden.len(),
                self.win.rows.first().map_or(0, |row| {
                    hidden.iter().filter(|r| key_of(r) > key_of(row)).count()
                }),
            )
        };
        if let Ok(raw) = db.count_threads(self.mailbox.scope())
            && let total = (raw as usize).saturating_sub(hidden)
            && total != self.total
        {
            self.total = total;
            changed = true;
        }
        // Threads above the window may have come or gone: its offset is its rank.
        if self.win.base > 0
            && let Some(first) = self.win.rows.first()
            && let Ok(raw) = db.thread_rank(self.mailbox.scope(), &first.cursor())
            && let rank = (raw as usize).saturating_sub(above)
            && rank != self.win.base
        {
            self.win.base = rank;
            changed = true;
        }
        // A later commit can change the total without a corresponding
        // change to this window or the rank above it. In that case the
        // hint alone cannot tell us which loaded row disappeared.
        if self.total.checked_sub(self.win.end()) != Some(below) && self.refresh_inbox_window() {
            changed = true;
        } else if changed {
            self.rows_rev += 1;
            self.dirty = true;
        }
        self.fix_selection(was_visible);
        changed
    }

    fn prune_marks(&mut self) {
        if self.marked.is_empty() {
            return;
        }
        let ids: Vec<_> = self.marked.iter().cloned().collect();
        if let Ok(rows) = self.list_by_ids(self.mailbox.scope(), &ids) {
            self.marked = rows.into_iter().map(|row| row.id).collect();
        }
    }

    fn index_of_first(&self) -> Option<usize> {
        let first = self.win.rows.first()?;
        Some(
            self.mailbox_index
                .partition_point(|cursor| cursor_key(cursor) > key_of(first)),
        )
    }

    /// Keeps the selection on its thread; falls back to the neighbour when it left the inbox.
    /// `was_visible`: the selection was inside the window before this update. Only then is a
    /// selection that fell out of it (its key moved far) reached again; one the user scrolled
    /// away from stays where it is.
    fn fix_selection(&mut self, was_visible: bool) {
        if let Some(id) = self.selected.clone() {
            if let Some(p) = self.win.pos_of(&id) {
                self.sel_hint = self.win.base + p;
                return;
            }
            if let Some(i) = self.index_of(&id) {
                if was_visible {
                    self.replace_window(i);
                    self.reveal_selection = true;
                }
                self.sel_hint = i;
                return;
            }
        }
        if self.total == 0 {
            self.selected = None;
            return;
        }
        let i = self.sel_hint.min(self.total - 1);
        self.ensure_loaded(i);
        self.selected = self.win.get(i).map(|t| t.id.clone());
        self.reveal_selection = true;
        self.dirty = true;
    }

    // ---- reader -----------------------------------------------------------

    fn enter_thread(&mut self, id: &str, mark_read: bool) -> Vec<Effect> {
        let index = self.listing_index_of(id);
        if index.is_none() {
            return vec![];
        }
        let detail = match self.thread_detail(id) {
            Ok(Some(d)) => d,
            _ => {
                self.notice = Some("thread not found".into());
                return vec![];
            }
        };
        let last = detail.messages.len().saturating_sub(1);
        let mut expanded: BTreeSet<String> = detail
            .messages
            .iter()
            .filter(|m| m.unread())
            .map(|m| m.id.clone())
            .collect();
        let unread = !expanded.is_empty();
        if let Some(m) = detail.messages.last() {
            expanded.insert(m.id.clone());
        }
        let cursor = detail
            .messages
            .iter()
            .position(|m| m.unread())
            .unwrap_or(last);
        let first = detail.messages.get(cursor).map(|m| m.id.clone());
        let last_index = index.unwrap_or(self.sel_hint);
        self.set_listing_selected(id.to_string(), last_index);
        self.reader = Some(Reader {
            detail,
            expanded,
            cursor,
            msg_rev: HashMap::new(),
            last_index,
        });
        self.pane = Pane::Reader;
        self.engine.reset();
        self.web.link_status = None;
        if self.mode == Mode::Hint {
            self.mode = Mode::Normal;
        }
        // Opening asks again for bodies that failed earlier; requests still in flight stay.
        let ids: Vec<String> = self
            .reader
            .as_ref()
            .map(|r| r.detail.messages.iter().map(|m| m.id.clone()).collect())
            .unwrap_or_default();
        // With no core a retry would fail the same way: keep the documents that already say so.
        let (owner, raw) = crate::unified::split(id);
        let retried = self.mailbox_core(owner).is_some() && self.forget_retryable(&ids);
        let mut fx = self.web_open(id, retried);
        fx.extend(self.ensure_bodies());
        // A document still on its way lands on the cursor message when it is promoted.
        if cursor > 0
            && !self.web_pending()
            && let Some(m) = first
        {
            fx.push(Effect::ScrollMessage(m));
        } else if cursor == 0 && self.web_shown() {
            // A document that was already there (prefetched, or kept from before) may sit anywhere.
            fx.push(Effect::ScrollReaderTop);
        }
        if mark_read
            && unread
            && let Some(core) = self.mailbox_core(owner)
        {
            // Keep the expansion and landing point derived from the unread snapshot.
            core.apply(vec![Op::Read { thread: raw.into() }]);
        }
        fx
    }

    /// Requests expanded messages whose body is missing, in display order, keeping at most
    /// `MAX_BODY_REQUESTS` in flight; the rest wait as `Queued` until a slot frees.
    pub(crate) fn ensure_bodies(&mut self) -> Vec<Effect> {
        let online = self
            .reader_thread_id()
            .is_some_and(|id| self.mailbox_core(crate::unified::split(id).0).is_some());
        let mut inflight = self.inflight_total();
        let Some(r) = &self.reader else {
            return vec![];
        };
        let bodies = &mut self.bodies;
        let mut fx = Vec::new();
        for m in &r.detail.messages {
            if m.body.is_some() || !r.expanded.contains(&m.id) {
                continue;
            }
            match bodies.get(&m.id) {
                Some(BodyState::Loading | BodyState::Stopped | BodyState::Failed { .. }) => {
                    continue;
                }
                Some(BodyState::Queued) | None => {}
            }
            if !online {
                bodies.insert(m.id.clone(), BodyState::Failed { offline: true });
            } else if inflight < MAX_BODY_REQUESTS {
                inflight += 1;
                bodies.insert(m.id.clone(), BodyState::Loading);
                fx.push(Effect::FetchBody(m.id.clone()));
            } else {
                bodies.insert(m.id.clone(), BodyState::Queued);
            }
        }
        fx
    }

    /// Forgets failed (not offline) requests of these messages so they are asked for again.
    fn retry_failed(&mut self, only: Option<&str>) {
        let Some(r) = &self.reader else { return };
        let mine: HashSet<&str> = r.detail.messages.iter().map(|m| m.id.as_str()).collect();
        self.bodies.retain(|id, b| {
            let failed = matches!(b, BodyState::Failed { offline: false });
            !(failed && mine.contains(id.as_str()) && only.is_none_or(|o| o == id))
        });
    }

    /// Opening a thread online: asks again for downloads that failed for another reason than being
    /// offline (those are retried on reconnect). True when something was dropped.
    fn forget_retryable(&mut self, ids: &[String]) -> bool {
        let before = self.bodies.len();
        self.bodies.retain(|id, b| {
            !(matches!(b, BodyState::Failed { offline: false }) && ids.contains(id))
        });
        self.bodies.len() != before
    }

    /// Drops what is known about requests for these messages that are not in flight (failed,
    /// stopped, queued), so they are asked for again. True when something was dropped. A request
    /// the core is still serving stays: it is real and counts against the in-flight limit.
    pub(crate) fn forget_settled(&mut self, ids: &[String]) -> bool {
        let before = self.bodies.len();
        self.bodies
            .retain(|id, b| *b == BodyState::Loading || !ids.contains(id));
        self.bodies.len() != before
    }

    /// Re-reads the open thread, keeping expansion and the message cursor by id.
    pub(crate) fn refresh_reader(&mut self) -> Vec<Effect> {
        let Some(r) = &self.reader else { return vec![] };
        let id = r.detail.summary.id.clone();
        let Ok(Some(detail)) = self.thread_detail(&id) else {
            self.attachments = None;
            self.reader = None;
            self.pane = Pane::List;
            self.engine.reset();
            self.notice = Some("thread is no longer in the mailbox".into());
            self.dirty = true;
            return vec![];
        };
        let r = self.reader.as_mut().expect("checked above");
        if r.detail == detail {
            return self.ensure_bodies();
        }
        let same_shape = r.detail.messages.len() == detail.messages.len()
            && r.detail
                .messages
                .iter()
                .zip(&detail.messages)
                .all(|(a, b)| a.id == b.id);
        let old_len = r.detail.messages.len();
        let only_appended = !same_shape
            && detail.messages.len() > old_len
            && r.detail
                .messages
                .iter()
                .zip(&detail.messages)
                .all(|(a, b)| a.id == b.id);
        let mut changed_ids = Vec::new();
        let cursor_before = r.cursor;
        let cursor_id = r.detail.messages.get(r.cursor).map(|m| m.id.clone());
        let old: HashMap<&str, &mail_core::store::StoredMessage> = r
            .detail
            .messages
            .iter()
            .map(|m| (m.id.as_str(), m))
            .collect();
        for m in &detail.messages {
            match old.get(m.id.as_str()) {
                None if m.unread() => {
                    r.expanded.insert(m.id.clone());
                }
                Some(o) if **o != *m => {
                    *r.msg_rev.entry(m.id.clone()).or_insert(0) += 1;
                    changed_ids.push(m.id.clone());
                }
                _ => {}
            }
        }
        let live: BTreeSet<&str> = detail.messages.iter().map(|m| m.id.as_str()).collect();
        r.expanded.retain(|m| live.contains(m.as_str()));
        let gone: Vec<String> = r
            .detail
            .messages
            .iter()
            .filter(|m| !live.contains(m.id.as_str()))
            .map(|m| m.id.clone())
            .collect();
        r.cursor = cursor_id
            .and_then(|c| detail.messages.iter().position(|m| m.id == c))
            .unwrap_or(0);
        let cursor_moved = r.cursor != cursor_before;
        r.detail = detail;
        self.dirty = true;
        self.forget_settled(&gone);
        let mut fx = if same_shape {
            self.web_replace_open(&changed_ids)
        } else if only_appended && let Some(e) = self.web_append_open(old_len) {
            // Earlier messages may have changed too: replace them, then add the new ones.
            let mut v = self.web_replace_open(&changed_ids);
            v.push(e);
            v
        } else {
            self.web_rebuild_open()
        };
        if self.web.enabled {
            if cursor_moved {
                fx.push(Effect::PushCursor);
            }
            fx.push(Effect::ReaderExpansion);
        }
        fx.extend(self.ensure_bodies());
        fx
    }

    fn reader_msg_id(&self) -> Option<String> {
        let r = self.reader.as_ref()?;
        r.detail.messages.get(r.cursor).map(|m| m.id.clone())
    }

    /// The open thread's listing index, or where it last was once it left the inbox.
    fn step_thread(&mut self, delta: i64) -> Vec<Effect> {
        let Some(r) = &self.reader else { return vec![] };
        let id = r.detail.summary.id.clone();
        let last = r.last_index;
        let target = match self.listing_index_of(&id) {
            Some(i) => i as i64 + delta,
            // Archived elsewhere: its neighbours closed over the gap.
            None if delta > 0 => last as i64 + delta - 1,
            None => last as i64 + delta,
        };
        if self.listing_total() == 0 {
            return vec![];
        }
        if target < 0 || target >= self.listing_total() as i64 {
            self.notice = Some(
                if delta > 0 {
                    "last thread"
                } else {
                    "first thread"
                }
                .into(),
            );
            self.dirty = true;
            return vec![];
        }
        let target = target as usize;
        self.web_set_dir(delta);
        self.ensure_loaded(target);
        let Some(t) = self.row_at(target) else {
            return vec![];
        };
        let id = t.id.clone();
        let mut fx = self.enter_thread(&id, true);
        fx.push(Effect::ScrollList(id));
        fx
    }

    // ---- command line -----------------------------------------------------

    pub(crate) fn leave_command(&mut self) -> Vec<Effect> {
        self.mode = if self.command_previous_mode == Mode::Visual && self.visual.is_some() {
            Mode::Visual
        } else {
            Mode::Normal
        };
        self.engine.reset();
        self.cmdline = rune::TextEdit::new("");
        self.command_labels.clear();
        self.completion_choice = None;
        vec![Effect::Blur]
    }

    pub(crate) fn set_keymap(&mut self, preset: Preset) {
        if self.writing.editor.is_some() || self.writing.decision.is_some() {
            return;
        }
        match Keymap::build(preset, &self.user_keys) {
            Ok(km) => {
                self.engine.set_keymap(km);
                self.preset = preset;
                if preset == Preset::Gmail {
                    self.visual = None;
                    if self.mode == Mode::Visual {
                        self.mode = Mode::Normal;
                    }
                }
                self.notice = Some(format!("keymap: {preset}"));
            }
            Err(e) => self.notice = Some(format!("keys.toml: {e}")),
        }
        self.dirty = true;
    }

    pub fn run_command(&mut self, line: &str) -> Vec<Effect> {
        if self.account.blocks_mail() {
            return vec![];
        }
        if let Some(name) = direct_view_name(line) {
            return self.direct_view(name);
        }
        #[cfg(any(debug_assertions, feature = "tooling"))]
        if line.trim() == "fixture-new-mail" {
            return self.fixture_new_mail();
        }
        #[cfg(any(debug_assertions, feature = "tooling"))]
        if line.trim() == "fixture-remote-result"
            && self.sync == Sync::Local
            && std::env::var_os("RUNE_MAIL_DB").is_some()
        {
            return self.fixture_remote_result();
        }
        match parse_command(line) {
            Ok(Command::SetKeymap(p)) => {
                self.set_keymap(p);
                vec![]
            }
            Ok(Command::Quit) if self.writing.editor.is_some() => self.close_composer(),
            Ok(Command::Quit) => vec![Effect::Quit],
            Ok(Command::Run(a)) => self.apply_action(a, 1, false),
            Ok(Command::Search(query)) => self.submit_search(&query),
            Ok(Command::Label(_) | Command::Move(_))
                if self.writing.editor.is_some() || self.writing.drafts =>
            {
                vec![]
            }
            Ok(Command::Label(name)) => self.command_label(&name, Pick::AddLabel),
            Ok(Command::Move(name)) => self.command_label(&name, Pick::MoveToLabel),
            Err(e) => {
                self.notice = Some(e.to_string());
                vec![]
            }
        }
    }

    // ---- acting on mail (M2) ------------------------------------------

    /// Which threads a triage action acts on: the reader's open thread, the
    /// visual range, the marked set, or the selection plus `count - 1` below
    /// it (`3a` = this thread and the next two).
    fn triage_targets(&self, count: u32) -> Vec<String> {
        if self.pane == Pane::Reader {
            return self
                .reader
                .as_ref()
                .filter(|reader| self.listing_index_of(&reader.detail.summary.id).is_some())
                .map(|r| vec![r.detail.summary.id.clone()])
                .unwrap_or_default();
        }
        if self.mode == Mode::Visual {
            return self.visual_range();
        }
        if !self.listing_marked().is_empty() {
            let mut found: Vec<(usize, String)> = self
                .listing_marked()
                .iter()
                .filter_map(|id| self.listing_index_of(id).map(|i| (i, id.clone())))
                .collect();
            found.sort();
            return found.into_iter().map(|(_, id)| id).collect();
        }
        let Some(selected) = self.listing_selected() else {
            return vec![];
        };
        let count = count.max(1);
        if let Some(results) = &self.search.results {
            return self
                .listing_index_of(selected)
                .into_iter()
                .flat_map(|start| results.hits.iter().skip(start).take(count as usize))
                .map(|hit| hit.thread.id.clone())
                .collect();
        }
        if self.uses_visible_index() {
            return self
                .index_of(selected)
                .into_iter()
                .flat_map(|start| self.mailbox_index.iter().skip(start).take(count as usize))
                .map(|cursor| cursor.thread_id.clone())
                .collect();
        }
        if let Some(start) = self.win.pos_of(selected) {
            let end = start.saturating_add(count as usize);
            if end <= self.win.rows.len() {
                return self.win.rows[start..end]
                    .iter()
                    .map(|t| t.id.clone())
                    .collect();
            }
        }
        self.db
            .as_ref()
            .and_then(|db| {
                db.thread_ids_from(
                    self.mailbox.scope(),
                    selected,
                    count.saturating_add(self.snoozes.deadlines.len() as u32),
                )
                .ok()
                .map(|mut ids| {
                    ids.retain(|id| self.in_snooze_scope(id));
                    ids.truncate(count as usize);
                    ids
                })
            })
            .unwrap_or_default()
    }

    /// Every thread between the visual anchor and the head, by listing index.
    fn visual_range(&self) -> Vec<String> {
        if let Some(results) = &self.search.results {
            return self.visual_bounds().map_or_else(Vec::new, |(start, end)| {
                results.hits[start..=end]
                    .iter()
                    .map(|hit| hit.thread.id.clone())
                    .collect()
            });
        }
        if self.uses_visible_index() {
            return self.visual_bounds().map_or_else(Vec::new, |(start, end)| {
                self.mailbox_index[start..=end]
                    .iter()
                    .map(|cursor| cursor.thread_id.clone())
                    .collect()
            });
        }
        let Some((visual, selected)) = self.visual.as_ref().zip(self.selected.as_ref()) else {
            return vec![];
        };
        if let (Some(a), Some(b)) = (self.win.pos_of(&visual.anchor), self.win.pos_of(selected)) {
            return self.win.rows[a.min(b)..=a.max(b)]
                .iter()
                .map(|t| t.id.clone())
                .collect();
        }
        if let Some(ids) = self.db.as_ref().and_then(|db| {
            db.thread_ids_between(self.mailbox.scope(), &visual.anchor, selected)
                .ok()
        }) && !ids.is_empty()
        {
            return ids
                .into_iter()
                .filter(|id| self.in_snooze_scope(id))
                .collect();
        }
        // The anchor left the inbox: use the head alone.
        vec![selected.clone()]
    }

    /// Whether any message of the thread carries `label`. The open reader's
    /// detail answers without a query; otherwise one store read per target
    /// (summaries carry no labels).
    fn thread_has_label(&self, id: &str, label: &str) -> bool {
        if let Some(r) = &self.reader
            && r.detail.summary.id == id
        {
            return r
                .detail
                .messages
                .iter()
                .any(|m| m.labels.iter().any(|l| l == label));
        }
        self.thread_detail(id).ok().flatten().is_some_and(|t| {
            t.messages
                .iter()
                .any(|m| m.labels.iter().any(|l| l == label))
        })
    }

    fn thread_unread(&self, id: &str) -> bool {
        if self.mailbox == MailboxView::Inbox
            && let Some(r) = &self.reader
            && r.detail.summary.id == id
        {
            return r.detail.summary.unread();
        }
        if let Some(results) = &self.search.results {
            return results
                .hits
                .iter()
                .find(|hit| hit.thread.id == id)
                .is_some_and(|hit| hit.thread.unread());
        }
        if let Some(p) = self.win.pos_of(id) {
            return self.win.rows[p].unread();
        }
        self.list_by_ids(self.mailbox.scope(), &[id.to_string()])
            .ok()
            .and_then(|rows| rows.first().map(ThreadSummary::unread))
            .unwrap_or(false)
    }

    fn record_apply(
        &mut self,
        group: GroupId,
        routes: Vec<(String, GroupId)>,
        verb: &'static str,
        infinitive: &'static str,
        threads: usize,
    ) {
        let action = Toast {
            group,
            routes,
            verb,
            infinitive,
            threads,
            at_ms: self.now_ms,
        };
        self.toast = Some(action.clone());
        if self.undo_history.len() == UNDO_HISTORY_LIMIT {
            self.undo_history.pop_front();
        }
        self.undo_history.push_back(action);
        self.end_triage_selection();
        self.dirty = true;
    }

    /// A visual action consumed its range; marked threads were just acted on.
    fn end_triage_selection(&mut self) {
        if self.mode == Mode::Visual {
            self.visual = None;
            self.mode = Mode::Normal;
            self.engine.reset();
        } else if self.pane == Pane::List {
            self.listing_marked_mut().clear();
        }
    }

    /// After archive/trash/spam/move in the reader: open the next thread
    /// (Gmail's auto-advance; the prefetched neighbour makes it instant); at
    /// the end of the list, go back to it.
    fn advance_reader(&mut self) -> Vec<Effect> {
        let Some(r) = &self.reader else {
            return vec![];
        };
        let id = r.detail.summary.id.clone();
        let target = match self.listing_index_of(&id) {
            Some(i) => i as i64 + 1,
            // Archived elsewhere already: step from where it sat.
            None => r.last_index as i64 + 1,
        };
        if self.listing_total() == 0 || target >= self.listing_total() as i64 {
            self.pane = Pane::List;
            self.reader = None;
            self.engine.reset();
            let mut fx: Vec<Effect> = self
                .listing_selected()
                .map(str::to_owned)
                .map(Effect::ScrollList)
                .into_iter()
                .collect();
            fx.extend(self.web_close());
            return fx;
        }
        self.web_set_dir(1);
        let target = target as usize;
        self.ensure_loaded(target);
        let Some(t) = self.row_at(target) else {
            return vec![];
        };
        let id = t.id.clone();
        let mut fx = self.enter_thread(&id, false);
        fx.push(Effect::ScrollList(id));
        fx
    }

    fn triage(&mut self, what: What, count: u32) -> Vec<Effect> {
        let targets = self.triage_targets(count);
        if targets.is_empty() {
            self.notice = Some("nothing selected".into());
            return vec![];
        }
        let (ops, verb, infinitive) = build_ops(self, what, &targets);
        if !self.apply_mailbox_ops(ops, verb, infinitive, targets.len()) {
            return vec![];
        }
        if self.pane == Pane::Reader && matches!(what, What::Archive | What::Trash | What::Spam) {
            return self.advance_reader();
        }
        vec![]
    }

    fn apply_mailbox_ops(
        &mut self,
        ops: Vec<Op>,
        verb: &'static str,
        infinitive: &'static str,
        threads: usize,
    ) -> bool {
        if !self.unified.enabled {
            let Some(core) = &self.core else {
                self.notice = Some("actions unavailable offline".into());
                self.dirty = true;
                return false;
            };
            let group = core.apply(ops);
            self.record_apply(group, vec![], verb, infinitive, threads);
            return true;
        }
        let mut batches = std::collections::BTreeMap::<_, Vec<Op>>::new();
        for mut op in ops {
            let thread = crate::unified::operation_thread(&mut op);
            let (owner, raw) = crate::unified::split(thread);
            let Some(owner) = owner.map(str::to_owned) else {
                return false;
            };
            *thread = raw.into();
            batches.entry(owner).or_default().push(op);
        }
        let mut ready = Vec::new();
        for (owner, ops) in batches {
            let Some(core) = self.mailbox_core(Some(&owner)).cloned() else {
                self.notice = Some(format!("Reconnect {owner} to act on this selection"));
                self.dirty = true;
                return false;
            };
            ready.push((owner, core, ops));
        }
        self.unified.operation = self.unified.operation.wrapping_add(1);
        let routes = ready
            .into_iter()
            .map(|(owner, core, ops)| (owner, core.apply(ops)))
            .collect();
        self.record_apply(
            GroupId(self.unified.operation),
            routes,
            verb,
            infinitive,
            threads,
        );
        true
    }

    fn enter_visual(&mut self) -> Vec<Effect> {
        if let Some(id) = self.listing_selected().map(str::to_owned) {
            self.visual = Some(Visual { anchor: id });
            self.mode = Mode::Visual;
            self.engine.reset();
            self.dirty = true;
        }
        vec![]
    }

    fn toggle_mark(&mut self) -> Vec<Effect> {
        if let Some(id) = self.listing_selected().map(str::to_owned) {
            let marked = self.listing_marked_mut();
            if !marked.remove(&id) {
                marked.insert(id);
            }
        }
        self.dirty = true;
        vec![]
    }

    fn undo_last(&mut self) -> Vec<Effect> {
        let single_core = if self.unified.enabled {
            None
        } else {
            let Some(core) = &self.core else {
                self.notice = Some("actions unavailable offline".into());
                return vec![];
            };
            Some(core)
        };
        self.undo_history
            .retain(|action| self.now_ms.saturating_sub(action.at_ms) <= UNDO_WINDOW_MS);
        let Some(action) = self.undo_history.pop_back() else {
            self.notice = Some("nothing to undo".into());
            return vec![];
        };
        if self.unified.enabled {
            let mut ready = Vec::new();
            for (owner, group) in &action.routes {
                let Some(core) = self.mailbox_core(Some(owner)).cloned() else {
                    self.notice = Some(format!("Reconnect {owner} to undo"));
                    self.undo_history.push_back(action);
                    return vec![];
                };
                ready.push((owner.clone(), *group, core));
            }
            if self.undo_groups.len() == UNDO_HISTORY_LIMIT {
                self.undo_groups.pop_front();
            }
            self.undo_groups.push_back(action.group);
            for (owner, group, core) in ready {
                if self.unified.inverses.len() == UNDO_HISTORY_LIMIT {
                    self.unified.inverses.pop_front();
                }
                self.unified
                    .inverses
                    .push_back((owner, core.undo(group), action.group));
            }
            self.toast = None;
            self.dirty = true;
            return vec![];
        }
        let core = single_core.expect("checked before reading undo history");
        // Apply and undo reach the same core command queue in order. A
        // read-only eligibility check here can race the initial commit.
        let inverse = core.undo(action.group);
        if self.undo_groups.len() == UNDO_HISTORY_LIMIT {
            self.undo_groups.pop_front();
        }
        self.undo_groups.push_back(inverse);
        self.toast = None;
        self.dirty = true;
        vec![]
    }

    /// The account's pickable labels: user labels plus STARRED and IMPORTANT.
    fn load_labels(&self, owner: Option<&str>) -> Vec<(String, String)> {
        let Some(db) = self.mailbox_store(owner) else {
            return vec![];
        };
        let Ok(labels) = db.labels() else {
            return vec![];
        };
        labels
            .into_iter()
            .filter(|l| l.kind == "user" || l.id == "STARRED" || l.id == "IMPORTANT")
            .map(|l| (l.id, l.name))
            .collect()
    }

    /// Opens the picker for `pick` over the current triage targets.
    fn open_picker(&mut self, pick: Pick, count: u32) -> Vec<Effect> {
        let targets = self.triage_targets(count);
        if targets.is_empty() {
            self.notice = Some("nothing selected".into());
            return vec![];
        }
        let owner = crate::unified::split(&targets[0]).0;
        if targets
            .iter()
            .any(|id| crate::unified::split(id).0 != owner)
        {
            self.notice = Some("Select threads from one account to apply a label".into());
            return vec![];
        }
        let labels = self.load_labels(owner);
        if labels.is_empty() {
            self.notice = Some("no labels in this account yet".into());
            return vec![];
        }
        if self.mode == Mode::Visual {
            self.visual = None;
        }
        self.mode = Mode::Insert;
        self.engine.reset();
        self.picker = Some(Picker {
            pick,
            targets: targets.into(),
            filter: rune::TextEdit::new(""),
            labels,
        });
        self.dirty = true;
        vec![Effect::FocusPicker]
    }

    fn close_picker(&mut self) -> Vec<Effect> {
        self.picker = None;
        self.mode = Mode::Normal;
        self.engine.reset();
        vec![Effect::Blur]
    }

    /// Modal dismissal or focus loss: close without applying anything.
    pub fn picker_cancel(&mut self) {
        if self.picker.take().is_some() {
            self.mode = Mode::Normal;
            self.engine.reset();
            self.dirty = true;
        }
    }

    /// Clicking a picker row applies that label (Enter applies the best match).
    pub fn picker_choose(&mut self, label: &str, targets: &[String], pick: Pick) -> Vec<Effect> {
        let mut fx = self.close_picker();
        fx.extend(self.apply_label(targets, label, pick));
        fx
    }

    /// Enter in the picker: apply the best match to the picker's targets.
    fn confirm_picker(&mut self) -> Vec<Effect> {
        let Some(p) = self.picker.take() else {
            return vec![Effect::Blur];
        };
        self.mode = Mode::Normal;
        self.engine.reset();
        let mut fx = vec![Effect::Blur];
        let filter = p.filter.text.clone();
        let best = picker_matches(&p.labels, &filter)
            .first()
            .map(|(id, _)| id.clone());
        let Some(label) = best else {
            self.notice = Some("no label matches".into());
            return fx;
        };
        fx.extend(self.apply_label(&p.targets, &label, p.pick));
        fx
    }

    /// Applies the picked label to fixed targets: add it, and for a move also
    /// archive. One undo group.
    fn apply_label(&mut self, targets: &[String], label: &str, pick: Pick) -> Vec<Effect> {
        let targets: Vec<_> = targets
            .iter()
            .filter(|id| self.listing_index_of(id).is_some())
            .collect();
        if targets.is_empty() {
            self.notice = Some("nothing selected".into());
            return vec![];
        }
        let mut ops: Vec<Op> = targets
            .iter()
            .map(|t| Op::AddLabel {
                thread: (*t).clone(),
                label: label.to_string(),
            })
            .collect();
        let (verb, infinitive) = match pick {
            Pick::AddLabel => ("Labeled", "label"),
            Pick::MoveToLabel => {
                ops.extend(targets.iter().map(|t| Op::Archive {
                    thread: (*t).clone(),
                }));
                ("Moved", "move")
            }
        };
        if !self.apply_mailbox_ops(ops, verb, infinitive, targets.len()) {
            return vec![];
        }
        if pick == Pick::MoveToLabel && self.pane == Pane::Reader {
            return self.advance_reader();
        }
        vec![]
    }

    /// `:label Work` / `:move Work`: the command-line form of the picker.
    fn command_label(&mut self, name: &str, pick: Pick) -> Vec<Effect> {
        let targets = self.triage_targets(1);
        let Some(first) = targets.first() else {
            self.notice = Some("nothing selected".into());
            return vec![];
        };
        let owner = crate::unified::split(first).0;
        if targets
            .iter()
            .any(|id| crate::unified::split(id).0 != owner)
        {
            self.notice = Some("Select threads from one account to apply a label".into());
            return vec![];
        }
        let labels = self.load_labels(owner);
        let found = labels
            .iter()
            .find(|(_, n)| n.eq_ignore_ascii_case(name.trim()))
            .cloned();
        let Some((label, _)) = found else {
            self.notice = Some(format!("no label {name:?}"));
            return vec![];
        };
        self.apply_label(&targets, &label, pick)
    }

    /// Test scaffolding for headless scripts: simulates the core announcing new mail. Offline
    /// mode with an explicit `RUNE_MAIL_DB` only, never the default (real) database.
    #[cfg(any(debug_assertions, feature = "tooling"))]
    fn fixture_new_mail(&mut self) -> Vec<Effect> {
        let explicit = std::env::var_os("RUNE_MAIL_DB").is_some();
        let Some(path) = self
            .db_path
            .clone()
            .filter(|_| explicit && self.core.is_none())
        else {
            self.notice = Some("fixture-new-mail needs offline mode and RUNE_MAIL_DB".into());
            return vec![];
        };
        if let Some(writer) = &self.local_drafts {
            writer.update_store(|store| {
                crate::fixture::add_new_mail_to_store(store, now_ms()).map(|id| {
                    Event::ThreadsChanged {
                        ids: vec![id],
                        full_reload: false,
                    }
                })
            });
            return vec![];
        }
        match crate::fixture::add_new_mail(&path, now_ms()) {
            Ok(id) => self.apply_event(Event::ThreadsChanged {
                ids: vec![id],
                full_reload: false,
            }),
            Err(e) => {
                self.notice = Some(e.to_string());
                vec![]
            }
        }
    }

    // ---- events -----------------------------------------------------------

    pub fn apply_event(&mut self, ev: Event) -> Vec<Effect> {
        self.apply_events(vec![ev])
    }

    /// One drained batch: every event updates state first, then the open thread is re-read at
    /// most once.
    pub fn apply_events(&mut self, events: Vec<Event>) -> Vec<Effect> {
        self.now_ms = now_ms();
        let visible = if self.uses_inbox_slots()
            && !self.writing.drafts
            && events
                .iter()
                .any(|event| matches!(event, Event::ThreadsChanged { .. }))
        {
            self.visible_rows
                .clone()
                .filter_map(|index| self.win.get(index).map(|row| (index, row.cursor())))
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let selected_was_visible = visible
            .iter()
            .any(|(_, row)| self.selected.as_deref() == Some(row.thread_id.as_str()));
        let mut stale = false;
        let mut retry_offline = false;
        let mut web_fx: Vec<Effect> = Vec::new();
        let mut body_done = false;
        let mut search_changed = false;
        for ev in events {
            match ev {
                Event::ThreadsChanged { ids, full_reload } => {
                    search_changed = true;
                    web_fx.extend(self.refresh_remote_search(&ids, full_reload));
                    if full_reload {
                        self.reload_list();
                    } else {
                        self.patch_rows(&ids);
                    }
                    if let Some(r) = &self.reader {
                        stale |= full_reload || ids.contains(&r.detail.summary.id);
                    }
                    self.web_threads_changed(&ids, full_reload);
                }
                Event::RemoteSearchFinished {
                    generation,
                    ids,
                    failed,
                } => {
                    web_fx.extend(self.complete_remote_search(generation, ids, failed));
                }
                Event::BodyReady(id) => {
                    body_done = true;
                    search_changed = true;
                    web_fx.extend(self.compose_body_event(&id, true));
                    self.bodies.remove(&id);
                    web_fx.extend(self.web_body_event(&id));
                    if let Some(r) = &self.reader
                        && r.detail.messages.iter().any(|m| m.id == id)
                    {
                        stale = true;
                    }
                }
                Event::BodyFailed { id, offline } => {
                    body_done = true;
                    web_fx.extend(self.compose_body_event(&id, false));
                    self.bodies
                        .insert(id.clone(), BodyState::Failed { offline });
                    web_fx.extend(self.web_body_event(&id));
                    if let Some(r) = &mut self.reader
                        && r.detail.messages.iter().any(|m| m.id == id)
                    {
                        *r.msg_rev.entry(id.clone()).or_insert(0) += 1;
                        stale = true;
                        self.dirty = true;
                        web_fx.extend(self.web_replace_open(&[id]));
                    }
                }
                Event::SyncState(_) if self.account.authorization_expired() => {}
                Event::SyncState(s) => {
                    let new = match s {
                        SyncState::Idle => Sync::Idle,
                        SyncState::Syncing { .. } => Sync::Syncing,
                        SyncState::Offline => Sync::Offline,
                        SyncState::Error(e) => {
                            Sync::Error(if self.account.phase == crate::account::Phase::Unmanaged {
                                e
                            } else {
                                "Gmail sync failed".into()
                            })
                        }
                    };
                    retry_offline |=
                        self.sync == Sync::Offline && matches!(new, Sync::Idle | Sync::Syncing);
                    if new == Sync::Offline {
                        web_fx.extend(self.fail_pending_remote_search());
                    }
                    if self.sync != new {
                        self.sync = new;
                        self.dirty = true;
                    }
                }
                // An optimistic op failed permanently and was reverted: the
                // notice names the action, the toast goes away, and the
                // thread reappears through the ThreadsChanged before it.
                Event::OpFailed {
                    group,
                    thread: _,
                    reason,
                } => {
                    let msg = if self.undo_groups.contains(&group) {
                        format!("Could not undo: {reason}")
                    } else if let Some(action) = self.undo_history.iter().find(|t| t.group == group)
                    {
                        format!("Could not {}: {reason}", action.infinitive)
                    } else {
                        format!("Action failed: {reason}")
                    };
                    let undoable = if self.unified.enabled {
                        self.undo_history
                            .iter()
                            .find(|action| action.group == group)
                            .is_some_and(|action| {
                                action.routes.iter().any(|(owner, group)| {
                                    self.mailbox_store(Some(owner))
                                        .is_some_and(|db| db.undoable(group.0))
                                })
                            })
                    } else {
                        self.db.as_ref().is_some_and(|db| db.undoable(group.0))
                    };
                    if !undoable {
                        self.undo_history.retain(|action| action.group != group);
                    }
                    if self.toast.as_ref().is_some_and(|t| t.group == group) {
                        self.toast = None;
                    }
                    self.notice = Some(msg);
                    self.dirty = true;
                }
                // The answer to `undo`: on ok the toast is already gone
                // (dropped when the key was pressed); !ok means there was
                // nothing to undo or the window expired.
                Event::Undone { group, ok } => {
                    if !ok && self.toast.as_ref().is_some_and(|t| t.group == group) {
                        self.toast = None;
                    }
                    if !ok && self.notice.is_none() {
                        self.notice = Some("nothing to undo".into());
                        self.dirty = true;
                    }
                }
                e @ (Event::DraftsChanged
                | Event::SendQueued { .. }
                | Event::Sent { .. }
                | Event::SendFailed { .. }) => web_fx.extend(self.writing_event(e)),
                Event::OpsPending(n) => {
                    if self.ops_pending != n {
                        self.ops_pending = n;
                        self.dirty = true;
                    }
                }
                Event::AuthRequired => {
                    self.account_expired();
                    web_fx.extend(self.fail_pending_remote_search());
                    self.sync = Sync::SignedOut;
                    self.dirty = true;
                }
                Event::NewInboxMail(_) => {}
                Event::Stopped => {
                    web_fx.extend(self.fail_pending_remote_search());
                    self.core = None;
                    // Nothing will answer: every request in flight or waiting ends, whoever asked.
                    let mut ended = Vec::new();
                    for (id, b) in &mut self.bodies {
                        if matches!(b, BodyState::Loading | BodyState::Queued) {
                            *b = BodyState::Stopped;
                            ended.push(id.clone());
                        }
                    }
                    ended.sort();
                    if let Some(r) = &mut self.reader {
                        for id in &ended {
                            if r.detail.messages.iter().any(|m| m.id == *id) {
                                *r.msg_rev.entry(id.clone()).or_insert(0) += 1;
                                self.dirty = true;
                            }
                        }
                    }
                    web_fx.extend(self.web_replace_open(&ended));
                    for id in &ended {
                        web_fx.extend(self.web_body_event(id));
                    }
                }
            }
        }
        let mut fx = Vec::new();
        // A replaced window would otherwise scroll back to where the list view still was.
        if std::mem::take(&mut self.reveal_selection)
            && self.search.results.is_none()
            && let Some(id) = self.selected.clone()
        {
            fx.push(Effect::ScrollList(id));
        } else if !visible.is_empty() {
            // Use an unchanged visible thread to keep the viewport in place when rows
            // shift. A thread whose date moved should not pull the viewport along.
            let delta = visible
                .into_iter()
                .find_map(|(before, anchor)| {
                    let i = self.win.pos_of(&anchor.thread_id)?;
                    (self.win.rows[i].last_date == anchor.last_date)
                        .then_some((self.win.base + i) as i64 - before as i64)
                })
                .unwrap_or(0);
            let start = self
                .visible_rows
                .start
                .saturating_add_signed(delta as isize);
            let end = self.visible_rows.end.saturating_add_signed(delta as isize);
            if selected_was_visible
                && let Some(id) = self.selected.clone()
                && let Some(index) = self.index_of(&id)
                && !(start..end).contains(&index)
            {
                fx.push(Effect::ScrollList(id));
            } else if delta != 0 {
                self.visible_rows = start..end;
                fx.push(Effect::ShiftListRows(delta));
            }
        }
        if retry_offline {
            let cleared: Vec<String> = self
                .bodies
                .iter()
                .filter(|(_, b)| matches!(b, BodyState::Failed { offline: true }))
                .map(|(id, _)| id.clone())
                .collect();
            for id in &cleared {
                self.bodies.remove(id);
            }
            if let Some(r) = &mut self.reader {
                for id in &cleared {
                    if r.detail.messages.iter().any(|m| m.id == *id) {
                        *r.msg_rev.entry(id.clone()).or_insert(0) += 1;
                        stale = true;
                    }
                }
            }
            // Hidden documents that show the failure are rebuilt when next wanted.
            self.web_invalidate_hidden(&cleared);
            web_fx.extend(self.web_replace_open(&cleared));
        }
        if stale {
            fx.extend(self.refresh_reader());
        } else if body_done {
            // A request that finished frees a slot for what the reader is still waiting to ask.
            fx.extend(self.ensure_bodies());
        }
        fx.extend(web_fx);
        let reader_index = self.reader_thread_id().and_then(|id| {
            if self.search.results.is_some() {
                self.listing_index_of(id)
            } else {
                self.win.pos_of(id).map(|pos| self.win.base + pos)
            }
        });
        if let Some(index) = reader_index
            && let Some(reader) = &mut self.reader
        {
            reader.last_index = index;
        }
        if search_changed {
            fx.extend(self.refresh_search());
        }
        fx
    }

    // ---- actions ----------------------------------------------------------

    pub fn apply_action(&mut self, action: Action, count: u32, repeat: bool) -> Vec<Effect> {
        if self.account.blocks_mail() {
            return vec![];
        }
        if action == Action::Help {
            return self.toggle_help(repeat);
        }
        self.writing.reply_request = None;
        self.writing.forwarding = None;
        self.notice = None;
        self.web.link_status = None;
        if repeat && is_destructive(action) {
            return vec![];
        }
        let n = count.max(1) as i64;
        if let Some(fx) = self.draft_action(action, n) {
            return fx;
        }
        let reader = self.pane == Pane::Reader;
        let vp_rows = (self.list_h.get() / self.settings.density.row_height())
            .floor()
            .max(2.0) as i64;
        let vp = self.reader_h.get();
        match action {
            Action::MoveDown if !reader => self.move_selection(n),
            Action::MoveUp if !reader => self.move_selection(-n),
            Action::HalfPageDown if !reader => self.move_selection(n * (vp_rows / 2).max(1)),
            Action::HalfPageUp if !reader => self.move_selection(-n * (vp_rows / 2).max(1)),
            Action::PageDown if !reader => self.move_selection(n * (vp_rows - 1).max(1)),
            Action::PageUp if !reader => self.move_selection(-n * (vp_rows - 1).max(1)),
            Action::Top if !reader => self.select_at(0),
            Action::Bottom if !reader => self.select_at(self.listing_total().saturating_sub(1)),
            Action::OpenThread if !reader => match self.listing_selected().map(str::to_owned) {
                Some(id) => {
                    self.web.dir = 1;
                    self.enter_thread(&id, true)
                }
                None => vec![],
            },
            Action::Attachments if reader => {
                if !repeat {
                    self.open_attachments();
                }
                vec![]
            }
            Action::LinkHints if reader => self.start_hints(),
            Action::ScrollDown if reader => vec![Effect::ScrollReaderBy(n as f32 * LINE_STEP)],
            Action::ScrollUp if reader => vec![Effect::ScrollReaderBy(-(n as f32) * LINE_STEP)],
            Action::HalfPageDown if reader => vec![Effect::ScrollReaderBy(n as f32 * vp / 2.0)],
            Action::HalfPageUp if reader => vec![Effect::ScrollReaderBy(-(n as f32) * vp / 2.0)],
            Action::PageDown if reader => vec![Effect::ScrollReaderBy(n as f32 * vp * 0.9)],
            Action::PageUp if reader => vec![Effect::ScrollReaderBy(-(n as f32) * vp * 0.9)],
            Action::Top if reader => vec![Effect::ScrollReaderTop],
            Action::Bottom if reader => vec![Effect::ScrollReaderBottom],
            Action::Snooze if !repeat => self.toggle_snooze(),
            Action::GoSnoozed => self.show_mailbox(MailboxView::Snoozed),
            Action::GoInbox => self.show_mailbox(MailboxView::Inbox),
            Action::GoStarred => self.show_mailbox(MailboxView::Starred),
            Action::GoSent => self.show_mailbox(MailboxView::Sent),
            Action::GoAllMail => self.show_mailbox(MailboxView::AllMail),
            Action::GoLabel => self.open_palette(crate::palette::Source::Labels),
            Action::Palette => self.open_palette(crate::palette::Source::Palette),
            Action::BackToList if reader => {
                self.pane = Pane::List;
                self.reader = None;
                self.engine.reset();
                let mut fx: Vec<Effect> = self
                    .listing_selected()
                    .map(str::to_owned)
                    .map(Effect::ScrollList)
                    .into_iter()
                    .collect();
                fx.extend(self.web_close());
                fx
            }
            Action::NextThread if reader => self.step_thread(n),
            Action::PrevThread if reader => self.step_thread(-n),
            Action::NextMessage | Action::PrevMessage if reader => {
                let delta = if action == Action::NextMessage { n } else { -n };
                if let Some(r) = &mut self.reader {
                    let last = r.detail.messages.len().saturating_sub(1) as i64;
                    r.cursor = (r.cursor as i64 + delta).clamp(0, last) as usize;
                }
                let mut fx = vec![Effect::PushCursor];
                fx.extend(self.reader_msg_id().map(Effect::ScrollMessage));
                fx
            }
            Action::ToggleMessage if reader => {
                if let (Some(id), Some(r)) = (self.reader_msg_id(), &mut self.reader)
                    && !r.expanded.remove(&id)
                {
                    r.expanded.insert(id.clone());
                    self.retry_failed(Some(&id));
                }
                let mut fx = vec![Effect::ReaderExpansion];
                fx.extend(self.ensure_bodies());
                fx
            }
            Action::ExpandAll | Action::CollapseAll if reader => {
                let all = action == Action::ExpandAll;
                let cur = self.reader_msg_id();
                if let Some(r) = &mut self.reader {
                    r.expanded = if all {
                        r.detail.messages.iter().map(|m| m.id.clone()).collect()
                    } else {
                        cur.into_iter().collect()
                    };
                }
                if all {
                    self.retry_failed(None);
                }
                let mut fx = vec![Effect::ReaderExpansion];
                fx.extend(self.ensure_bodies());
                fx
            }
            Action::CommandLine if matches!(self.mode, Mode::Normal | Mode::Visual) => {
                self.command_previous_mode = self.mode;
                self.mode = Mode::Command;
                self.engine.reset();
                self.cmdline = rune::TextEdit::new("");
                self.command_labels = if self.writing.editor.is_none() {
                    self.navigation_labels()
                } else {
                    vec![]
                };
                self.completion_choice = None;
                vec![Effect::FocusCmdline]
            }
            Action::ExitMode => {
                if self.picker.is_some() {
                    self.close_picker()
                } else if self.mode == Mode::Command {
                    self.leave_command()
                } else if self.mode == Mode::Hint {
                    self.leave_hints()
                } else if self.mode == Mode::Visual {
                    // cancel the selection: nothing was applied
                    self.visual = None;
                    self.mode = Mode::Normal;
                    self.engine.reset();
                    self.dirty = true;
                    vec![]
                } else {
                    self.close_help()
                }
            }
            Action::Confirm if self.mode == Mode::Command && repeat => vec![],
            Action::Confirm if self.mode == Mode::Command => {
                let line = self.cmdline.text.clone();
                let completion = if self.completion_selected().is_some()
                    || (direct_view_name(&line).is_none()
                        && matches!(parse_command(&line), Err(keymap::Error::UnknownCommand(_))))
                {
                    self.completion_target()
                } else {
                    None
                };
                let mut fx = self.leave_command();
                if let Some(target) = completion {
                    fx.extend(self.run_completion(target));
                } else {
                    fx.extend(self.run_command(&line));
                }
                fx
            }
            Action::Archive => self.triage(What::Archive, count),
            Action::Trash => self.triage(What::Trash, count),
            Action::Spam => self.triage(What::Spam, count),
            Action::Star => self.triage(What::Star, count),
            Action::ToggleRead => self.triage(What::ToggleRead, count),
            Action::MarkRead => self.triage(What::Read, count),
            Action::MarkUnread => self.triage(What::Unread, count),
            Action::Label => self.open_picker(Pick::AddLabel, count),
            Action::Move => self.open_picker(Pick::MoveToLabel, count),
            Action::MarkThread if !reader => self.toggle_mark(),
            Action::VisualSelect if !reader && self.mode == Mode::Normal => self.enter_visual(),
            Action::Compose | Action::Reply | Action::ReplyAll | Action::Forward => {
                self.compose(action)
            }
            Action::GoDrafts => self.show_drafts(),
            Action::Search => self.open_search(),
            Action::SaveSearch | Action::SavedSearches if !repeat => {
                self.open_saved_searches(action == Action::SaveSearch)
            }
            Action::Undo if self.undo_send() => vec![],
            Action::Undo => self.undo_last(),
            _ => {
                self.notice = Some(format!(
                    "{}: unavailable here",
                    action.name().replace('_', " ")
                ));
                vec![]
            }
        }
    }

    /// A click on a row: opens that thread in either pane.
    pub fn click_thread(&mut self, id: &str) -> Vec<Effect> {
        if self.account.blocks_mail()
            || self.snoozes.dialog.is_some()
            || self.search.saved.is_some()
            || self.attachments.is_some()
            || self.listing_index_of(id).is_none()
            || self.palette.is_some()
        {
            return vec![];
        }
        self.cancel_search_prompt();
        self.writing.reply_request = None;
        self.writing.forwarding = None;
        self.notice = None;
        let mut fx = self.close_composer();
        if self.writing.editor.is_none() {
            self.writing.drafts = false;
            fx.extend(self.enter_thread(id, true));
        }
        fx
    }

    /// Runs one key through the engine. Returns whether the key is consumed.
    pub fn handle_key(&mut self, key: Key, at_ms: u64, repeat: bool) -> (bool, Vec<Effect>) {
        self.now_ms = now_ms();
        let choosing_account = self
            .palette
            .as_ref()
            .is_some_and(|palette| palette.source == crate::palette::Source::Accounts);
        if self.account.phase == crate::account::Phase::SignedOut
            && key.mods()
                == (keymap::Mods {
                    cmd: true,
                    ..Default::default()
                })
            && key.code() == keymap::Code::Char('k')
        {
            return (true, if repeat { vec![] } else { self.open_accounts() });
        }
        if self.account.blocks_mail() && !choosing_account {
            let effects = if key.mods().is_none() && !repeat {
                match (self.account.phase, key.code()) {
                    (_, keymap::Code::Esc) => self.cancel_account_action(),
                    (crate::account::Phase::SignedOut, keymap::Code::Enter) => self.begin_sign_in(),
                    (crate::account::Phase::ConfirmSignOut, keymap::Code::Enter) => {
                        self.confirm_sign_out()
                    }
                    _ => vec![],
                }
            } else {
                vec![]
            };
            return (!key.mods().cmd, effects);
        }
        if self.snoozes.dialog.is_some() {
            return (true, self.snooze_key(key, repeat));
        }
        if self.search.saved.is_some() {
            return self.saved_search_key(key, repeat);
        }
        if self.attachments.is_some() {
            self.attachment_key(key, repeat);
            return (!key.mods().cmd, vec![]);
        }
        if let Some(panel) = &self.settings_panel {
            if panel.editing_signature()
                && !matches!(key.code(), keymap::Code::Esc | keymap::Code::Tab)
                && !(key.mods().cmd && key.code() == keymap::Code::Enter)
            {
                return (false, vec![]);
            }
            return (true, self.settings_key(key, repeat));
        }
        if key.mods().cmd && key.code() == keymap::Code::Char(',') && self.mailbox_idle() {
            return (true, if repeat { vec![] } else { self.open_settings() });
        }
        if self.help {
            return self.help_key(key, repeat);
        }
        if self.palette.is_some() && key.mods().is_none() {
            match key.code() {
                keymap::Code::Esc => return (true, self.close_palette()),
                keymap::Code::Enter => {
                    if repeat {
                        return (true, vec![]);
                    }
                    let effects = self
                        .completion_target()
                        .map_or_else(Vec::new, |target| self.choose_completion_target(target));
                    return (true, effects);
                }
                _ => {}
            }
        }
        if self.mode == Mode::Command
            && matches!(
                key.code(),
                keymap::Code::Up | keymap::Code::Down | keymap::Code::Tab
            )
            && (key.mods().is_none()
                || (key.code() == keymap::Code::Tab
                    && key.mods()
                        == keymap::Mods {
                            shift: true,
                            ..Default::default()
                        }))
        {
            self.step_completion(key.code() == keymap::Code::Up || key.mods().shift);
            return (true, vec![]);
        }
        if self.palette.is_some() {
            return (false, vec![]);
        }
        if self.search.prompt.is_some() {
            return match key.code() {
                keymap::Code::Enter if key.mods().is_none() => (true, self.confirm_search_prompt()),
                keymap::Code::Esc => {
                    self.cancel_search_prompt();
                    (true, vec![Effect::Blur])
                }
                _ => (false, vec![]),
            };
        }
        if self.search.results.is_some()
            && self.pane == Pane::List
            && self.mode == Mode::Normal
            && self.writing.editor.is_none()
            && self.picker.is_none()
            && key.code() == keymap::Code::Esc
            && key.mods().is_none()
        {
            return (true, self.dismiss_search());
        }
        // The picker's Enter is no binding (insert mode owns single keys for
        // the filter field), so the capture hook takes it before the field.
        if self.picker.is_some() && key.code() == keymap::Code::Enter && key.mods().is_none() {
            return (true, self.confirm_picker());
        }
        if let Some(fx) = self.draft_key(key, at_ms, repeat) {
            return (true, fx);
        }
        // An explicit 1G targets the first line, while bare G means the last.
        let counted =
            self.engine.pending().1.is_some() && self.engine.deadline().is_none_or(|t| at_ms < t);
        match self.engine.feed(self.mode, self.ctx(), key, at_ms) {
            Outcome::Action { action, count } => {
                let action = if counted && action == Action::BodyLastLine {
                    Action::BodyFirstLine
                } else {
                    action
                };
                self.writing.discard_prefix = None;
                (true, self.apply_action(action, count, repeat))
            }
            Outcome::Pending | Outcome::Cancelled => {
                self.writing.discard_prefix = None;
                (true, vec![])
            }
            Outcome::Unbound if self.mode == Mode::Hint => self.hint_key(key),
            Outcome::Unbound => match self.composer_unbound(key, at_ms, repeat) {
                Some(fx) => (true, fx),
                None => (false, vec![]),
            },
        }
    }

    /// Called from the poll hook; true when a pending sequence timed out.
    pub fn tick(&mut self, at_ms: u64) -> bool {
        self.check_body_formatting(at_ms);
        let discard_expired = self
            .writing
            .discard_prefix
            .is_some_and(|deadline| at_ms >= deadline);
        if discard_expired {
            self.writing.discard_prefix = None;
        }
        let expired = self.engine.tick(at_ms).is_some();
        let save = self
            .writing
            .editor
            .as_ref()
            .and_then(|editor| editor.save_at)
            .is_some_and(|deadline| at_ms >= deadline);
        if save {
            self.save_composer();
        }
        expired || discard_expired || save
    }

    /// Once a minute: relative dates ("14:05" becomes "Yesterday" after midnight).
    pub fn refresh_clock(&mut self) -> bool {
        let now = now_ms();
        let minute = now / 60_000;
        self.now_ms = now;
        if minute != self.minute {
            self.minute = minute;
            return true;
        }
        false
    }

    /// The mode follows focus: a command line that lost focus (click away) is closed.
    pub fn focus_lost_command_line(&mut self) {
        if self.mode == Mode::Command && self.palette.is_none() && !self.help {
            self.leave_command();
        }
    }

    /// "3/200".
    pub fn position_text(&self) -> String {
        match self.selected_index() {
            Some(i) => format!("{}/{}", i + 1, self.listing_total()),
            None => String::new(),
        }
    }

    pub fn pending_text(&self) -> String {
        let (keys, count) = self.engine.pending();
        let mut s = count.map(|c| c.to_string()).unwrap_or_default();
        s.push_str(&keymap::format_sequence(keys));
        if self.writing.discard_prefix.is_some() {
            s.push('d');
        }
        s
    }

    /// The toast while it is fresh: "Archived 3 · u to undo" (per preset).
    /// Past [`TOAST_MS`] it leaves the screen; `u` still works until then.
    pub fn toast_text(&self) -> Option<String> {
        let t = self.toast.as_ref()?;
        if self.now_ms.saturating_sub(t.at_ms) > TOAST_MS {
            return None;
        }
        let key = match self.preset {
            Preset::Vim => "u",
            Preset::Gmail => "z",
        };
        Some(format!("{} {} · {} to undo", t.verb, t.threads, key))
    }

    /// When the toast leaves the screen, if it is still up (the poll wake).
    pub fn toast_end_ms(&self) -> Option<i64> {
        let t = self.toast.as_ref()?;
        (self.now_ms.saturating_sub(t.at_ms) <= TOAST_MS).then_some(t.at_ms + TOAST_MS)
    }

    /// "3 pending" for the status line; empty when the queue is drained.
    pub fn ops_text(&self) -> String {
        match self.ops_pending {
            0 => String::new(),
            n => format!("{n} pending"),
        }
    }

    /// Absolute listing indexes for the visual selection.
    pub fn visual_bounds(&self) -> Option<(usize, usize)> {
        if self.mode != Mode::Visual {
            return None;
        }
        let anchor = self.listing_index_of(&self.visual.as_ref()?.anchor)?;
        let head = self.selected_index()?;
        Some((anchor.min(head), anchor.max(head)))
    }

    pub fn visual_row(&self, i: usize) -> bool {
        self.visual_bounds()
            .is_some_and(|(start, end)| (start..=end).contains(&i))
    }

    /// The picker's filtered label list, best matches first, for rendering.
    pub fn picker_rows(&self) -> Vec<(String, String)> {
        self.picker
            .as_ref()
            .map(|p| picker_matches(&p.labels, &p.filter.text))
            .unwrap_or_default()
    }
}

pub fn is_destructive(a: Action) -> bool {
    matches!(
        a,
        Action::Archive
            | Action::Trash
            | Action::Spam
            | Action::Star
            | Action::ToggleRead
            | Action::MarkRead
            | Action::MarkUnread
            | Action::Label
            | Action::Move
            | Action::Undo
            | Action::Redo
            | Action::Send
            | Action::AttachFiles
            | Action::Discard
    )
}

// ---- acting on mail (M2) ---------------------------------------------

/// The triage actions that build ops from the current state.
#[derive(Clone, Copy, PartialEq, Eq)]
enum What {
    Archive,
    Trash,
    Spam,
    /// Toggles: the op follows each target's current state.
    Star,
    ToggleRead,
    Read,
    Unread,
}

/// One op per target; toggles pick their op from the current state. The verb
/// describes the first op: "Starred", "Marked read", ...
fn build_ops(s: &State, what: What, targets: &[String]) -> (Vec<Op>, &'static str, &'static str) {
    fn simple(targets: &[String], mk: impl Fn(&str) -> Op) -> Vec<Op> {
        targets.iter().map(|t| mk(t)).collect()
    }
    fn toggled(
        targets: &[String],
        flag: impl Fn(&str) -> bool,
        mk: impl Fn(&str, bool) -> Op,
    ) -> (Vec<Op>, Option<bool>) {
        let mut first = None;
        let ops = targets
            .iter()
            .map(|t| {
                let on = flag(t);
                first.get_or_insert(on);
                mk(t, on)
            })
            .collect();
        (ops, first)
    }
    match what {
        What::Archive => (
            simple(targets, |t| Op::Archive { thread: t.into() }),
            "Archived",
            "archive",
        ),
        What::Trash => (
            simple(targets, |t| Op::Trash { thread: t.into() }),
            "Trashed",
            "trash",
        ),
        What::Spam => {
            let (ops, first) = toggled(
                targets,
                |t| s.thread_has_label(t, "SPAM"),
                |t, on| {
                    if on {
                        Op::NotSpam { thread: t.into() }
                    } else {
                        Op::Spam { thread: t.into() }
                    }
                },
            );
            (
                ops,
                if first == Some(true) {
                    "Marked not spam"
                } else {
                    "Marked spam"
                },
                "spam",
            )
        }
        What::Star => {
            let (ops, first) = toggled(
                targets,
                |t| s.thread_has_label(t, "STARRED"),
                |t, on| {
                    if on {
                        Op::Unstar { thread: t.into() }
                    } else {
                        Op::Star { thread: t.into() }
                    }
                },
            );
            (
                ops,
                if first == Some(true) {
                    "Unstarred"
                } else {
                    "Starred"
                },
                "star",
            )
        }
        What::ToggleRead => {
            let (ops, first) = toggled(
                targets,
                |t| s.thread_unread(t),
                |t, on| {
                    if on {
                        Op::Read { thread: t.into() }
                    } else {
                        Op::Unread { thread: t.into() }
                    }
                },
            );
            (
                ops,
                if first == Some(true) {
                    "Marked read"
                } else {
                    "Marked unread"
                },
                "toggle read",
            )
        }
        What::Read => (
            simple(targets, |t| Op::Read { thread: t.into() }),
            "Marked read",
            "mark read",
        ),
        What::Unread => (
            simple(targets, |t| Op::Unread { thread: t.into() }),
            "Marked unread",
            "mark unread",
        ),
    }
}

/// The picker's label list filtered by `filter`, best matches first. An empty
/// filter keeps the store's (name) order.
pub fn picker_matches(labels: &[(String, String)], filter: &str) -> Vec<(String, String)> {
    let needle = filter.trim();
    if needle.is_empty() {
        return labels.to_vec();
    }
    let mut scored: Vec<(usize, (String, String))> = labels
        .iter()
        .filter_map(|l| fuzzy_score(&l.1, needle).map(|s| (s, l.clone())))
        .collect();
    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.1.cmp(&b.1.1)));
    scored.into_iter().map(|(_, l)| l).collect()
}

/// Case-insensitive subsequence score, smaller is better: gaps between
/// matched characters and later matches score worse.
pub(crate) fn fuzzy_score(hay: &str, needle: &str) -> Option<usize> {
    let hay: Vec<char> = hay.to_lowercase().chars().collect();
    let mut pos = 0;
    let mut score = 0;
    for (i, want) in needle.to_lowercase().chars().enumerate() {
        let found = pos + hay[pos..].iter().position(|&c| c == want)?;
        score += (found - pos) + i;
        pos = found + 1;
    }
    Some(score)
}
