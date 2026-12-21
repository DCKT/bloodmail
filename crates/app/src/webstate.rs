//! Pure bookkeeping for the hosted web views: which thread and document revision each of the two
//! slots shows, link hints, prefetch. Nothing here touches WebKit or Rune; the platform module
//! (`web`) applies the effects these reducers return and reports back with `WebEvent`.

use std::cell::Cell;
use std::collections::HashMap;

use html::Link;
use keymap::{Code, Key, Mode};

use crate::links::{self, LinkStatus};
use crate::reduce::{Effect, MAX_BODY_REQUESTS};
use crate::state::{BodyState, Pane, State};

/// Body requests prefetch may hold in flight (the visible thread gets the rest of the four).
pub const PREFETCH_BODIES: usize = 2;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Phase {
    #[default]
    Empty,
    /// The document is being built off the main thread.
    Building,
    /// The web view is loading it.
    Loading,
    Ready,
    /// Plain-text fallback for this thread.
    Failed,
}

#[derive(Default)]
pub struct Slot {
    pub thread: Option<String>,
    /// Bumped for every document this slot is asked to load; stale answers carry an older one.
    pub rev: u64,
    pub phase: Phase,
    /// Message ids in document order (the index is the `rm-msg-<index>` anchor).
    pub msgs: Vec<String>,
    /// The document's link table, index = the number in `rm-link:N`.
    pub links: Vec<Link>,
    /// Messages that changed before the document was ready: replaced once it is.
    pub stale: Vec<String>,
    /// WebContent crashes of this slot's current thread.
    pub crashes: u8,
    pub used: u64,
    /// The document is a rebuild of one the reader was in: the page restores the reading position
    /// instead of landing on the cursor message.
    pub restore: bool,
    /// Messages asked of the worker to append and not yet in `msgs`.
    pub append_inflight: usize,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum HintPhase {
    Collecting,
    Active,
    /// A suspicious link was chosen; Enter opens it.
    Confirm(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hint {
    pub slot: usize,
    pub rev: u64,
    pub phase: HintPhase,
    /// Label and link number, in the page's order.
    pub items: Vec<(String, usize)>,
    pub typed: String,
}

pub struct WebState {
    /// The platform module is up (rule list compiled, container attached). False in headless runs.
    pub enabled: bool,
    /// The rule list could not be compiled: the reader stays plain text for good.
    pub unavailable: bool,
    pub slots: [Slot; 2],
    /// The slot that should be on screen.
    pub visible: Option<usize>,
    /// Which neighbour J/K prefetches: +1 or -1.
    pub dir: i64,
    pub tick: u64,
    pub hint: Option<Hint>,
    pub link_status: Option<LinkStatus>,
    pub dark: Cell<Option<bool>>,
    /// List-pane selection waiting for the debounce before it is prefetched.
    pub prefetch_for: Option<String>,
    /// Clock (seconds) after which `prefetch_for` is taken.
    pub prefetch_due: Cell<f64>,
    /// The visible document took too long: the plain-text reader shows instead of waiting.
    pub slow: bool,
    /// Clock (seconds) at which a still-pending visible document counts as slow; 0 when unarmed.
    pub pending_due: Cell<f64>,
    /// Reader scroll keys pressed while the document is pending: applied once it has landed.
    pub buffered: std::cell::RefCell<Vec<Effect>>,
}

impl Default for WebState {
    fn default() -> Self {
        WebState {
            enabled: false,
            unavailable: false,
            slots: [Slot::default(), Slot::default()],
            visible: None,
            dir: 1,
            tick: 0,
            hint: None,
            link_status: None,
            dark: Cell::new(None),
            prefetch_for: None,
            prefetch_due: Cell::new(0.0),
            slow: false,
            pending_due: Cell::new(0.0),
            buffered: Default::default(),
        }
    }
}

impl WebState {
    fn slot_of(&self, id: &str) -> Option<usize> {
        self.slots.iter().position(|s| {
            s.thread.as_deref() == Some(id) && !matches!(s.phase, Phase::Empty | Phase::Failed)
        })
    }

    /// The least recently used slot that is not protected.
    fn victim(&self, protect: &[usize]) -> Option<usize> {
        (0..2)
            .filter(|i| !protect.contains(i))
            .min_by_key(|i| self.slots[*i].used)
    }
}

/// Platform to state.
impl WebState {
    pub(crate) fn reset_mailbox(&mut self) {
        let slots = std::array::from_fn(|index| Slot {
            rev: self.slots[index].rev.wrapping_add(1),
            ..Slot::default()
        });
        *self = Self {
            enabled: self.enabled,
            unavailable: self.unavailable,
            dark: Cell::new(self.dark.get()),
            slots,
            ..Self::default()
        };
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WebEvent {
    Enabled(bool),
    Loaded {
        slot: usize,
        rev: u64,
    },
    LoadFailed {
        slot: usize,
        rev: u64,
    },
    /// The WebContent process died.
    Terminated {
        slot: usize,
    },
    /// The page no longer confirmed the chosen link when it was about to open: nothing opened.
    LinkRefused,
    /// Link numbers of the visible links, in page order.
    Hints {
        slot: usize,
        rev: u64,
        tokens: Vec<usize>,
    },
}

/// A finished document (the html itself goes straight to the platform module).
#[derive(Clone, Debug)]
pub struct Built {
    pub slot: usize,
    pub rev: u64,
    pub id: String,
    pub msgs: Vec<String>,
    pub links: Vec<Link>,
}

/// Finished fragments for messages appended to a ready document.
#[derive(Clone, Debug)]
pub struct Appended {
    pub slot: usize,
    pub rev: u64,
    pub from: usize,
    pub ids: Vec<String>,
    pub base: usize,
    pub tail: Vec<Link>,
}

/// A finished replacement of one message: its new link tokens continue the table at `base`.
#[derive(Clone, Debug)]
pub struct Replaced {
    pub slot: usize,
    pub rev: u64,
    pub msg: String,
    pub base: usize,
    pub tail: Vec<Link>,
}

fn fail_text(b: &BodyState) -> Option<String> {
    match b {
        BodyState::Failed { offline: true } => Some("not downloaded (offline)".into()),
        BodyState::Failed { offline: false } => Some("download failed".into()),
        BodyState::Stopped => Some("sync stopped".into()),
        BodyState::Loading | BodyState::Queued => None,
    }
}

fn fails_of(bodies: &HashMap<String, BodyState>, ids: &[String]) -> Vec<(String, String)> {
    let mut v: Vec<_> = ids
        .iter()
        .filter_map(|k| bodies.get(k).and_then(fail_text).map(|t| (k.clone(), t)))
        .collect();
    v.sort();
    v
}

impl State {
    pub fn reader_thread_id(&self) -> Option<&str> {
        self.reader.as_ref().map(|r| r.detail.summary.id.as_str())
    }

    /// The slot showing the open thread, once its document is ready.
    pub fn web_shown_slot(&self) -> Option<usize> {
        if self.pane != Pane::Reader || !self.web.enabled || self.writing.editor.is_some() {
            return None;
        }
        let slot = self.web.visible?;
        let sl = &self.web.slots[slot];
        (sl.phase == Phase::Ready && sl.thread.as_deref() == self.reader_thread_id())
            .then_some(slot)
    }

    pub fn web_shown(&self) -> bool {
        self.web_shown_slot().is_some()
    }

    /// Records the app's appearance; true when it changed (the platform then switches the theme).
    pub fn note_theme(&self, dark: bool) -> bool {
        self.web.dark.replace(Some(dark)) != Some(dark)
    }

    pub fn web_set_enabled(&mut self, on: bool) {
        self.web.enabled = on;
        self.dirty = true;
    }

    /// The visible slot is still building or loading the open thread's document, and the wait is
    /// not yet long: the reader shows an empty viewport under its header rather than plain text
    /// that the document would replace a few milliseconds later.
    pub fn web_pending(&self) -> bool {
        if self.pane != Pane::Reader
            || !self.web.enabled
            || self.web.unavailable
            || self.web.slow
            || self.writing.editor.is_some()
        {
            return false;
        }
        let Some(slot) = self.web.visible else {
            return false;
        };
        let sl = &self.web.slots[slot];
        matches!(sl.phase, Phase::Building | Phase::Loading)
            && sl.thread.as_deref() == self.reader_thread_id()
    }

    /// The pending wait ran out: show the plain-text reader.
    pub fn web_pending_elapsed(&mut self) -> bool {
        self.web.pending_due.set(0.0);
        if self.web_pending() {
            self.web.slow = true;
            // Plain text is showing: a key pressed early must not jump the page when it arrives.
            self.web.buffered.borrow_mut().clear();
            self.dirty = true;
            return true;
        }
        false
    }

    /// Starts a new document revision in `slot` for `id`; `ids` are its messages.
    fn web_load(&mut self, slot: usize, id: &str, fresh: bool, ids: &[String]) -> Effect {
        let old_thread = self.web.slots[slot].thread.clone();
        if old_thread.as_deref() != Some(id) {
            let old = self.web.slots[slot].msgs.clone();
            self.forget_settled(&old);
        }
        let fails = fails_of(&self.bodies, ids);
        let s = &mut self.web.slots[slot];
        if fresh {
            s.crashes = 0;
        }
        s.thread = Some(id.to_string());
        s.rev += 1;
        s.phase = Phase::Building;
        s.links.clear();
        // Known from the start, so a message that changes while the document builds is queued.
        s.msgs = ids.to_vec();
        s.stale.clear();
        s.restore = false;
        s.append_inflight = 0;
        if self.web.visible == Some(slot) {
            self.web.slow = false;
        }
        Effect::LoadThread {
            slot,
            id: id.to_string(),
            rev: s.rev,
            fails,
        }
    }

    fn reader_ids(&self) -> Vec<String> {
        self.reader
            .as_ref()
            .map(|r| r.detail.messages.iter().map(|m| m.id.clone()).collect())
            .unwrap_or_default()
    }

    /// Open thread `id` (the reader is already set): show its slot, loading it when needed, then
    /// warm the neighbour. `retried`: bodies that had failed were forgotten, so a document that
    /// shows the failure is rebuilt.
    pub fn web_open(&mut self, id: &str, retried: bool) -> Vec<Effect> {
        if !self.web.enabled {
            return vec![];
        }
        self.web.tick += 1;
        self.web.buffered.borrow_mut().clear();
        let mut fx = Vec::new();
        let ids = self.reader_ids();
        let slot = match self.web.slot_of(id) {
            Some(i) if !retried => i,
            Some(i) => {
                fx.push(self.web_load(i, id, true, &ids));
                i
            }
            None => {
                let v = self.web.victim(&[]).unwrap_or(0);
                fx.push(self.web_load(v, id, true, &ids));
                v
            }
        };
        self.web.slots[slot].used = self.web.tick;
        self.web.visible = Some(slot);
        self.web.hint = None;
        if self.web.slots[slot].phase == Phase::Ready {
            fx.push(Effect::Promote(slot));
            fx.push(Effect::ReaderExpansion);
            fx.push(Effect::PushCursor);
        } else {
            self.web.slow = false;
            fx.push(Effect::HideWeb);
            fx.push(Effect::SchedulePending);
        }
        fx.extend(self.web_prefetch_next());
        fx
    }

    /// J/K and open: the neighbour in the direction of travel goes to the hidden slot.
    pub fn web_prefetch_next(&mut self) -> Vec<Effect> {
        let Some(r) = &self.reader else { return vec![] };
        let at = self
            .listing_index_of(&r.detail.summary.id)
            .unwrap_or(r.last_index) as i64;
        let target = at + self.web.dir;
        if target < 0 || target >= self.listing_total() as i64 {
            return vec![];
        }
        self.ensure_loaded(target as usize);
        let Some(id) = self.row_at(target as usize).map(|t| t.id.clone()) else {
            return vec![];
        };
        self.web_prefetch(&id)
    }

    /// Loads `id` into the hidden slot and asks for its last and unread missing bodies. The visible
    /// thread's own requests are emitted after these: the core serves the newest first.
    pub fn web_prefetch(&mut self, id: &str) -> Vec<Effect> {
        if !self.web.enabled || self.reader_thread_id() == Some(id) {
            return vec![];
        }
        if let Some(i) = self.web.slot_of(id) {
            self.web.tick += 1;
            self.web.slots[i].used = self.web.tick;
            return vec![];
        }
        let protect: Vec<usize> = self.web.visible.into_iter().collect();
        let Some(v) = self.web.victim(&protect) else {
            return vec![];
        };
        // Planning needs ids, unread flags and which bodies exist, not the bodies themselves.
        let Some(outline) = self.thread_outline(id).filter(|o| !o.is_empty()) else {
            return vec![];
        };
        // The evicted document's settled requests go first, so the budget below sees the truth.
        let old = std::mem::take(&mut self.web.slots[v].msgs);
        self.forget_settled(&old);
        self.web.tick += 1;
        let tick = self.web.tick;
        let last = outline.len() - 1;
        let online = self.mailbox_core(crate::unified::split(id).0).is_some();
        let mut budget = PREFETCH_BODIES
            .saturating_sub(self.prefetch_inflight())
            .min(MAX_BODY_REQUESTS.saturating_sub(self.inflight_total()));
        let mut fetch = Vec::new();
        // Newest first: the last message is what the reader lands on.
        for (i, m) in outline.iter().enumerate().rev() {
            if m.has_body || !(m.unread || i == last) || self.bodies.contains_key(&m.id) {
                continue;
            }
            if !online {
                self.bodies
                    .insert(m.id.clone(), BodyState::Failed { offline: true });
            } else if budget > 0 {
                budget -= 1;
                self.bodies.insert(m.id.clone(), BodyState::Loading);
                fetch.push(Effect::FetchBody(m.id.clone()));
            }
        }
        let ids: Vec<String> = outline.into_iter().map(|m| m.id).collect();
        let load = self.web_load(v, id, true, &ids);
        let s = &mut self.web.slots[v];
        s.used = tick;
        s.msgs = ids;
        let mut fx = vec![load];
        fx.extend(fetch);
        fx
    }

    /// Body requests in flight in the core, whoever asked for them.
    pub fn inflight_total(&self) -> usize {
        self.bodies
            .values()
            .filter(|b| **b == BodyState::Loading)
            .count()
    }

    /// In flight for messages the open thread does not own: prefetch's share.
    pub fn prefetch_inflight(&self) -> usize {
        let open: Vec<&str> = self
            .reader
            .as_ref()
            .map(|r| r.detail.messages.iter().map(|m| m.id.as_str()).collect())
            .unwrap_or_default();
        self.bodies
            .iter()
            .filter(|(id, b)| **b == BodyState::Loading && !open.contains(&id.as_str()))
            .count()
    }

    /// List pane: remember the selection to prefetch once the keys settle.
    pub fn web_note_selection(&mut self) -> Vec<Effect> {
        if !self.web.enabled || self.pane != Pane::List {
            return vec![];
        }
        self.web.prefetch_for = self.listing_selected().map(str::to_owned);
        vec![Effect::SchedulePrefetch]
    }

    /// The debounce elapsed.
    pub fn web_take_prefetch(&mut self) -> Vec<Effect> {
        match self.web.prefetch_for.take() {
            Some(id) if self.pane == Pane::List && self.listing_selected() == Some(&id) => {
                self.web_prefetch(&id)
            }
            _ => vec![],
        }
    }

    /// Back to the list: nothing visible, hints gone.
    pub fn web_close(&mut self) -> Vec<Effect> {
        self.web.visible = None;
        self.web.buffered.borrow_mut().clear();
        let had_hint = self.web.hint.take().is_some();
        self.web.link_status = None;
        if self.mode == Mode::Hint {
            self.mode = Mode::Normal;
        }
        let mut fx = vec![Effect::HideWeb];
        if had_hint {
            fx.push(Effect::HintsClear);
        }
        fx.extend(self.web_note_selection());
        fx
    }

    /// J/K moved on: remember the direction for the next prefetch.
    pub fn web_set_dir(&mut self, delta: i64) {
        self.web.dir = if delta < 0 { -1 } else { 1 };
    }

    /// A finished document. True when it is still wanted (the platform then loads the html).
    pub fn web_built(&mut self, b: Built) -> bool {
        let s = &mut self.web.slots[b.slot];
        if s.rev != b.rev || s.thread.as_deref() != Some(&b.id) || s.phase != Phase::Building {
            return false;
        }
        s.phase = Phase::Loading;
        s.msgs = b.msgs;
        s.links = b.links;
        true
    }

    /// The build failed: this thread falls back to plain text.
    pub fn web_build_failed(&mut self, slot: usize, rev: u64) {
        let s = &mut self.web.slots[slot];
        if s.rev == rev {
            s.phase = Phase::Failed;
            self.dirty = true;
            if self.web.visible == Some(slot) {
                self.web.buffered.borrow_mut().clear();
            }
        }
    }

    /// A finished one-message replacement. True when the platform should swap it in.
    pub fn web_replaced(&mut self, r: &Replaced) -> bool {
        let s = &mut self.web.slots[r.slot];
        if s.rev != r.rev || s.phase != Phase::Ready || s.links.len() != r.base {
            return false;
        }
        s.links.extend(r.tail.iter().cloned());
        true
    }

    /// Replace `msg` in the slot holding its thread, now or once the document is ready.
    fn web_replace(&mut self, slot: usize, msg: &str) -> Option<Effect> {
        let open_thread = self.reader_thread_id().map(String::from);
        let expanded = self
            .reader
            .as_ref()
            .is_some_and(|r| r.expanded.contains(msg));
        let fail = self.bodies.get(msg).and_then(fail_text);
        let s = &mut self.web.slots[slot];
        let Some(index) = s.msgs.iter().position(|m| m == msg) else {
            // A message whose fragment is still being appended: replaced once it is there.
            if s.phase == Phase::Ready && s.append_inflight > 0 && !s.stale.iter().any(|m| m == msg)
            {
                s.stale.push(msg.to_string());
            }
            return None;
        };
        match s.phase {
            Phase::Ready => {}
            Phase::Building | Phase::Loading => {
                if !s.stale.iter().any(|m| m == msg) {
                    s.stale.push(msg.to_string());
                }
                return None;
            }
            Phase::Empty | Phase::Failed => return None,
        }
        let is_open = s.thread == open_thread;
        Some(Effect::ReplaceMessage {
            slot,
            rev: s.rev,
            id: msg.to_string(),
            index,
            open: !is_open || expanded,
            fail,
        })
    }

    /// Messages of the open thread whose card changed: swap them into its slot.
    pub fn web_replace_open(&mut self, ids: &[String]) -> Vec<Effect> {
        let Some(slot) = self.web.visible else {
            return vec![];
        };
        if self.web.slots[slot].thread.as_deref() != self.reader_thread_id() {
            return vec![];
        }
        ids.iter()
            .filter_map(|m| self.web_replace(slot, m))
            .collect()
    }

    /// The open thread's message list changed shape: rebuild its document.
    pub fn web_rebuild_open(&mut self) -> Vec<Effect> {
        let (Some(slot), Some(id)) = (self.web.visible, self.reader_thread_id().map(String::from))
        else {
            return vec![];
        };
        if self.web.slots[slot].thread.as_deref() != Some(&id) || !self.web.enabled {
            return vec![];
        }
        self.web.hint = None;
        let fresh = self.web.slots[slot].phase == Phase::Failed;
        let ids = self.reader_ids();
        let was_ready = self.web.slots[slot].phase == Phase::Ready;
        let load = self.web_load(slot, &id, fresh, &ids);
        self.web.slots[slot].restore = was_ready;
        let mut fx = Vec::new();
        if was_ready {
            // Tagged with the revision about to load, so no other document can pick it up.
            fx.push(Effect::SavePosition {
                slot,
                rev: self.web.slots[slot].rev,
            });
        }
        fx.extend([load, Effect::HideWeb, Effect::SchedulePending]);
        fx
    }

    /// The open thread only gained messages at its end: add them to the document in place.
    pub fn web_append_open(&mut self, from: usize) -> Option<Effect> {
        let slot = self.web.visible?;
        let r = self.reader.as_ref()?;
        let s = &self.web.slots[slot];
        if !self.web.enabled
            || s.phase != Phase::Ready
            || s.thread.as_deref() != Some(r.detail.summary.id.as_str())
            || s.msgs.len() + s.append_inflight != from
        {
            return None;
        }
        let open: Vec<bool> = r.detail.messages[from..]
            .iter()
            .map(|m| r.expanded.contains(&m.id))
            .collect();
        self.web.slots[slot].append_inflight += open.len();
        let s = &self.web.slots[slot];
        Some(Effect::AppendMessages {
            slot,
            rev: s.rev,
            from,
            open,
        })
    }

    /// A finished append: the new messages and their links join the slot. `None` when no longer
    /// wanted; otherwise the replacements of messages that changed before their fragment arrived.
    pub fn web_appended(&mut self, a: &Appended) -> Option<Vec<Effect>> {
        let s = &mut self.web.slots[a.slot];
        if s.rev != a.rev
            || s.phase != Phase::Ready
            || s.msgs.len() != a.from
            || s.links.len() != a.base
        {
            return None;
        }
        s.msgs.extend(a.ids.iter().cloned());
        s.links.extend(a.tail.iter().cloned());
        s.append_inflight = s.append_inflight.saturating_sub(a.ids.len());
        let stale = std::mem::take(&mut s.stale);
        Some(
            stale
                .iter()
                .filter_map(|m| self.web_replace(a.slot, m))
                .collect(),
        )
    }

    /// A body arrived or failed for `id` (the table already says which): the documents of threads
    /// that are not open show it. The open thread's own card follows from its re-read.
    pub fn web_body_event(&mut self, id: &str) -> Vec<Effect> {
        let open = self.reader_thread_id().map(String::from);
        let mut fx = Vec::new();
        for slot in 0..2 {
            let s = &self.web.slots[slot];
            if s.thread == open || !s.msgs.iter().any(|m| m == id) {
                continue;
            }
            fx.extend(self.web_replace(slot, id));
        }
        fx
    }

    /// Hidden documents that contain any of `ids` are dropped: they show state that no longer holds.
    pub fn web_invalidate_hidden(&mut self, ids: &[String]) {
        let open = self.reader_thread_id().map(String::from);
        for slot in 0..2 {
            let s = &mut self.web.slots[slot];
            if s.thread != open && s.phase != Phase::Empty && s.msgs.iter().any(|m| ids.contains(m))
            {
                *s = Slot {
                    rev: s.rev,
                    used: s.used,
                    ..Slot::default()
                };
            }
        }
    }

    /// `ThreadsChanged`: hidden documents of changed threads are stale and will be rebuilt on use.
    pub fn web_threads_changed(&mut self, ids: &[String], full: bool) {
        let open = self.reader_thread_id().map(String::from);
        for slot in 0..2 {
            let s = &self.web.slots[slot];
            let changed = full || s.thread.as_ref().is_some_and(|t| ids.contains(t));
            if changed && s.thread != open && s.phase != Phase::Empty {
                let old = self.web.slots[slot].msgs.clone();
                self.forget_settled(&old);
                let s = &mut self.web.slots[slot];
                *s = Slot {
                    rev: s.rev,
                    used: s.used,
                    ..Slot::default()
                };
            }
        }
    }

    pub fn web_event(&mut self, ev: WebEvent) -> Vec<Effect> {
        match ev {
            WebEvent::Enabled(on) => {
                self.web_set_enabled(on);
                self.web.unavailable = !on;
                let mut fx = Vec::new();
                if on {
                    if let Some(d) = self.web.dark.get() {
                        fx.push(Effect::SetTheme(d));
                    }
                    // A thread opened while the pool was still attaching shows as plain text: load it.
                    if self.pane == Pane::Reader
                        && let Some(id) = self.reader_thread_id().map(String::from)
                    {
                        fx.extend(self.web_open(&id, false));
                    }
                }
                fx
            }
            WebEvent::Loaded { slot, rev } => {
                let s = &mut self.web.slots[slot];
                if s.rev != rev || s.phase != Phase::Loading {
                    return vec![];
                }
                s.phase = Phase::Ready;
                let stale = std::mem::take(&mut s.stale);
                self.dirty = true;
                let mut fx = Vec::new();
                for m in stale {
                    fx.extend(self.web_replace(slot, &m));
                }
                if self.web.visible == Some(slot) && self.web_shown() {
                    let restore = std::mem::take(&mut self.web.slots[slot].restore);
                    let land = self
                        .reader
                        .as_ref()
                        .filter(|r| r.cursor > 0 && !restore)
                        .and_then(|r| r.detail.messages.get(r.cursor))
                        .map(|m| Effect::ScrollMessage(m.id.clone()));
                    let mut head = vec![
                        Effect::Promote(slot),
                        Effect::ReaderExpansion,
                        Effect::PushCursor,
                    ];
                    // A fresh document starts at the top: land on the message the reader opened at.
                    head.extend(land);
                    head.extend(self.web.buffered.take());
                    head.extend(fx);
                    fx = head;
                }
                fx
            }
            WebEvent::LoadFailed { slot, rev } => {
                self.web_build_failed(slot, rev);
                vec![]
            }
            WebEvent::Terminated { slot } => {
                let Some(id) = self.web.slots[slot].thread.clone() else {
                    return vec![];
                };
                self.dirty = true;
                let on_screen =
                    self.web.visible == Some(slot) && self.reader_thread_id() == Some(&id);
                if !on_screen {
                    // A prefetched document: forget it. It is built again if it is wanted, and the
                    // visible reader never notices.
                    let old = self.web.slots[slot].msgs.clone();
                    self.forget_settled(&old);
                    let s = &mut self.web.slots[slot];
                    *s = Slot {
                        rev: s.rev,
                        used: s.used,
                        ..Slot::default()
                    };
                    return vec![Effect::HideSlot(slot)];
                }
                let s = &mut self.web.slots[slot];
                s.crashes += 1;
                if s.crashes > 1 {
                    s.phase = Phase::Failed;
                    self.notice = Some("web view crashed twice: showing plain text".into());
                    return vec![Effect::HideSlot(slot)];
                }
                let crashes = s.crashes;
                let ids = self.reader_ids();
                let fx = self.web_load(slot, &id, false, &ids);
                self.web.slots[slot].crashes = crashes;
                if self.web.hint.as_ref().is_some_and(|h| h.slot == slot) {
                    self.web.hint = None;
                    self.mode = Mode::Normal;
                }
                vec![Effect::HideSlot(slot), fx, Effect::SchedulePending]
            }
            WebEvent::LinkRefused => {
                self.notice = Some("link moved or hidden: not opened".into());
                self.dirty = true;
                vec![]
            }
            WebEvent::Hints { slot, rev, tokens } => self.hints_collected(slot, rev, tokens),
        }
    }

    // ---- link hints ---------------------------------------------------------

    pub fn start_hints(&mut self) -> Vec<Effect> {
        let Some(slot) = self.web_shown_slot() else {
            self.notice = Some("link hints need the HTML reader".into());
            return vec![];
        };
        self.mode = Mode::Hint;
        self.engine.reset();
        self.web.link_status = None;
        self.web.hint = Some(Hint {
            slot,
            rev: self.web.slots[slot].rev,
            phase: HintPhase::Collecting,
            items: vec![],
            typed: String::new(),
        });
        vec![Effect::HintsCollect]
    }

    fn hints_collected(&mut self, slot: usize, rev: u64, tokens: Vec<usize>) -> Vec<Effect> {
        let Some(h) = &mut self.web.hint else {
            return vec![];
        };
        if h.slot != slot || h.rev != rev || h.phase != HintPhase::Collecting {
            return vec![];
        }
        if tokens.is_empty() {
            self.notice = Some("no links in view".into());
            return self.leave_hints();
        }
        let labels = links::labels(tokens.len());
        h.items = labels.iter().cloned().zip(tokens).collect();
        h.phase = HintPhase::Active;
        self.dirty = true;
        vec![Effect::HintsShow(labels)]
    }

    pub fn leave_hints(&mut self) -> Vec<Effect> {
        self.web.hint = None;
        self.mode = Mode::Normal;
        self.engine.reset();
        self.dirty = true;
        vec![Effect::HintsClear]
    }

    /// A key while in hint mode that the keymap left alone: label characters, Backspace, Enter.
    pub fn hint_key(&mut self, key: Key) -> (bool, Vec<Effect>) {
        if key.mods().cmd {
            return (false, vec![]);
        }
        let Some(h) = self.web.hint.clone() else {
            return (true, self.leave_hints());
        };
        match (&h.phase, key.code()) {
            (HintPhase::Collecting, _) => (true, vec![]),
            (HintPhase::Confirm(n), Code::Enter) => {
                let n = *n;
                (true, self.open_link(h.slot, n))
            }
            (HintPhase::Confirm(_), _) => (true, vec![]),
            (HintPhase::Active, Code::Backspace) => {
                let hint = self.web.hint.as_mut().expect("checked");
                hint.typed.pop();
                let typed = hint.typed.clone();
                (true, vec![Effect::HintsFilter(typed)])
            }
            (HintPhase::Active, Code::Char(c)) if key.mods().is_none() || key.mods().shift => {
                let typed = format!("{}{}", h.typed, c.to_ascii_lowercase());
                let hit: Vec<&(String, usize)> = h
                    .items
                    .iter()
                    .filter(|(l, _)| l.starts_with(&typed))
                    .collect();
                match hit.as_slice() {
                    [] => {
                        self.notice = Some("no such hint".into());
                        (true, self.leave_hints())
                    }
                    [(l, n)] if *l == typed => {
                        let n = *n;
                        (true, self.choose_link(h.slot, n))
                    }
                    _ => {
                        self.web.hint.as_mut().expect("checked").typed = typed.clone();
                        (true, vec![Effect::HintsFilter(typed)])
                    }
                }
            }
            _ => (true, vec![]),
        }
    }

    /// A label was completed: show the link, open it or ask for a second key.
    fn choose_link(&mut self, slot: usize, n: usize) -> Vec<Effect> {
        let Some(link) = self.web.slots[slot].links.get(n).cloned() else {
            return self.leave_hints();
        };
        let st = links::status(&link);
        let needs_confirm = st.warn.is_some() && !st.refused;
        let refused = st.refused;
        self.web.link_status = Some(st);
        if refused {
            return self.leave_hints();
        }
        if needs_confirm {
            if let Some(h) = &mut self.web.hint {
                h.phase = HintPhase::Confirm(n);
            }
            self.dirty = true;
            return vec![Effect::HintsClear];
        }
        self.open_link(slot, n)
    }

    fn open_link(&mut self, slot: usize, n: usize) -> Vec<Effect> {
        let url = self.web.slots[slot].links.get(n).map(|l| l.url.clone());
        let mut fx = self.leave_hints();
        match url {
            Some(url) if links::openable(&url) => fx.push(Effect::OpenLink { slot, n, url }),
            _ => self.notice = Some("refused: only web and mail links open".into()),
        }
        fx
    }
}
