//! Draft editing and the UI side of the persistent send queue.

use std::collections::HashMap;

use keymap::{Action, Code, Key, Mode, Preset};
use mail_core::actor::Event;
use mail_core::store::{OutboxStatus, Store};
use mail_core::{Draft, Mailbox, SendId};
use rune::TextEdit;

use crate::recipients;
use crate::reduce::{Effect, fuzzy_score};
use crate::state::{Pane, State};

pub const AUTOSAVE_MS: u64 = 500;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Field {
    To,
    Cc,
    Bcc,
    Subject,
    Body,
}

impl Field {
    pub const ALL: [Self; 5] = [Self::To, Self::Cc, Self::Bcc, Self::Subject, Self::Body];

    pub fn label(self) -> &'static str {
        ["To", "Cc", "Bcc", "Subject", "Body"][self as usize]
    }

    pub fn key(self) -> &'static str {
        [
            "compose-to",
            "compose-cc",
            "compose-bcc",
            "compose-subject",
            "compose-body",
        ][self as usize]
    }

    pub fn is_address(self) -> bool {
        matches!(self, Self::To | Self::Cc | Self::Bcc)
    }
}

pub struct Composer {
    pub draft: Draft,
    edits: [TextEdit; 5],
    pub focused: Option<Field>,
    pub(crate) last_field: Field,
    pub(crate) desired_column: Option<usize>,
    changed: bool,
    saved_marks: Vec<rune::MarkRange>,
    pub(crate) loading_files: Option<std::sync::Arc<()>>,
    pub save_at: Option<u64>,
    pub held: bool,
}

impl Composer {
    fn new(mut draft: Draft, first: Field, fresh: bool, signature: Option<&str>) -> Self {
        let address_field = |list: &[Mailbox]| {
            TextEdit::new(
                list.iter()
                    .map(recipients::display)
                    .collect::<Vec<_>>()
                    .join(", "),
            )
        };
        let mut caret = None;
        if fresh {
            if let Some(text) = signature.filter(|text| !text.trim().is_empty()) {
                let index = match draft.kind {
                    mail_core::DraftKind::New => draft.body.len(),
                    _ => 0,
                };
                draft.body.insert_str(index, &format!("\n\n-- \n{text}"));
                caret = Some(index);
            } else if draft.body.starts_with("\n\n") {
                caret = Some(0);
            }
        }
        let mut body = crate::compose_format::body(&draft);
        if let Some(index) = caret {
            body.set_caret(index);
        }
        Self {
            saved_marks: body.marks().to_vec(),
            edits: [
                address_field(&draft.to),
                address_field(&draft.cc),
                address_field(&draft.bcc),
                TextEdit::new(draft.subject.clone()),
                body,
            ],
            draft,
            focused: None,
            last_field: first,
            desired_column: None,
            changed: fresh,
            loading_files: None,
            save_at: None,
            held: false,
        }
    }

    pub fn edit(&self, field: Field) -> &TextEdit {
        &self.edits[field as usize]
    }

    pub fn edit_mut(&mut self, field: Field) -> &mut TextEdit {
        &mut self.edits[field as usize]
    }

    fn snapshot(&self) -> Draft {
        let mut draft = self.draft.clone();
        draft.to = recipients::parse(&self.edit(Field::To).text);
        draft.cc = recipients::parse(&self.edit(Field::Cc).text);
        draft.bcc = recipients::parse(&self.edit(Field::Bcc).text);
        draft.subject.clone_from(&self.edit(Field::Subject).text);
        draft.body.clone_from(&self.edit(Field::Body).text);
        draft.formatting = crate::compose_format::ranges(self.edit(Field::Body));
        draft
    }
}

pub struct DraftRow {
    pub draft: Draft,
    pub conflict: bool,
    pub failure: Option<String>,
    pub held: bool,
    pub send: Option<SendId>,
}

