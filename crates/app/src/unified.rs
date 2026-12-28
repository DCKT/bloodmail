use std::collections::BTreeMap;
use std::path::PathBuf;

use mail_core::actor::CoreHandle;
use mail_core::ops::{GroupId, Op};
use mail_core::store::{Cursor, MessageStub, Store, ThreadDetail, ThreadScope, ThreadSummary};

use crate::state::State;

#[derive(Default)]
pub(crate) struct Unified {
    pub enabled: bool,
    pub event_epoch: u64,
    pub operation: u64,
    pub inverses: std::collections::VecDeque<(String, GroupId, GroupId)>,
    pub sessions: BTreeMap<String, Session>,
}

pub(crate) struct Session {
    pub path: PathBuf,
    pub store: Store,
    pub core: Option<CoreHandle>,
}

pub(crate) fn qualified(owner: &str, id: &str) -> String {
    format!("{owner}|{id}")
}

pub(crate) fn split(id: &str) -> (Option<&str>, &str) {
    id.rsplit_once('|')
        .map_or((None, id), |(owner, id)| (Some(owner), id))
}

fn tag(owner: Option<&str>, id: &mut String) {
    if let Some(owner) = owner {
        *id = qualified(owner, id);
    }
}

impl State {
    pub(crate) fn mailbox_store(&self, owner: Option<&str>) -> Option<&Store> {
        if owner.is_none() || owner == self.account.owner() {
            return self.db.as_ref();
        }
        self.unified
            .sessions
            .get(owner?)
            .map(|session| &session.store)
    }

    pub(crate) fn mailbox_core(&self, owner: Option<&str>) -> Option<&CoreHandle> {
        if owner.is_none() || owner == self.account.owner() {
            return self.core.as_ref().filter(|core| !core.is_stopped());
        }
        self.unified
            .sessions
            .get(owner?)?
            .core
            .as_ref()
            .filter(|core| !core.is_stopped())
    }

    pub(crate) fn mailbox_path(&self, owner: Option<&str>) -> Option<&PathBuf> {
        if owner.is_none() || owner == self.account.owner() {
            return self.db_path.as_ref();
        }
        self.unified
            .sessions
            .get(owner?)
            .map(|session| &session.path)
    }

    pub(crate) fn mailbox_sources(&self) -> Vec<(Option<&str>, &Store)> {
        if !self.unified.enabled {
            return self.db.iter().map(|store| (None, store)).collect();
        }
        let mut sources = Vec::new();
        if let Some(owner) = self.account.owner()
            && let Some(store) = &self.db
        {
            sources.push((Some(owner), store));
        }
        sources.extend(
            self.unified
                .sessions
                .iter()
                .map(|(owner, session)| (Some(owner.as_str()), &session.store)),
        );
        sources
    }

    pub(crate) fn thread_detail(&self, id: &str) -> mail_core::Result<Option<ThreadDetail>> {
        let (owner, raw) = split(id);
        let Some(store) = self.mailbox_store(owner) else {
            return Ok(None);
        };
        let Some(mut detail) = store.get_thread(raw)? else {
            return Ok(None);
        };
        tag(owner, &mut detail.summary.id);
        for message in &mut detail.messages {
            tag(owner, &mut message.id);
            tag(owner, &mut message.thread_id);
        }
        Ok(Some(detail))
    }

    pub(crate) fn thread_outline(&self, id: &str) -> Option<Vec<MessageStub>> {
        let (owner, raw) = split(id);
        let mut outline = self.mailbox_store(owner)?.thread_outline(raw).ok()?;
        for message in &mut outline {
            tag(owner, &mut message.id);
        }
        Some(outline)
    }

    pub(crate) fn list_by_ids(
        &self,
        scope: ThreadScope<'_>,
        ids: &[String],
    ) -> mail_core::Result<Vec<ThreadSummary>> {
        let mut groups = BTreeMap::<_, Vec<_>>::new();
        for id in ids {
            let (owner, raw) = split(id);
            groups.entry(owner).or_default().push(raw.to_owned());
        }
        let mut rows = Vec::new();
        for (owner, group) in groups {
            if matches!(self.mailbox, crate::state::MailboxView::Label { .. })
                && owner.is_some()
                && owner != self.account.owner()
            {
                continue;
            }
            if let Some(store) = self.mailbox_store(owner) {
                let fresh = store.list_threads_by_ids(scope, &group)?;
                rows.extend(fresh.into_iter().map(|mut row| {
                    tag(owner, &mut row.id);
                    row
                }));
            }
        }
        rows.retain(|row| self.in_snooze_scope(&row.id));
        rows.sort_by(|a, b| b.last_date.cmp(&a.last_date).then_with(|| b.id.cmp(&a.id)));
        Ok(rows)
    }

    pub(crate) fn listing_sources(&self) -> impl Iterator<Item = (Option<&str>, &Store)> {
        self.mailbox_sources().into_iter().filter(|(owner, _)| {
            !matches!(self.mailbox, crate::state::MailboxView::Label { .. })
                || owner.is_none()
                || *owner == self.account.owner()
        })
    }

