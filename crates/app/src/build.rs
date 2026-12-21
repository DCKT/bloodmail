//! Document building off the main thread. One worker owns a read-only database connection and the
//! link table of each slot's document, so replacing a message continues the numbering of the
//! table the page already has. Results go back through `deliver` (the app wraps `AppHandle::update`).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, mpsc};

use chrono::Local;
use html::{Body, Link, MessageFragment, MessageInput, Options, Theme, ThreadDoc, ThreadInput};
use mail_core::store::{Store, StoredMessage};

use crate::dates;
use crate::webstate::{Appended, Built, Replaced};

pub enum Job {
    Build {
        slot: usize,
        id: String,
        path: Option<PathBuf>,
        rev: u64,
        fails: Vec<(String, String)>,
    },
    Replace {
        slot: usize,
        rev: u64,
        id: String,
        index: usize,
        open: bool,
        fail: Option<String>,
    },
    /// Fragments for messages `from..` of the thread, continuing the slot's link table.
    Append {
        slot: usize,
        rev: u64,
        from: usize,
        open: Vec<bool>,
    },
}

pub enum Done {
    Built {
        built: Built,
        html: String,
    },
    BuildFailed {
        slot: usize,
        rev: u64,
    },
    Replaced {
        rep: Replaced,
        index: usize,
        html: String,
    },
    Appended {
        app: Appended,
        html: String,
    },
}

pub struct Worker {
    tx: mpsc::Sender<Job>,
}

impl Worker {
    pub fn spawn(
        db: PathBuf,
        remote_images: bool,
        deliver: impl Fn(Done) + Send + 'static,
    ) -> Worker {
        let (tx, rx) = mpsc::channel::<Job>();
        let _ = std::thread::Builder::new()
            .name("rune-mail-docs".into())
            .spawn(move || {
                let mut run = Run {
                    stores: HashMap::new(),
                    default_path: db,
                    tables: [None, None],
                    options: opts(remote_images),
                };
                while let Ok(first) = rx.recv() {
                    // Held keys queue jobs faster than hostile documents build: only the newest
                    // job per slot still matters.
                    let mut batch = vec![first];
                    batch.extend(rx.try_iter());
                    for job in coalesce(batch) {
                        if let Some(d) = run.job(job) {
                            deliver(d);
                        }
                    }
                }
            });
        Worker { tx }
    }

    pub fn submit(&self, job: Job) {
        let _ = self.tx.send(job);
    }
}

impl Job {
    fn slot(&self) -> usize {
        match self {
            Job::Build { slot, .. } | Job::Replace { slot, .. } | Job::Append { slot, .. } => *slot,
        }
    }
}

/// Drops jobs a later `Build` for the same slot makes pointless: older builds, and replacements
/// of the document that build replaces. Order is otherwise kept.
pub fn coalesce(jobs: Vec<Job>) -> Vec<Job> {
    let newest_build: Vec<Option<usize>> = (0..2)
        .map(|slot| {
            jobs.iter()
                .rposition(|j| matches!(j, Job::Build { .. }) && j.slot() == slot)
        })
        .collect();
    jobs.into_iter()
        .enumerate()
        .filter(|(i, j)| newest_build[j.slot()].is_none_or(|b| *i >= b))
        .map(|(_, j)| j)
        .collect()
}

struct Table {
    rev: u64,
    thread: String,
    path: PathBuf,
    owner: Option<String>,
    links: Vec<Link>,
}

struct Run {
    stores: HashMap<PathBuf, Store>,
    default_path: PathBuf,
    tables: [Option<Table>; 2],
    options: Options,
}

/// The theme is not part of the build: the page follows the web view's appearance by itself.
fn opts(remote_images: bool) -> Options {
    Options {
        theme: Theme::Light,
        remote_images,
        format_date: Box::new(|ms| dates::full(ms, &Local)),
    }
}

/// Maps a stored message to the builder's input. The raw message is read and parsed for `cid:`
/// parts only when the HTML references one.
pub fn message_input(store: &Store, m: &StoredMessage, fail: Option<&str>) -> MessageInput {
    let (body, attachments, cids) = match &m.body {
        Some(b) => {
            let cids = match &b.html_unsanitized {
                Some(h) if html::references_cid(h) => store
                    .get_raw(&m.id)
                    .ok()
                    .flatten()
                    .map(|raw| mail_core::mime::cid_parts(&raw))
                    .unwrap_or_default(),
                _ => HashMap::new(),
            };
            (
                Body::Ready {
                    text: b.text.clone(),
                    html: b.html_unsanitized.clone(),
                },
                b.attachment_names.clone(),
                cids,
            )
        }
        None => (
            match fail {
                Some(why) => Body::Failed(why.to_string()),
                None => Body::Pending,
            },
            vec![],
            HashMap::new(),
        ),
    };
    MessageInput {
        id: m.id.clone(),
        from: m.from.clone(),
        to: m.to.clone(),
        cc: m.cc.clone(),
        date_ms: m.internal_date,
        snippet: m.snippet.clone(),
        unread: m.unread(),
        body,
        attachment_names: attachments,
        cids: Arc::new(cids),
    }
}

fn message_id(owner: Option<&str>, id: &str) -> String {
    owner.map_or_else(|| id.into(), |owner| crate::unified::qualified(owner, id))
}