pub struct Queued {
    pub id: SendId,
    pub draft: Draft,
    pub send_at: i64,
    pub status: OutboxStatus,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Decision {
    Discard(String),
    Recover(String),
    Dismiss(String),
}

#[derive(Default)]
pub struct Writing {
    pub(crate) owner: Option<String>,
    pub editor: Option<Composer>,
    pub drafts: bool,
    pub rows: Vec<DraftRow>,
    pub selected: Option<String>,
    pub outbox: Vec<Queued>,
    pub decision: Option<Decision>,
    pub contacts: Vec<Mailbox>,
    pub discard_prefix: Option<u64>,
    /// Retain the snapshot until Sent/SendFailed, including between DraftsChanged and SendFailed.
    sent_drafts: HashMap<SendId, Draft>,
    cancelling: Option<SendId>,
    awaiting_queue: Option<SendId>,
    pub(crate) forwarding: Option<std::sync::Arc<()>>,
    pub(crate) reply_request: Option<(Action, String, String)>,
}

impl Writing {
    pub(crate) fn can_change_account(&self) -> bool {
        self.editor.is_none()
            && self.decision.is_none()
            && self.awaiting_queue.is_none()
            && self.cancelling.is_none()
    }
}

impl State {
    pub(crate) fn signature_owner(&self, owner: Option<&str>) -> Option<String> {
        if self.unified.enabled && owner.is_none() {
            return None;
        }
        let stored = self.mailbox_store(owner)?.account().ok()??;
        if !stored.contains('@')
            || stored.chars().any(char::is_whitespace)
            || owner
                .or(self.account.owner())
                .is_some_and(|expected| !expected.eq_ignore_ascii_case(&stored))
        {
            return None;
        }
        Some(stored.to_ascii_lowercase())
    }

    pub(crate) fn begin_composer(
        &mut self,
        draft: Draft,
        field: Field,
        fresh: bool,
    ) -> Vec<Effect> {
        if !self
            .account
            .allows_editing(self.mailbox_core(self.writing.owner.as_deref()))
        {
            self.notice = Some("Reconnect Gmail to edit drafts".into());
            return vec![];
        }
        if self.waiting_for_files() || !self.save_composer() {
            return vec![];
        }
        let signature = if fresh && !self.signatures.is_empty() {
            self.signature_owner(self.writing.owner.as_deref())
                .and_then(|owner| self.signatures.get(&owner))
                .map(String::as_str)
        } else {
            None
        };
        self.writing.editor = Some(Composer::new(draft, field, fresh, signature));
        self.writing.decision = None;
        self.writing.discard_prefix = None;
        self.picker = None;
        self.palette = None;
        self.completion_choice = None;
        self.command_labels.clear();
        self.visual = None;
        self.mode = Mode::Normal;
        self.engine.reset();
        self.dirty = true;
        let mut fx = self.web_close();
        fx.push(Effect::FocusComposer(field));
        fx
    }

    pub fn compose(&mut self, action: Action) -> Vec<Effect> {
        if action == Action::Compose {
            if self.unified.enabled && self.writing.editor.is_none() && !self.writing.drafts {
                return self.open_palette(crate::palette::Source::SendFrom);
            }
            return self.begin_composer(Draft::new(), Field::To, true);
        }
        let detail;
        let message = if let Some(reader) = &self.reader {
            if self.listing_index_of(&reader.detail.summary.id).is_none() {
                self.notice = Some(if self.search.results.is_some() {
                    "Select a current search result first".into()
                } else {
                    "Select a thread in the current mailbox first".into()
                });
                return vec![];
            }
            reader.detail.messages.get(reader.cursor)
        } else {
            detail = self
                .listing_selected()
                .and_then(|id| self.thread_detail(id).ok().flatten());
            detail.as_ref().and_then(|thread| thread.messages.last())
        };
        let Some(message) = message else {
            self.notice = Some("Select a message first".into());
            return vec![];
        };
        let thread = message.thread_id.clone();
        let id = message.id.clone();
        self.compose_from_original(action, &thread, &id, true)
    }

    pub(crate) fn begin_mailto(&mut self, draft: Draft) -> Vec<Effect> {
        let field = if draft.to.is_empty() {
            Field::To
        } else if draft.subject.is_empty() {
            Field::Subject
        } else {
            Field::Body
        };
        self.begin_composer(draft, field, true)
    }

    pub(crate) fn compose_from(&mut self, owner: String) -> Vec<Effect> {
        if self.set_writing_owner(Some(owner)) {
            self.begin_composer(Draft::new(), Field::To, true)
        } else {
            vec![]
        }
    }

    pub(crate) fn set_writing_owner(&mut self, owner: Option<String>) -> bool {
        if self.writing.owner == owner {
            return true;
        }
        if self.writing.editor.is_some()
            || self.writing.awaiting_queue.is_some()
            || self.writing.cancelling.is_some()
        {
            self.notice =
                Some("Finish the current draft action before choosing another account".into());
            return false;
        }
        self.writing.owner = owner;
        self.writing.contacts.clear();
        self.writing.sent_drafts.clear();
        self.writing.outbox.clear();
        self.reload_outbox();
        if let Some(path) = self.mailbox_path(self.writing.owner.as_deref()).cloned()
            && let Some(handle) = self.unread_handle.clone()
        {
            crate::boot::load_writing_contacts(
                path,
                handle,
                self.account.core_epoch,
                self.writing.owner.clone(),
            );
        }
        true
    }

