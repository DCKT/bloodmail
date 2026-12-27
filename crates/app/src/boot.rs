//! Startup wiring: database, keys, core, and the Rune app.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mail_core::actor::Event;
use mail_core::store::{Cursor, Store, default_db_path};
use rune::{App, AppHandle, AppSpec};

use crate::keys;
use crate::state::{Keys, State, Sync};
use crate::view;

/// Merges every `ThreadsChanged` of a drained batch into one (they are hints) and keeps the
/// other events in order after it.
pub fn coalesce(events: Vec<Event>) -> Vec<Event> {
    let mut ids: Vec<String> = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut full = false;
    let mut seen = false;
    let mut rest = Vec::new();
    for e in events {
        match e {
            Event::ThreadsChanged {
                ids: i,
                full_reload,
            } => {
                seen = true;
                full |= full_reload;
                for id in i {
                    if seen_ids.insert(id.clone()) {
                        ids.push(id);
                    }
                }
            }
            other => rest.push(other),
        }
    }
    let mut out = Vec::new();
    if seen {
        out.push(Event::ThreadsChanged {
            ids,
            full_reload: full,
        });
    }
    out.extend(rest);
    out
}

pub(crate) fn offline_mode() -> bool {
    std::env::var_os("RUNE_MAIL_OFFLINE").is_some_and(|v| !v.is_empty() && v != "0")
}

pub(crate) fn event_sink(
    handle: AppHandle<State>,
    epoch: Option<u64>,
) -> impl Fn(Event) + Send + std::marker::Sync + 'static {
    event_sink_from(handle, epoch, None)
}

pub(crate) fn secondary_event_sink(
    handle: AppHandle<State>,
    epoch: u64,
    owner: String,
) -> impl Fn(Event) + Send + std::marker::Sync + 'static {
    event_sink_from(handle, None, Some((epoch, owner)))
}

fn event_sink_from(
    handle: AppHandle<State>,
    epoch: Option<u64>,
    source: Option<(u64, String)>,
) -> impl Fn(Event) + Send + std::marker::Sync + 'static {
    let queue: Arc<Mutex<Vec<Event>>> = Arc::default();
    move |event| {
        let first = {
            let mut queue = queue.lock().unwrap_or_else(|e| e.into_inner());
            queue.push(event);
            queue.len() == 1
        };
        if first {
            let queue = queue.clone();
            let source = source.clone();
            handle.update_if(move |s: &mut State, tx| {
                let batch = std::mem::take(&mut *queue.lock().unwrap_or_else(|e| e.into_inner()));
                if epoch.is_some_and(|epoch| s.account.core_epoch != epoch)
                    || source.as_ref().is_some_and(|(epoch, _)| {
                        !s.unified.enabled || s.unified.event_epoch != *epoch
                    })
                {
                    return false;
                }
                let new_mail = batch
                    .iter()
                    .filter_map(|event| match event {
                        Event::NewInboxMail(count) => Some(*count),
                        _ => None,
                    })
                    .sum();
                let events = coalesce(batch);
                let owner = source
                    .as_ref()
                    .map(|(_, owner)| owner.as_str())
                    .or_else(|| s.account.owner())
                    .map(str::to_owned);
                let fx = match owner {
                    Some(owner) if s.unified.enabled => {
                        s.apply_mailbox_events(&owner, source.is_some(), events)
                    }
                    _ => s.apply_events(events),
                };
                if s.settings.notifications && s.account.phase == crate::account::Phase::Connected {
                    crate::notifications::deliver(new_mail);
                }
                let redraw = std::mem::take(&mut s.dirty) || !fx.is_empty();
                keys::apply(s, fx, tx);
                redraw
            });
        }
    }
}

pub(crate) struct MailboxIndex {
    pub cursors: Vec<Cursor>,
    pub unread: HashSet<String>,
}

impl From<Vec<(Cursor, bool)>> for MailboxIndex {
    fn from(rows: Vec<(Cursor, bool)>) -> Self {
        let mut cursors = Vec::with_capacity(rows.len());
        let mut unread = HashSet::new();
        for (cursor, is_unread) in rows {
            if is_unread {
                unread.insert(cursor.thread_id.clone());
            }
            cursors.push(cursor);
        }
        Self { cursors, unread }
    }
}