impl Run {
    fn job(&mut self, job: Job) -> Option<Done> {
        match job {
            Job::Build {
                slot,
                id,
                path,
                rev,
                fails,
            } => {
                let built = self.build(slot, &id, path, rev, &fails);
                Some(built.unwrap_or(Done::BuildFailed { slot, rev }))
            }
            Job::Replace {
                slot,
                rev,
                id,
                index,
                open,
                fail,
            } => self.replace(slot, rev, &id, index, open, fail.as_deref()),
            Job::Append {
                slot,
                rev,
                from,
                open,
            } => self.append(slot, rev, from, &open),
        }
    }

    fn build(
        &mut self,
        slot: usize,
        id: &str,
        path: Option<PathBuf>,
        rev: u64,
        fails: &[(String, String)],
    ) -> Option<Done> {
        let (owner, raw) = crate::unified::split(id);
        let path = match (owner, path) {
            (Some(_), None) => return None,
            (_, path) => path.unwrap_or_else(|| self.default_path.clone()),
        };
        if !self.stores.contains_key(&path) {
            self.stores
                .insert(path.clone(), Store::open_readonly(&path).ok()?);
        }
        let store = self.stores.get(&path)?;
        if let Some(owner) = owner
            && store.account().ok().flatten().as_deref() != Some(owner)
        {
            return None;
        }
        let detail = store.get_thread(raw).ok().flatten()?;
        let messages = detail
            .messages
            .iter()
            .map(|m| {
                let fail = fails
                    .iter()
                    .find(|(id, _)| crate::unified::split(id).1 == m.id)
                    .map(|(_, v)| v.as_str());
                message_input(store, m, fail)
            })
            .collect();
        let input = ThreadInput {
            subject: detail.summary.subject.clone(),
            messages,
        };
        let doc = ThreadDoc::build(&input, &self.options);
        self.tables[slot] = Some(Table {
            rev,
            thread: raw.to_string(),
            path,
            owner: owner.map(str::to_owned),
            links: doc.links.clone(),
        });
        Some(Done::Built {
            built: Built {
                slot,
                rev,
                id: id.to_string(),
                msgs: detail
                    .messages
                    .iter()
                    .map(|m| message_id(owner, &m.id))
                    .collect(),
                links: doc.links,
            },
            html: doc.html,
        })
    }

    fn append(&mut self, slot: usize, rev: u64, from: usize, open: &[bool]) -> Option<Done> {
        let table = self.tables[slot].as_mut().filter(|t| t.rev == rev)?;
        let store = self.stores.get(&table.path)?;
        let detail = store.get_thread(&table.thread).ok().flatten()?;
        let base = table.links.len();
        let mut html = String::new();
        let mut ids = Vec::new();
        for (k, m) in detail.messages.iter().enumerate().skip(from) {
            let input = message_input(store, m, None);
            let open = open.get(k - from).copied().unwrap_or(false);
            html.push_str(
                &MessageFragment::build(&input, k, open, &mut table.links, &self.options).html,
            );
            ids.push(message_id(table.owner.as_deref(), &m.id));
        }
        Some(Done::Appended {
            app: Appended {
                slot,
                rev,
                from,
                ids,
                base,
                tail: table.links[base..].to_vec(),
            },
            html,
        })
    }

    fn replace(
        &mut self,
        slot: usize,
        rev: u64,
        msg: &str,
        index: usize,
        open: bool,
        fail: Option<&str>,
    ) -> Option<Done> {
        let table = self.tables[slot].as_mut().filter(|t| t.rev == rev)?;
        let store = self.stores.get(&table.path)?;
        let detail = store.get_thread(&table.thread).ok().flatten()?;
        let m = detail
            .messages
            .get(index)
            .filter(|m| message_id(table.owner.as_deref(), &m.id) == msg)?;
        let input = message_input(store, m, fail);
        let base = table.links.len();
        let frag = MessageFragment::build(&input, index, open, &mut table.links, &self.options);
        Some(Done::Replaced {
            rep: Replaced {
                slot,
                rev,
                msg: msg.to_string(),
                base,
                tail: table.links[base..].to_vec(),
            },
            index,
            html: frag.html,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(slot: usize, rev: u64) -> Job {
        Job::Build {
            slot,
            id: format!("t{rev}"),
            path: None,
            rev,
            fails: vec![],
        }
    }

    fn replace(slot: usize, rev: u64) -> Job {
        Job::Replace {
            slot,
            rev,
            id: "m".into(),
            index: 0,
            open: true,
            fail: None,
        }
    }

    fn revs(jobs: &[Job]) -> Vec<(char, usize, u64)> {
        jobs.iter()
            .map(|j| match j {
                Job::Build { slot, rev, .. } => ('b', *slot, *rev),
                Job::Replace { slot, rev, .. } => ('r', *slot, *rev),
                Job::Append { slot, rev, .. } => ('a', *slot, *rev),
            })
            .collect()
    }

    #[test]
    fn only_the_newest_build_per_slot_runs() {
        let out = coalesce(vec![
            build(0, 1),
            build(1, 2),
            replace(0, 1),
            build(0, 3),
            build(0, 4),
            replace(1, 2),
            replace(0, 4),
        ]);
        assert_eq!(
            revs(&out),
            [('b', 1, 2), ('b', 0, 4), ('r', 1, 2), ('r', 0, 4)]
        );
    }
}