    fn compose_from_original(
        &mut self,
        action: Action,
        thread: &str,
        id: &str,
        fetch: bool,
    ) -> Vec<Effect> {
        let (owner, raw_thread) = crate::unified::split(thread);
        let raw_id = crate::unified::split(id).1;
        let Some(db) = self.mailbox_store(owner) else {
            return vec![];
        };
        let Some(message) = db.get_thread(raw_thread).ok().flatten().and_then(|detail| {
            detail
                .messages
                .into_iter()
                .find(|message| message.id == raw_id)
        }) else {
            self.notice = Some("Original message unavailable".into());
            return vec![];
        };
        if message.body.is_none() {
            if fetch && self.mailbox_core(owner).is_some() {
                self.writing.reply_request = Some((action, thread.into(), id.into()));
                self.notice = Some("Loading original message…".into());
                return vec![Effect::FetchBody(id.into())];
            }
            self.notice = Some("Original message body unavailable".into());
            return vec![];
        }
        let result = if action == Action::Forward {
            let draft = Draft::forward(&message);
            if let Some(body) = message.body
                && !body.attachment_names.is_empty()
            {
                self.forward_with_files(owner, message.id, body.attachment_names, draft);
                return vec![];
            }
            Ok(draft)
        } else {
            db.get_raw(&message.id).and_then(|raw| {
                let raw = raw.ok_or_else(|| {
                    mail_core::Error::Decode("Original headers unavailable".into())
                })?;
                let account = db.account()?;
                let own: Vec<_> = account.as_deref().into_iter().collect();
                match action {
                    Action::Reply => Draft::reply(&message, &raw, &own),
                    _ => Draft::reply_all(&message, &raw, &own),
                }
            })
        };
        match result {
            Ok(draft) => {
                if !self.set_writing_owner(owner.map(str::to_owned)) {
                    return vec![];
                }
                self.begin_composer(
                    draft,
                    if action == Action::Forward {
                        Field::To
                    } else {
                        Field::Body
                    },
                    true,
                )
            }
            Err(e) => {
                self.notice = Some(format!("Could not compose: {e}"));
                vec![]
            }
        }
    }

    pub fn compose_body_event(&mut self, id: &str, ready: bool) -> Vec<Effect> {
        if self
            .writing
            .reply_request
            .as_ref()
            .is_none_or(|(_, _, wanted)| wanted != id)
        {
            return vec![];
        }
        let (action, thread, id) = self.writing.reply_request.take().unwrap();
        if self.writing.editor.is_some() || self.writing.drafts {
            return vec![];
        }
        if ready {
            self.notice = None;
            self.compose_from_original(action, &thread, &id, false)
        } else {
            self.notice = Some("Could not load original message".into());
            self.dirty = true;
            vec![]
        }
    }

    pub fn focus_composer(&mut self, field: Field, focused: bool) {
        let Some(editor) = &mut self.writing.editor else {
            return;
        };
        if focused {
            editor.desired_column = None;
            editor.focused = Some(field);
            editor.last_field = field;
            self.mode = Mode::Insert;
        } else if editor.focused == Some(field) {
            editor.focused = None;
            if self.mode == Mode::Insert {
                self.mode = Mode::Normal;
            }
        }
        self.writing.discard_prefix = None;
        self.engine.reset();
    }

    pub fn blur_composer(&mut self) -> Vec<Effect> {
        if let Some(editor) = &mut self.writing.editor {
            editor.focused = None;
        }
        self.mode = Mode::Normal;
        self.engine.reset();
        vec![Effect::Blur]
    }

    pub fn composer_changed(&mut self, clock_ms: u64) {
        if let Some(editor) = &mut self.writing.editor
            && !editor.held
        {
            editor.changed = true;
            editor.save_at = Some(clock_ms.saturating_add(AUTOSAVE_MS));
        }
    }

    // Rune's input-change hook tracks text bytes. Native undo/redo can restore
    // different marks without touching the text or moving the selection.
    pub(crate) fn check_body_formatting(&mut self, clock_ms: u64) {
        if let Some(editor) = &self.writing.editor
            && !editor.changed
            && !editor.held
            && editor.edit(Field::Body).marks() != editor.saved_marks
        {
            self.composer_changed(clock_ms);
        }
    }