/// Loads the Inbox unread set or the ordered keys for a selected mailbox.
pub(crate) fn load_mailbox_in_background(
    indexed: bool,
    path: std::path::PathBuf,
    handle: AppHandle<State>,
    mailbox: crate::state::MailboxView,
    epoch: u64,
) {
    enum Snapshot {
        Inbox(Vec<String>),
        Folder(MailboxIndex),
    }

    let failure_handle = handle.clone();
    let started = std::thread::Builder::new()
        .name("rune-mail-mailbox".into())
        .spawn(move || {
            let loaded = Store::open_readonly(&path).and_then(|db| {
                if !indexed {
                    db.unread_thread_ids(mailbox.scope()).map(Snapshot::Inbox)
                } else {
                    db.mailbox_index(mailbox.scope())
                        .map(|rows| Snapshot::Folder(rows.into()))
                }
            });
            handle.update_if(move |s: &mut State, tx| {
                if s.unread_epoch != epoch {
                    return false;
                }
                match loaded {
                    Ok(Snapshot::Inbox(ids)) => {
                        if s.set_unread(ids) {
                            s.start_mailbox_load();
                        }
                    }
                    Ok(Snapshot::Folder(rows)) => {
                        s.install_mailbox_index(rows);
                        if !s.writing.drafts
                            && s.search.results.is_none()
                            && let Some(id) = s.listing_selected()
                        {
                            tx.scroll_into_view(id);
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%error, "mailbox snapshot failed");
                        s.unread_load_failed();
                    }
                }
                std::mem::take(&mut s.dirty)
            });
        });
    if let Err(error) = started {
        tracing::warn!(%error, "could not start mailbox snapshot");
        failure_handle.update_if(move |s, _| {
            if s.unread_epoch != epoch {
                return false;
            }
            s.unread_load_failed();
            true
        });
    }
}

pub(crate) fn load_unified_in_background(
    sources: Vec<(std::path::PathBuf, String)>,
    handle: AppHandle<State>,
    mailbox: crate::state::MailboxView,
    epoch: u64,
) {
    let failure = handle.clone();
    if std::thread::Builder::new()
        .name("rune-mail-mailbox".into())
        .spawn(move || {
            let read = || -> mail_core::Result<Vec<(Cursor, bool)>> {
                let mut rows = Vec::new();
                for (path, owner) in sources {
                    let db = Store::open_readonly(&path)?;
                    rows.extend(db.mailbox_index(mailbox.scope())?.into_iter().map(
                        |(mut cursor, unread)| {
                            cursor.thread_id = crate::unified::qualified(&owner, &cursor.thread_id);
                            (cursor, unread)
                        },
                    ));
                }
                rows.sort_by(|(a, _), (b, _)| {
                    b.last_date
                        .cmp(&a.last_date)
                        .then_with(|| b.thread_id.cmp(&a.thread_id))
                });
                Ok(rows)
            };
            let result = read();
            handle.update_if(move |s, tx| {
                if s.unread_epoch != epoch {
                    return false;
                }
                match result {
                    Ok(rows) => {
                        s.install_mailbox_index(rows.into());
                        if let Some(id) = s.listing_selected() {
                            keys::apply(s, vec![crate::reduce::Effect::ScrollList(id.into())], tx);
                        }
                    }
                    Err(_) => s.unread_load_failed(),
                }
                true
            });
        })
        .is_err()
    {
        failure.update_if(move |s, _| {
            if s.unread_epoch != epoch {
                return false;
            }
            s.unread_load_failed();
            true
        });
    }
}

pub(crate) fn load_correspondents_in_background(
    path: std::path::PathBuf,
    handle: AppHandle<State>,
    epoch: Option<u64>,
) {
    let _ = std::thread::Builder::new()
        .name("rune-mail-correspondents".into())
        .spawn(move || {
            if let Ok(contacts) = Store::open_readonly(&path).and_then(|db| db.correspondents()) {
                handle.update(move |s, _| {
                    if epoch.is_none_or(|epoch| epoch == s.account.core_epoch)
                        && !s.account.hides_mail()
                        && s.writing.owner.is_none()
                    {
                        s.writing.contacts = contacts;
                    }
                });
            }
        });
}

pub(crate) fn load_writing_contacts(
    path: std::path::PathBuf,
    handle: AppHandle<State>,
    epoch: u64,
    owner: Option<String>,
) {
    let _ = std::thread::Builder::new()
        .name("rune-mail-correspondents".into())
        .spawn(move || {
            if let Ok(contacts) = Store::open_readonly(&path).and_then(|db| db.correspondents()) {
                handle.update_if(move |s, _| {
                    if s.account.core_epoch != epoch || s.writing.owner != owner {
                        return false;
                    }
                    s.writing.contacts = contacts;
                    true
                });
            }
        });
}

pub fn build_state(handle: AppHandle<State>) -> State {
    let unread_handle = handle.clone();
    let path = default_db_path();
    let keys = Keys::load();
    let offline = offline_mode();
    let loaded = crate::settings::Settings::load(offline);
    if offline {
        let writer = Store::open(&path);
        let reader = Store::open_readonly(&path).ok();
        let mut s = State::new(reader, None, Sync::Local, keys);
        s.settings = loaded.settings;
        s.signatures = loaded.signatures;
        s.settings_path = crate::settings::Settings::path(offline);
        s.settings_error = loaded.diagnostic;
        s.db_path = Some(path.clone());
        s.unread_handle = Some(unread_handle.clone());
        s.search
            .set_worker(crate::search::Worker::spawn(path.clone(), handle.clone()));
        match writer {
            Ok(writer) => {
                s.local_drafts = Some(mail_core::actor::LocalDraftWriter::spawn(
                    writer,
                    event_sink(handle.clone(), None),
                ));
            }
            Err(error) => s.notice = Some(format!("draft storage unavailable: {error}")),
        }
        s.load_snoozes();
        if s.snoozes.next.is_some() {
            s.reload_list();
        }
        if !s.uses_mailbox_index() {
            s.unread_stale = false;
            s.start_mailbox_load();
        }
        load_correspondents_in_background(path, handle, None);
        return s;
    }
    let mut s = State::new(None, None, Sync::Starting, keys);
    s.settings = loaded.settings;
    s.signatures = loaded.signatures;
    s.settings_path = crate::settings::Settings::path(offline);
    s.settings_error = loaded.diagnostic;
    s.db_path = Some(path.clone());
    s.unread_handle = Some(unread_handle);
    s.init_account(path, handle);
    s
}

