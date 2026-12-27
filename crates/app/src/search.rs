//! Local search state and its bounded worker.

use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};

use keymap::Mode;
use mail_core::store::{SearchHit, Store};
use rune::TextEdit;

use crate::reduce::Effect;
use crate::state::{Pane, Reader, State, Sync};

pub const RESULT_LIMIT: u32 = 200;

pub struct Prompt {
    pub edit: TextEdit,
    previous_mode: Mode,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Loading,
    Local,
    Error(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteStatus {
    Unavailable,
    Loading,
    Complete,
    Failed,
}

pub struct Results {
    pub query: String,
    pub status: Status,
    pub hits: Vec<SearchHit>,
    pub remote_status: RemoteStatus,
    local_hits: Vec<SearchHit>,
    remote_hits: Vec<SearchHit>,
    remote_ids: Vec<String>,
    pub selected: Option<String>,
    pub marked: BTreeSet<String>,
    origin: Option<Reader>,
}

#[derive(Default)]
pub struct Search {
    pub(crate) saved: Option<crate::saved_search::Dialog>,
    pub prompt: Option<Prompt>,
    pub results: Option<Results>,
    generation: u64,
    remote_generation: u64,
    awaiting_remote: BTreeSet<String>,
    remote_failed: bool,
    running: bool,
    refresh_pending: bool,
    pub(crate) worker: Option<Worker>,
    worker_error: Option<String>,
}

impl Search {
    pub(crate) fn set_worker(&mut self, worker: std::io::Result<Worker>) {
        self.worker = None;
        self.worker_error = None;
        match worker {
            Ok(worker) => self.worker = Some(worker),
            Err(error) => self.worker_error = Some(format!("Search worker unavailable: {error}")),
        }
    }
}

impl Results {
    pub fn local_count(&self) -> usize {
        self.local_hits.len()
    }
}

impl State {
    fn can_search(&self) -> bool {
        self.writing.editor.is_none() && !self.writing.drafts && self.picker.is_none()
    }

    pub fn open_search(&mut self) -> Vec<Effect> {
        if !self.can_search() || self.search.prompt.is_some() {
            return vec![];
        }
        let query = self
            .search
            .results
            .as_ref()
            .map_or("", |results| &results.query);
        self.search.prompt = Some(Prompt {
            edit: TextEdit::new(query),
            previous_mode: self.mode,
        });
        self.engine.reset();
        self.dirty = true;
        vec![Effect::FocusSearch]
    }

    pub fn search_focus(&mut self, focused: bool) {
        if focused && self.search.prompt.is_some() {
            self.mode = Mode::Insert;
            self.engine.reset();
        } else if !focused {
            self.cancel_search_prompt();
        }
    }

    pub fn cancel_search_prompt(&mut self) {
        if let Some(prompt) = self.search.prompt.take() {
            self.mode = prompt.previous_mode;
            self.engine.reset();
            self.dirty = true;
        }
    }

    pub fn confirm_search_prompt(&mut self) -> Vec<Effect> {
        let Some(prompt) = self.search.prompt.take() else {
            return vec![];
        };
        self.mode = prompt.previous_mode;
        if prompt.edit.text.trim().is_empty() {
            self.engine.reset();
            self.dirty = true;
            return vec![Effect::Blur];
        }
        self.submit_search(&prompt.edit.text)
    }

    pub fn submit_search(&mut self, query: &str) -> Vec<Effect> {
        if query.trim().is_empty() || !self.can_search() {
            return vec![];
        }
        self.search.remote_generation = self.search.remote_generation.wrapping_add(1);
        self.listing_epoch = self.listing_epoch.wrapping_add(1);
        self.search.awaiting_remote = if self.unified.enabled {
            self.mailbox_sources()
                .into_iter()
                .filter_map(|(owner, _)| owner)
                .filter(|owner| {
                    self.mailbox_core(Some(owner)).is_some()
                        && (Some(*owner) != self.account.owner()
                            || !matches!(self.sync, Sync::Offline | Sync::SignedOut))
                })
                .map(str::to_owned)
                .collect()
        } else {
            BTreeSet::new()
        };
        self.search.remote_failed = false;
        let online = if self.unified.enabled {
            !self.search.awaiting_remote.is_empty()
        } else {
            self.core.is_some() && !matches!(self.sync, Sync::Offline | Sync::SignedOut)
        };
        self.search.prompt = None;
        self.search.running = false;
        self.search.refresh_pending = false;
        self.writing.reply_request = None;
        self.writing.forwarding = None;
        let origin = if let Some(old) = self.search.results.take() {
            old.origin
        } else {
            self.reader.take()
        };
        self.reader = None;
        self.pane = Pane::List;
        self.mode = Mode::Normal;
        self.engine.reset();
        self.visual = None;
        self.dirty = true;
        self.rows_rev += 1;
        self.search.results = Some(Results {
            query: query.into(),
            status: self
                .search
                .worker_error
                .clone()
                .map_or(Status::Loading, Status::Error),
            hits: vec![],
            remote_status: if online {
                RemoteStatus::Loading
            } else {
                RemoteStatus::Unavailable
            },
            local_hits: vec![],
            remote_hits: vec![],
            remote_ids: vec![],
            selected: None,
            marked: BTreeSet::new(),
            origin,
        });
        let mut effects = vec![Effect::Blur];
        effects.extend(self.refresh_search());
        if online {
            effects.push(Effect::RunRemoteSearch {
                generation: self.search.remote_generation,
                query: query.into(),
            });
        } else {
            effects.push(Effect::CancelRemoteSearch);
        }
        effects.extend(self.web_close());
        effects
    }

    pub fn refresh_search(&mut self) -> Option<Effect> {
        let results = self.search.results.as_ref()?;
        if self.search.worker_error.is_some() {
            return None;
        }
        if self.search.running {
            self.search.refresh_pending = true;
            return None;
        }
        self.search.running = true;
        self.search.generation = self.search.generation.wrapping_add(1);
        Some(Effect::RunSearch {
            generation: self.search.generation,
            query: results.query.clone(),
        })
    }

    pub fn complete_search(
        &mut self,
        generation: u64,
        response: Result<Vec<SearchHit>, String>,
    ) -> Vec<Effect> {
        if generation != self.search.generation {
            return vec![];
        }
        let Some(results) = &mut self.search.results else {
            return vec![];
        };
        match response {
            Ok(hits) => {
                results.local_hits = hits;
                results.status = Status::Local;
            }
            Err(error) => {
                results.status = Status::Error(error);
                results.local_hits.clear();
            }
        }
        self.search.running = false;
        let mut effects = self.merge_search_hits();
        if std::mem::take(&mut self.search.refresh_pending) {
            effects.extend(self.refresh_search());
        }
        effects
    }

    pub fn complete_remote_search(
        &mut self,
        generation: u64,
        ids: Vec<String>,
        failed: bool,
    ) -> Vec<Effect> {
        let Some(results) = &mut self.search.results else {
            return vec![];
        };
        if generation != self.search.remote_generation
            || results.remote_status != RemoteStatus::Loading
        {
            return vec![];
        }
        let mut seen = HashSet::new();
        results.remote_ids = ids
            .into_iter()
            .filter(|id| seen.insert(id.clone()))
            .collect();
        results.remote_status = if failed {
            RemoteStatus::Failed
        } else {
            RemoteStatus::Complete
        };
        self.dirty = true;
        self.refresh_remote_search(&[], true)
    }

    pub(crate) fn refresh_search_worker(&mut self) {
        let Some(handle) = self.unread_handle.clone() else {
            return;
        };
        let sources = self
            .mailbox_sources()
            .into_iter()
            .filter_map(|(owner, _)| {
                self.mailbox_path(owner)
                    .cloned()
                    .map(|path| (owner.map(str::to_owned), path))
            })
            .collect();
        self.search
            .set_worker(Worker::spawn_sources(sources, handle));
    }

    pub(crate) fn start_remote_search(&self, generation: u64, query: String) {
        if self.unified.enabled {
            for owner in &self.search.awaiting_remote {
                if let Some(core) = self.mailbox_core(Some(owner)) {
                    core.search_remote(generation, query.clone());
                }
            }
        } else if let Some(core) = &self.core {
            core.search_remote(generation, query);
        }
    }

    pub(crate) fn complete_mailbox_search(
        &mut self,
        owner: &str,
        generation: u64,
        ids: Vec<String>,
        failed: bool,
    ) -> Vec<Effect> {
        if generation != self.search.remote_generation || !self.search.awaiting_remote.remove(owner)
        {
            return vec![];
        }
        let Some(results) = &mut self.search.results else {
            return vec![];
        };
        results.remote_ids.extend(
            ids.into_iter()
                .map(|id| crate::unified::qualified(owner, &id)),
        );
        self.search.remote_failed |= failed;
        if self.search.awaiting_remote.is_empty() {
            results.remote_status = if self.search.remote_failed {
                RemoteStatus::Failed
            } else {
                RemoteStatus::Complete
            };
        }
        self.dirty = true;
        self.refresh_remote_search(&[], true)
    }

    pub(crate) fn fail_mailbox_search(&mut self, owner: &str) -> Vec<Effect> {
        self.complete_mailbox_search(owner, self.search.remote_generation, vec![], true)
    }

    pub(crate) fn fail_pending_remote_search(&mut self) -> Vec<Effect> {
        if self.unified.enabled {
            return self
                .account
                .owner()
                .map(str::to_owned)
                .map_or_else(Vec::new, |owner| self.fail_mailbox_search(&owner));
        }
        let Some(results) = &mut self.search.results else {
            return vec![];
        };
        if results.remote_status != RemoteStatus::Loading {
            return vec![];
        }
        results.remote_status = RemoteStatus::Failed;
        self.dirty = true;
        vec![Effect::CancelRemoteSearch]
    }

    #[cfg(any(debug_assertions, feature = "tooling"))]
    pub(crate) fn fixture_remote_result(&mut self) -> Vec<Effect> {
        let Some(results) = &mut self.search.results else {
            return vec![];
        };
        results.remote_status = RemoteStatus::Loading;
        self.apply_event(mail_core::actor::Event::RemoteSearchFinished {
            generation: self.search.remote_generation,
            ids: vec!["t00000".into(), "s00000".into()],
            failed: false,
        })
    }

    pub(crate) fn refresh_remote_search(&mut self, ids: &[String], all: bool) -> Vec<Effect> {
        let Some(results) = &self.search.results else {
            return vec![];
        };
        if !all && !results.remote_ids.iter().any(|id| ids.contains(id)) {
            return vec![];
        }
        let mut group = std::collections::BTreeMap::<_, Vec<_>>::new();
        for id in &results.remote_ids {
            let (owner, raw) = crate::unified::split(id);
            group.entry(owner).or_default().push(raw.to_owned());
        }
        let mut failed = false;
        let mut summaries = Vec::new();
        for (owner, ids) in group {
            let Some(db) = self.mailbox_store(owner) else {
                continue;
            };
            match db.remote_search_summaries(&results.query, &ids) {
                Ok(rows) => summaries.extend(rows.into_iter().map(|mut row| {
                    if let Some(owner) = owner {
                        row.id = crate::unified::qualified(owner, &row.id);
                    }
                    row
                })),
                Err(_) => failed = true,
            }
        }
        if self.unified.enabled {
            summaries.sort_by(|a, b| b.last_date.cmp(&a.last_date).then_with(|| b.id.cmp(&a.id)));
        }
        let results = self.search.results.as_mut().expect("checked above");
        if failed {
            results.remote_status = RemoteStatus::Failed;
            self.dirty = true;
        }
        let hits: Vec<_> = summaries
            .into_iter()
            .map(|thread| SearchHit {
                excerpt: thread.snippet.clone(),
                thread,
            })
            .collect();
        if results.remote_hits == hits {
            return vec![];
        }
        results.remote_hits = hits;
        self.merge_search_hits()
    }

    fn merge_search_hits(&mut self) -> Vec<Effect> {
        let Some(results) = &mut self.search.results else {
            return vec![];
        };
        let old_index = results
            .hits
            .iter()
            .position(|hit| results.selected.as_deref() == Some(&hit.thread.id))
            .unwrap_or(0);
        let local_ids: HashSet<_> = results
            .local_hits
            .iter()
            .map(|hit| &hit.thread.id)
            .collect();
        results.hits.clone_from(&results.local_hits);
        results.hits.extend(
            results
                .remote_hits
                .iter()
                .filter(|hit| !local_ids.contains(&hit.thread.id))
                .cloned(),
        );
        let contains = |id: &str| results.hits.iter().any(|hit| hit.thread.id == id);
        if !results.selected.as_deref().is_some_and(contains) {
            results.selected = results
                .hits
                .get(old_index.min(results.hits.len().saturating_sub(1)))
                .map(|hit| hit.thread.id.clone());
        }
        results.marked.retain(|id| contains(id));
        if self
            .visual
            .as_ref()
            .is_some_and(|visual| !contains(&visual.anchor))
        {
            self.visual = None;
            if self.mode == Mode::Visual {
                self.mode = Mode::Normal;
            }
            if let Some(prompt) = &mut self.search.prompt
                && prompt.previous_mode == Mode::Visual
            {
                prompt.previous_mode = Mode::Normal;
            }
            self.engine.reset();
        }
        if let Some(index) = self
            .reader_thread_id()
            .and_then(|id| self.listing_index_of(id))
            && let Some(reader) = &mut self.reader
        {
            reader.last_index = index;
        }
        self.rows_rev += 1;
        self.dirty = true;
        self.search_scroll_selection()
    }

    fn search_scroll_selection(&mut self) -> Vec<Effect> {
        let mut effects = Vec::new();
        if let Some(id) = self.listing_selected() {
            effects.push(Effect::ScrollList(id.into()));
        }
        effects.extend(self.web_note_selection());
        effects
    }

    pub fn dismiss_search(&mut self) -> Vec<Effect> {
        self.leave_search(true)
    }

    pub(crate) fn leave_search(&mut self, restore_reader: bool) -> Vec<Effect> {
        self.cancel_search_prompt();
        let Some(results) = self.search.results.take() else {
            return vec![];
        };
        self.listing_epoch = self.listing_epoch.wrapping_add(1);
        self.search.generation = self.search.generation.wrapping_add(1);
        self.rows_rev += 1;
        self.dirty = true;
        self.visual = None;
        self.picker = None;
        self.writing.reply_request = None;
        self.writing.forwarding = None;
        self.mode = Mode::Normal;
        self.engine.reset();
        self.search.running = false;
        self.search.refresh_pending = false;
        self.reader = results
            .origin
            .filter(|reader| restore_reader && self.in_snooze_scope(&reader.detail.summary.id));
        self.pane = if self.reader.is_some() {
            Pane::Reader
        } else {
            Pane::List
        };
        let mut effects = vec![
            Effect::CancelSearch,
            Effect::CancelRemoteSearch,
            Effect::Blur,
        ];
        effects.extend(self.web_close());
        if self.reader.is_some() {
            effects.extend(self.refresh_reader());
        }
        if let Some(id) = self.reader_thread_id().map(str::to_owned) {
            effects.extend(self.web_open(&id, false));
            effects.extend(self.ensure_bodies());
        }
        effects.extend(self.search_scroll_selection());
        effects
    }
}

struct Request {
    generation: u64,
    query: String,
}

#[derive(Default)]
struct Queue {
    latest: Option<Request>,
    closed: bool,
}

pub(crate) struct Worker {
    queue: Arc<(Mutex<Queue>, Condvar)>,
}

impl Worker {
    pub(crate) fn spawn(path: PathBuf, handle: rune::AppHandle<State>) -> std::io::Result<Self> {
        Self::spawn_sources(vec![(None, path)], handle)
    }

    pub(crate) fn spawn_sources(
        sources: Vec<(Option<String>, PathBuf)>,
        handle: rune::AppHandle<State>,
    ) -> std::io::Result<Self> {
        let queue: Arc<(Mutex<Queue>, Condvar)> = Arc::default();
        let worker_queue = queue.clone();
        std::thread::Builder::new()
            .name("rune-mail-search".into())
            .spawn(move || {
                let (lock, wake) = &*worker_queue;
                let mut sources: Vec<_> = sources
                    .into_iter()
                    .map(|(owner, path)| (owner, path, None))
                    .collect();
                loop {
                    let request = {
                        let queue = lock.lock().unwrap();
                        let mut queue = wake
                            .wait_while(queue, |q| !q.closed && q.latest.is_none())
                            .unwrap();
                        if queue.closed {
                            return;
                        }
                        queue.latest.take().unwrap()
                    };
                    let response = (|| {
                        let mut hits = Vec::new();
                        for (owner, path, reader) in &mut sources {
                            if reader.is_none() {
                                *reader = Some(Store::open_readonly(path)?);
                            }
                            let db = reader.as_ref().expect("opened");
                            hits.extend(db.search(&request.query, RESULT_LIMIT)?.into_iter().map(
                                |mut hit| {
                                    if let Some(owner) = owner {
                                        hit.thread.id =
                                            crate::unified::qualified(owner, &hit.thread.id);
                                    }
                                    hit
                                },
                            ));
                        }
                        if sources.len() > 1 {
                            hits.sort_by(|a, b| {
                                b.thread
                                    .last_date
                                    .cmp(&a.thread.last_date)
                                    .then_with(|| b.thread.id.cmp(&a.thread.id))
                            });
                            hits.truncate(RESULT_LIMIT as usize);
                        }
                        Ok::<_, mail_core::Error>(hits)
                    })()
                    .map_err(|error| error.to_string());
                    handle.update_if(move |s, tx| {
                        let effects = s.complete_search(request.generation, response);
                        let redraw = std::mem::take(&mut s.dirty) || !effects.is_empty();
                        crate::keys::apply(s, effects, tx);
                        redraw
                    });
                }
            })?;
        Ok(Self { queue })
    }

    pub(crate) fn submit(&self, generation: u64, query: String) {
        self.queue.0.lock().unwrap().latest = Some(Request { generation, query });
        self.queue.1.notify_one();
    }

    pub(crate) fn cancel(&self) {
        self.queue.0.lock().unwrap().latest = None;
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.queue.0.lock().unwrap().closed = true;
        self.queue.1.notify_one();
    }
}