    pub fn save_composer(&mut self) -> bool {
        let core = self.mailbox_core(self.writing.owner.as_deref()).cloned();
        let Some(editor) = &mut self.writing.editor else {
            return true;
        };
        editor.save_at = None;
        if !editor.changed && editor.edit(Field::Body).marks() == editor.saved_marks {
            return true;
        }
        let draft = editor.snapshot();
        if editor.held {
            self.notice = Some("Check Gmail Drafts before editing this draft".into());
            return false;
        }
        if let Some(core) = core {
            core.save_draft(draft);
        } else if let Some(local) = &self.local_drafts {
            local.save_draft(draft);
        } else {
            self.notice = Some("Draft storage unavailable".into());
            return false;
        }
        editor.saved_marks = editor.edit(Field::Body).marks().to_vec();
        editor.changed = false;
        self.dirty = true;
        true
    }

    pub fn close_composer(&mut self) -> Vec<Effect> {
        if self.waiting_for_files() || !self.save_composer() {
            return vec![];
        }
        self.finish_composer()
    }

    fn finish_composer(&mut self) -> Vec<Effect> {
        self.writing.editor = None;
        self.writing.decision = None;
        self.writing.discard_prefix = None;
        self.mode = Mode::Normal;
        self.engine.reset();
        let mut fx = vec![Effect::Blur];
        self.reload_draft_rows();
        if self.pane == Pane::Reader
            && let Some(id) = self.reader_thread_id().map(str::to_owned)
        {
            fx.extend(self.web_open(&id, false));
        }
        fx
    }

    pub fn send_composer(&mut self) -> Vec<Effect> {
        if self.writing.decision.is_some() || self.waiting_for_files() {
            return vec![];
        }
        let Some(editor) = &self.writing.editor else {
            return vec![];
        };
        let Some(core) = self.mailbox_core(self.writing.owner.as_deref()).cloned() else {
            self.notice = Some("sending unavailable offline".into());
            return vec![];
        };
        if editor.held {
            self.notice = Some("Check Gmail Drafts before sending this draft".into());
            return vec![];
        }
        let draft = editor.snapshot();
        if draft.to.is_empty() && draft.cc.is_empty() && draft.bcc.is_empty() {
            self.notice = Some("Add a recipient before sending".into());
            return vec![];
        }
        let account = match self
            .mailbox_store(self.writing.owner.as_deref())
            .map(Store::account)
            .transpose()
        {
            Ok(account) => account.flatten(),
            Err(e) => {
                self.notice = Some(format!("Could not read the sending account: {e}"));
                return vec![];
            }
        };
        // Account-less fixture cores use Gmail's account discovery at dispatch.
        let from = Mailbox::from(account.as_deref().unwrap_or("me@rune-mail.local"));
        if let Err(e) = draft.validate(&from) {
            self.notice = Some(format!("Could not send: {e}"));
            return vec![];
        }
        let id = core.send(draft.clone());
        self.writing.sent_drafts.insert(id, draft);
        self.writing.awaiting_queue = Some(id);
        self.notice = Some("Queueing send…".into());
        self.finish_composer()
    }

    pub fn reload_outbox(&mut self) {
        let Some(db) = self.mailbox_store(self.writing.owner.as_deref()) else {
            return;
        };
        let read = || -> mail_core::Result<Vec<Queued>> {
            let mut queue = Vec::new();
            for (id, send_at, draft) in db.list_outbox()? {
                if let Some(status) = db.outbox_status(id)? {
                    queue.push(Queued {
                        id,
                        draft,
                        send_at,
                        status,
                    });
                }
            }
            Ok(queue)
        };
        match read() {
            Ok(queue) => {
                for q in &queue {
                    self.writing
                        .sent_drafts
                        .entry(q.id)
                        .or_insert_with(|| q.draft.clone());
                }
                self.writing.outbox = queue;
            }
            Err(_) => {
                self.writing.outbox.clear();
                self.notice = Some("Could not read the send queue".into());
            }
        }
    }

    fn pending_send(&self) -> Option<&Queued> {
        self.mailbox_core(self.writing.owner.as_deref())?;
        self.writing.outbox.iter().rev().find(|q| {
            q.status == OutboxStatus::Pending
                && Some(q.id) != self.writing.cancelling
                && q.send_at > self.now_ms
        })
    }