fn on_quit(s: &mut State, _: &mut rune::Tx) {
    s.quit_account();
    s.save_composer();
    drop(s.search.worker.take());
    if let Some(writer) = s.local_drafts.take() {
        writer.shutdown();
    }
    let cores: Vec<_> = std::mem::take(&mut s.unified.sessions)
        .into_values()
        .filter_map(|session| session.core)
        .chain(s.core.take())
        .collect();
    for core in &cores {
        core.shutdown();
    }
    for core in cores {
        core.shutdown_wait(Duration::from_millis(1500));
    }
}

fn on_focus(s: &mut State, focused: bool, _: &mut rune::Tx) {
    s.window_focused = focused;
    for core in s.core.iter().chain(
        s.unified
            .sessions
            .values()
            .filter_map(|session| session.core.as_ref()),
    ) {
        core.set_focused(focused);
    }
}

/// Starts the hosted web views once the window exists. Without them the reader stays plain text.
fn start_web(handle: AppHandle<State>) {
    let sink_handle = handle.clone();
    let sink: crate::web::Sink = std::rc::Rc::new(move |ev| {
        sink_handle.update(move |s: &mut State, tx| {
            let fx = s.web_event(ev);
            keys::apply(s, fx, tx);
        });
    });
    let remote_images = !offline_mode();
    crate::web::init(sink, remote_images);
    handle.clone().update_if(move |s, _| {
        if let Some(path) = s.db_path.clone()
            && !s.account.hides_mail()
            && !crate::web::has_worker()
        {
            let epoch = remote_images.then_some(s.account.core_epoch);
            start_document_worker(path, remote_images, handle, epoch);
        }
        false
    });
}

pub(crate) fn start_document_worker(
    path: std::path::PathBuf,
    remote_images: bool,
    handle: AppHandle<State>,
    epoch: Option<u64>,
) {
    let worker = crate::build::Worker::spawn(path, remote_images, move |done| {
        handle.update(move |s: &mut State, tx| {
            if epoch.is_none_or(|epoch| s.account.core_epoch == epoch) {
                let fx = crate::web::finish(s, done);
                keys::apply(s, fx, tx);
            }
        });
    });
    crate::web::set_worker(Some(worker));
}

pub fn run() {
    rune::prewarm_gpu();
    if objc2_foundation::NSBundle::mainBundle()
        .bundleIdentifier()
        .is_none()
        && let Err(error) = rune::set_app_icon(include_bytes!("../../../logo.png").as_slice())
    {
        tracing::warn!(%error, "Could not set the Dock icon");
    }
    let spec = AppSpec::<State> {
        poll: Some(keys::poll),
        #[cfg(any(debug_assertions, feature = "tooling"))]
        scenes: &[
            ("signed-out", crate::account::preview),
            ("accounts", crate::account::preview_accounts),
            ("unified-accounts", crate::account::preview_unified),
        ],
        ..AppSpec::without_init("rune-mail", (1180.0, 720.0), view::view)
    };
    let app = App::new(spec).titlebar(rune::Titlebar::new(view::PANE_HEADER_HEIGHT));
    let handle = app.handle();
    let web_handle = handle.clone();
    app.init(move || build_state(handle))
        .on_open_url(|s, url, tx| {
            let fx = s.open_mailto(url);
            keys::apply(s, fx, tx);
        })
        .on_ready(move |_w| {
            start_web(web_handle.clone());
            web_handle.update_if(|s, _| {
                if s.settings.notifications {
                    crate::notifications::check_permission(false);
                }
                false
            });
        })
        .on_frame_presented(|_| crate::web::on_frame())
        .on_key_capture(keys::capture)
        .on_focus(on_focus)
        .on_quit(on_quit)
        .run();
}

#[cfg(test)]
mod tests {
    use super::*;
    use mail_core::actor::SyncState;

    #[test]
    fn merges_threads_changed_and_keeps_the_rest_in_order() {
        let tc = |ids: &[&str], full| Event::ThreadsChanged {
            ids: ids.iter().map(|s| s.to_string()).collect(),
            full_reload: full,
        };
        let out = coalesce(vec![
            Event::SyncState(SyncState::Idle),
            tc(&["a", "b"], false),
            Event::BodyReady("m".into()),
            tc(&["b", "c"], true),
        ]);
        assert_eq!(
            out,
            vec![
                tc(&["a", "b", "c"], true),
                Event::SyncState(SyncState::Idle),
                Event::BodyReady("m".into())
            ]
        );
    }
}