    pub(crate) fn unified_index(&self) -> mail_core::Result<Vec<(Cursor, bool)>> {
        let deadlines = self.snapshot_deadlines();
        read_index(
            self.listing_sources(),
            self.mailbox.scope(),
            deadlines.as_deref(),
        )
    }
}

/// A dense single Inbox needs its exclusions and Snoozed needs its members.
/// Both are restricted to current Inbox rows named in the sidecar.
pub(crate) fn read_index<'a>(
    sources: impl IntoIterator<Item = (Option<&'a str>, &'a Store)>,
    scope: ThreadScope<'_>,
    deadlines: Option<&[String]>,
) -> mail_core::Result<Vec<(Cursor, bool)>> {
    let mut rows = Vec::new();
    for (owner, store) in sources {
        let local = if let Some(ids) = deadlines {
            let ids = ids
                .iter()
                .filter_map(|id| {
                    let (who, raw) = split(id);
                    (who == owner).then(|| raw.to_owned())
                })
                .collect::<Vec<_>>();
            store
                .list_threads_by_ids(scope, &ids)?
                .into_iter()
                .map(|r| (r.cursor(), r.unread()))
                .collect()
        } else {
            store.mailbox_index(scope)?
        };
        rows.extend(local.into_iter().map(|(mut cursor, unread)| {
            tag(owner, &mut cursor.thread_id);
            (cursor, unread)
        }));
    }
    rows.sort_by(|(a, _), (b, _)| {
        b.last_date
            .cmp(&a.last_date)
            .then_with(|| b.thread_id.cmp(&a.thread_id))
    });
    Ok(rows)
}

pub(crate) fn operation_thread(op: &mut Op) -> &mut String {
    match op {
        Op::Archive { thread }
        | Op::MoveToInbox { thread }
        | Op::Trash { thread }
        | Op::Untrash { thread }
        | Op::Spam { thread }
        | Op::NotSpam { thread }
        | Op::Star { thread }
        | Op::Unstar { thread }
        | Op::Read { thread }
        | Op::Unread { thread }
        | Op::AddLabel { thread, .. }
        | Op::RemoveLabel { thread, .. } => thread,
    }
}

impl State {
    pub(crate) fn apply_mailbox_events(
        &mut self,
        owner: &str,
        secondary: bool,
        events: Vec<mail_core::actor::Event>,
    ) -> Vec<crate::reduce::Effect> {
        use mail_core::actor::Event;
        let mut routed = Vec::new();
        let mut effects = Vec::new();
        for event in events {
            routed.push(match event {
                Event::ThreadsChanged { ids, full_reload } => Event::ThreadsChanged {
                    ids: ids.into_iter().map(|id| qualified(owner, &id)).collect(),
                    full_reload,
                },
                Event::BodyReady(id) => Event::BodyReady(qualified(owner, &id)),
                Event::BodyFailed { id, offline } => Event::BodyFailed {
                    id: qualified(owner, &id),
                    offline,
                },
                Event::RemoteSearchFinished {
                    generation,
                    ids,
                    failed,
                } => {
                    effects.extend(self.complete_mailbox_search(owner, generation, ids, failed));
                    continue;
                }
                Event::AuthRequired | Event::Stopped if secondary => {
                    effects.extend(self.fail_mailbox_search(owner));
                    if matches!(event, Event::AuthRequired) {
                        self.notice =
                            Some(format!("Reconnect {owner} to keep this mailbox in sync"));
                        self.dirty = true;
                    }
                    if matches!(event, Event::Stopped)
                        && let Some(session) = self.unified.sessions.get_mut(owner)
                    {
                        session.core = None;
                    }
                    continue;
                }
                Event::OpFailed {
                    group,
                    thread,
                    reason,
                } => {
                    let mapped = self
                        .undo_history
                        .iter()
                        .find(|action| {
                            action
                                .routes
                                .iter()
                                .any(|(source, id)| source == owner && *id == group)
                        })
                        .map(|action| action.group)
                        .or_else(|| {
                            self.unified
                                .inverses
                                .iter()
                                .find(|(source, id, _)| source == owner && *id == group)
                                .map(|(_, _, global)| *global)
                        });
                    Event::OpFailed {
                        group: mapped.unwrap_or(GroupId(0)),
                        thread: qualified(owner, &thread),
                        reason,
                    }
                }
                Event::Undone { .. } => continue,
                Event::SyncState(_) | Event::OpsPending(_) if secondary => continue,
                Event::DraftsChanged
                | Event::SendQueued { .. }
                | Event::Sent { .. }
                | Event::SendFailed { .. }
                    if self.writing.owner.as_deref().or(self.account.owner()) != Some(owner) =>
                {
                    continue;
                }
                event => event,
            });
        }
        effects.extend(self.apply_events(routed));
        effects
    }
}