    pub fn send_seconds(&self) -> Option<i64> {
        Some((self.pending_send()?.send_at.saturating_sub(self.now_ms) + 999) / 1000)
    }

    pub fn send_wake_ms(&self) -> Option<u64> {
        let left = self.pending_send()?.send_at.saturating_sub(self.now_ms);
        Some(((left - 1) % 1000 + 1) as u64)
    }

    pub fn send_toast(&self) -> Option<String> {
        let key = if self.preset == Preset::Vim { "u" } else { "z" };
        self.send_seconds()
            .map(|n| format!("Sending in {n} s · {key} to undo"))
    }

    pub fn undo_send(&mut self) -> bool {
        if self.writing.cancelling.is_some() {
            return true;
        }
        let Some(id) = self
            .writing
            .awaiting_queue
            .or_else(|| self.pending_send().map(|q| q.id))
        else {
            return false;
        };
        if let Some(core) = self.mailbox_core(self.writing.owner.as_deref()).cloned() {
            self.writing.cancelling = Some(id);
            core.cancel_send(id);
            self.notice = Some("Undoing send…".into());
        }
        true
    }

    fn reopen_send(&mut self, draft: Draft) -> Vec<Effect> {
        if self.writing.editor.is_some() {
            if let Some(notice) = &mut self.notice {
                notice.push_str(" · Draft available in Drafts");
            }
            return vec![];
        }
        self.begin_composer(draft, Field::Body, false)
    }

    pub fn writing_event(&mut self, event: Event) -> Vec<Effect> {
        self.now_ms = crate::reduce::now_ms();
        if let Event::SendQueued { id, .. } | Event::Sent { id, .. } | Event::SendFailed { id, .. } =
            &event
            && self.writing.awaiting_queue == Some(*id)
        {
            self.writing.awaiting_queue = None;
        }
        self.reload_outbox();
        self.reload_draft_rows();
        self.dirty = true;
        let editor_status = self.writing.editor.as_ref().and_then(|editor| {
            let db = self.mailbox_store(self.writing.owner.as_deref())?;
            let held = db.draft_create_uncertain(&editor.draft.id).unwrap_or(true);
            let gone = editor.held
                && !held
                && db
                    .draft_by_id(&editor.draft.id)
                    .is_ok_and(|draft| draft.is_none());
            Some((held, gone))
        });
        if let Some((held, gone)) = editor_status
            && let Some(editor) = &mut self.writing.editor
        {
            editor.held = held;
            if held {
                editor.save_at = None;
            }
            if gone {
                return self.finish_composer();
            }
        }

        if let Some(id) = self.writing.cancelling
            && self.writing.awaiting_queue != Some(id)
            && !self.writing.outbox.iter().any(|q| q.id == id)
            && let Some(previous) = self.writing.sent_drafts.get(&id)
            && let Some(restored) = self
                .mailbox_store(self.writing.owner.as_deref())
                .and_then(|db| db.draft_by_id(&previous.id).ok().flatten())
        {
            self.writing.cancelling = None;
            self.writing.sent_drafts.remove(&id);
            self.notice = Some("Send undone".into());
            return self.reopen_send(restored);
        }

        match event {
            Event::SendQueued { .. } => self.notice = None,
            Event::Sent { id, .. } => {
                self.writing.sent_drafts.remove(&id);
                if self.writing.cancelling == Some(id) {
                    self.writing.cancelling = None;
                    self.notice = Some("The message was already sent".into());
                }
            }
            Event::SendFailed { id, reason } => {
                if self.writing.cancelling == Some(id) {
                    self.writing.cancelling = None;
                }
                self.notice = Some(format!("Send failed: {reason}"));
                let snapshot = self.writing.sent_drafts.remove(&id);
                if self.writing.outbox.iter().any(|q| q.id == id) {
                    return vec![];
                }
                if let Some(draft) = snapshot
                    && let Some(db) = self.mailbox_store(self.writing.owner.as_deref())
                {
                    if db.draft_create_uncertain(&draft.id).unwrap_or(true) {
                        return self.open_drafts();
                    }
                    let restored = db.draft_by_id(&draft.id).ok().flatten();
                    return self.reopen_send(restored.unwrap_or(draft));
                }
            }
            _ => {}
        }
        vec![]
    }

    pub fn show_drafts(&mut self) -> Vec<Effect> {
        if self.unified.enabled && self.writing.editor.is_none() && !self.writing.drafts {
            return self.open_palette(crate::palette::Source::DraftAccount);
        }
        self.open_drafts()
    }

    pub(crate) fn drafts_for(&mut self, owner: String) -> Vec<Effect> {
        if self.set_writing_owner(Some(owner)) {
            self.open_drafts()
        } else {
            vec![]
        }
    }

    fn open_drafts(&mut self) -> Vec<Effect> {
        if self.waiting_for_files() || !self.save_composer() {
            return vec![];
        }
        let mut effects = self.leave_search(false);
        self.writing.editor = None;
        self.writing.drafts = true;
        self.palette = None;
        self.completion_choice = None;
        self.command_labels.clear();
        self.listing_epoch = self.listing_epoch.wrapping_add(1);
        self.visual = None;
        self.mode = Mode::Normal;
        self.pane = Pane::List;
        self.reader = None;
        self.engine.reset();
        self.reload_draft_rows();
        effects.extend(self.web_close());
        effects.push(Effect::Blur);
        effects
    }

    pub fn reload_draft_rows(&mut self) {
        if !self.writing.drafts {
            return;
        }
        let read = || -> mail_core::Result<Vec<DraftRow>> {
            let mut rows = Vec::new();
            if let Some(db) = self.mailbox_store(self.writing.owner.as_deref()) {
                for draft in db.list_drafts()? {
                    rows.push(DraftRow {
                        conflict: db.draft_conflict(&draft.id)?,
                        failure: db.draft_failure(&draft.id)?,
                        held: db.draft_create_uncertain(&draft.id)?,
                        draft,
                        send: None,
                    });
                }
            }
            for q in &self.writing.outbox {
                if let OutboxStatus::Uncertain { reason } = &q.status {
                    rows.push(DraftRow {
                        draft: q.draft.clone(),
                        conflict: false,
                        failure: Some(reason.clone()),
                        held: true,
                        send: Some(q.id),
                    });
                }
            }
            rows.sort_by(|a, b| {
                b.draft
                    .updated_at
                    .cmp(&a.draft.updated_at)
                    .then_with(|| a.draft.id.cmp(&b.draft.id))
            });
            Ok(rows)
        };
        match read() {
            Ok(rows) => self.writing.rows = rows,
            Err(_) => self.notice = Some("Could not read drafts".into()),
        }
        if !self
            .writing
            .rows
            .iter()
            .any(|r| Some(&r.draft.id) == self.writing.selected.as_ref())
        {
            self.writing.selected = self.writing.rows.first().map(|r| r.draft.id.clone());
        }
        self.dirty = true;
    }

    pub fn selected_draft(&self) -> Option<&DraftRow> {
        let id = self.writing.selected.as_deref()?;
        self.writing.rows.iter().find(|r| r.draft.id == id)
    }

    pub fn choose_draft(&mut self, id: &str) -> Vec<Effect> {
        self.writing.selected = Some(id.into());
        self.open_selected_draft()
    }

    fn open_selected_draft(&mut self) -> Vec<Effect> {
        let Some(row) = self.selected_draft() else {
            return vec![];
        };
        if row.held {
            self.notice = Some("Check Gmail before recovering or dismissing this draft".into());
            return vec![];
        }
        let field = if row.draft.to.is_empty() {
            Field::To
        } else {
            Field::Body
        };
        self.begin_composer(row.draft.clone(), field, false)
    }

    fn move_draft_selection(&mut self, delta: i64) -> Vec<Effect> {
        let rows = &self.writing.rows;
        if rows.is_empty() {
            return vec![];
        }
        let current = rows
            .iter()
            .position(|row| Some(&row.draft.id) == self.writing.selected.as_ref())
            .unwrap_or_default();
        let next = (current as i64)
            .saturating_add(delta)
            .clamp(0, rows.len() as i64 - 1) as usize;
        let id = rows[next].draft.id.clone();
        self.writing.selected = Some(id.clone());
        vec![Effect::ScrollList(format!("draft-{id}"))]
    }

    pub fn ask_discard(&mut self) -> Vec<Effect> {
        let id = if let Some(editor) = &self.writing.editor {
            (!editor.held).then(|| editor.draft.id.clone())
        } else {
            self.selected_draft()
                .filter(|row| !row.held)
                .map(|row| row.draft.id.clone())
        };
        if let Some(id) = id {
            self.writing.decision = Some(Decision::Discard(id));
            return self.blur_composer();
        }
        vec![]
    }

    pub fn confirm_draft_decision(&mut self) -> Vec<Effect> {
        let Some(decision) = self.writing.decision.take() else {
            return vec![];
        };
        match decision {
            Decision::Discard(id) => {
                if let Some(core) = self.mailbox_core(self.writing.owner.as_deref()) {
                    core.delete_draft(id);
                } else if let Some(local) = &self.local_drafts {
                    local.delete_draft(id);
                } else {
                    self.notice = Some("Draft storage unavailable".into());
                    return vec![];
                }
                self.notice = Some("Draft discarded".into());
                self.finish_composer()
            }
            Decision::Recover(ref id) | Decision::Dismiss(ref id) => {
                let keep = matches!(decision, Decision::Recover(_));
                match (
                    self.mailbox_core(self.writing.owner.as_deref()),
                    &self.local_drafts,
                ) {
                    (Some(core), _) if keep => core.recover_uncertain_draft(id.clone()),
                    (Some(core), _) => core.dismiss_uncertain_draft(id.clone()),
                    (_, Some(local)) => local.resolve_uncertain_draft(id.clone(), keep),
                    _ => self.notice = Some("Draft recovery unavailable offline".into()),
                }
                vec![]
            }
        }
    }

    pub fn draft_action(&mut self, action: Action, count: i64) -> Option<Vec<Effect>> {
        if self.body_normal()
            && let Some(fx) = self.body_action(action, count as usize)
        {
            return Some(fx);
        }
        let editor = self.writing.editor.as_ref();
        if editor.is_none() && !self.writing.drafts {
            return None;
        }
        Some(match action {
            Action::Help | Action::CommandLine | Action::Confirm | Action::Palette => return None,
            Action::GoDrafts => self.show_drafts(),
            Action::SaveDraft if editor.is_some() => {
                if !self.waiting_for_files() && self.save_composer() {
                    self.notice = Some("Draft saved".into());
                }
                vec![]
            }
            Action::EnterInsert if editor.is_some() => {
                vec![Effect::FocusComposer(editor?.last_field)]
            }
            Action::ExitMode if editor.is_some() && self.mode == Mode::Insert => {
                self.blur_composer()
            }
            Action::CloseComposer | Action::BackToList if editor.is_some() => self.close_composer(),
            Action::ExitMode if self.mode == Mode::Command => return None,
            Action::AttachFiles if editor.is_some() => {
                self.pick_files();
                vec![]
            }
            Action::Send if editor.is_some() => self.send_composer(),
            Action::Trash | Action::Discard => self.ask_discard(),
            Action::Undo if editor.is_none() => return None,
            Action::Compose if editor.is_none() => self.compose(action),
            Action::OpenThread if editor.is_none() => self.open_selected_draft(),
            Action::MoveDown if editor.is_none() => self.move_draft_selection(count),
            Action::MoveUp if editor.is_none() => self.move_draft_selection(-count),
            Action::Top if editor.is_none() => self.move_draft_selection(i64::MIN + 1),
            Action::Bottom if editor.is_none() => self.move_draft_selection(i64::MAX),
            Action::HalfPageUp | Action::PageUp if editor.is_none() => {
                self.move_draft_selection(-10 * count)
            }
            Action::HalfPageDown | Action::PageDown if editor.is_none() => {
                self.move_draft_selection(10 * count)
            }
            Action::GoInbox
            | Action::GoStarred
            | Action::GoSent
            | Action::GoAllMail
            | Action::GoLabel
                if editor.is_none() =>
            {
                return None;
            }
            _ => vec![],
        })
    }

    /// Keys shared by both presets inside the draft UI. The key engine still owns defined
    /// bindings, including send, command line and custom composer actions.
    pub fn draft_key(&mut self, key: Key, at: u64, repeat: bool) -> Option<Vec<Effect>> {
        if self.writing.decision.is_some() && (!key.mods().cmd || key.code() == Code::Enter) {
            return Some(match key.code() {
                Code::Enter if !repeat && key.mods().is_none() => self.confirm_draft_decision(),
                Code::Esc => {
                    self.writing.decision = None;
                    vec![]
                }
                _ => vec![],
            });
        }
        if key.mods().is_none() && self.mode == Mode::Normal {
            let undo = if self.preset == Preset::Vim { 'u' } else { 'z' };
            if key.code() == Code::Char(undo)
                && (self.pending_send().is_some() || self.writing.awaiting_queue.is_some())
                && self.writing.editor.is_some()
            {
                if !repeat {
                    self.undo_send();
                }
                return Some(vec![]);
            }
        }
        if self.mode == Mode::Normal
            && self.writing.editor.is_none()
            && self.writing.drafts
            && key.code() == Code::Esc
            && key.mods().is_none()
        {
            self.writing.drafts = false;
            self.engine.reset();
            return Some(vec![]);
        }
        let editor = self.writing.editor.as_ref()?;
        if key.code() == Code::Tab
            && !(key.mods().cmd || key.mods().ctrl || key.mods().alt)
            && self.mode != Mode::Command
        {
            let direction = if key.mods().shift { 4 } else { 1 };
            return Some(vec![Effect::FocusComposer(
                Field::ALL[(editor.last_field as usize + direction) % 5],
            )]);
        }
        if self.mode == Mode::Insert
            && key.code() == Code::Enter
            && key.mods().is_none()
            && !self.completion_matches().is_empty()
        {
            self.choose_completion(0, at);
            return Some(vec![]);
        }
        None
    }

    pub fn composer_unbound(&mut self, key: Key, at: u64, repeat: bool) -> Option<Vec<Effect>> {
        if self.mode == Mode::Insert
            && self.writing.editor.as_ref()?.focused == Some(Field::Body)
            && key.mods()
                == (keymap::Mods {
                    cmd: true,
                    ..Default::default()
                })
        {
            let mark = match key.code() {
                Code::Char('b') => Some(rune::Mark::Bold),
                Code::Char('i') => Some(rune::Mark::Italic),
                Code::Char('u') => Some(rune::Mark::Underline),
                Code::Char('\\') => None,
                _ => return None,
            };
            if !repeat {
                self.format_body(mark, at);
            }
            return Some(vec![]);
        }
        let prefix = self.writing.discard_prefix.take();
        if self.writing.editor.is_none() || self.mode != Mode::Normal || !key.mods().is_none() {
            return None;
        }
        match key.code() {
            Code::Esc => Some(self.close_composer()),
            Code::Char('#') if self.preset == Preset::Gmail && !repeat => Some(self.ask_discard()),
            Code::Char('d') if self.preset == Preset::Vim => {
                if repeat {
                    self.writing.discard_prefix = prefix;
                    Some(vec![])
                } else if prefix.is_some_and(|deadline| at < deadline) {
                    Some(self.ask_discard())
                } else {
                    self.writing.discard_prefix = Some(at.saturating_add(1000));
                    Some(vec![])
                }
            }
            _ => None,
        }
    }

    pub fn completion_matches(&self) -> Vec<&Mailbox> {
        let Some(editor) = &self.writing.editor else {
            return vec![];
        };
        let Some(field) = editor.focused.filter(|f| f.is_address()) else {
            return vec![];
        };
        let edit = editor.edit(field);
        let token = &edit.text[recipients::active_span(&edit.text, edit.focus)];
        let needle = token.trim().to_lowercase();
        if needle.is_empty() {
            return vec![];
        }
        self.writing
            .contacts
            .iter()
            .filter(|contact| {
                !contact.address.eq_ignore_ascii_case(&needle)
                    && fuzzy_score(&contact.address.to_lowercase(), &needle)
                        .or_else(|| fuzzy_score(&contact.name.as_deref()?.to_lowercase(), &needle))
                        .is_some()
            })
            .take(5)
            .collect()
    }

    pub fn choose_completion(&mut self, index: usize, clock_ms: u64) {
        let Some((field, item)) = self
            .writing
            .editor
            .as_ref()
            .and_then(|editor| editor.focused)
            .zip(
                self.completion_matches()
                    .get(index)
                    .map(|item| recipients::display(item)),
            )
        else {
            return;
        };
        self.insert_completion(field, &item, clock_ms);
    }

    pub fn insert_completion(&mut self, field: Field, item: &str, clock_ms: u64) {
        let Some(editor) = &mut self.writing.editor else {
            return;
        };
        let edit = editor.edit_mut(field);
        let range = recipients::active_span(&edit.text, edit.focus);
        let prefix = if range.start == 0 { "" } else { " " };
        let suffix = if range.end == edit.text.len() {
            ", "
        } else {
            ""
        };
        let replacement = format!("{prefix}{item}{suffix}");
        let caret = range.start + replacement.len();
        let mut updated = edit.text.clone();
        updated.replace_range(range, &replacement);
        edit.amend_text(updated);
        edit.set_caret(caret);
        self.composer_changed(clock_ms);
    }
}
