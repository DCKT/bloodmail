//! Thread-level write operations: the `Op` the UI asks for, its local label
//! effect, and how a pending op maps to a Gmail call. Persistence lives in
//! [`crate::store::pending`]; the sender in [`crate::actor`].

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::gmail::{GmailClient, MessageMeta, Thread};

pub const INBOX: &str = "INBOX";
pub const TRASH: &str = "TRASH";
pub const SPAM: &str = "SPAM";
pub const STARRED: &str = "STARRED";
pub const UNREAD: &str = crate::store::UNREAD;
/// Never targets for star/unread, and never valid in an apply-time label.
pub const DRAFT: &str = "DRAFT";
/// Labels a user action may never apply; everything else must be known.
pub const FORBIDDEN_LABELS: [&str; 3] = ["SENT", "DRAFT", "CHAT"];

/// One undo group: one user action, possibly over several threads (a visual
/// selection). Handed out by [`crate::actor::CoreHandle::apply`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GroupId(pub u64);

/// A write the user asked for, at thread level. Passed to
/// [`crate::actor::CoreHandle::apply`]: every op of the call is applied
/// locally in one transaction, recorded in `pending_ops` as one undo group,
/// then pushed to Gmail. Nothing here permanently deletes anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    Archive {
        thread: String,
    },
    MoveToInbox {
        thread: String,
    },
    Trash {
        thread: String,
    },
    Untrash {
        thread: String,
    },
    /// `threads.modify` add SPAM, remove INBOX (Gmail moves it out of the inbox).
    Spam {
        thread: String,
    },
    /// `threads.modify` remove SPAM, add INBOX (Gmail's "not spam" restores it).
    NotSpam {
        thread: String,
    },
    /// Adds STARRED on the thread's last visible message, as Gmail does.
    Star {
        thread: String,
    },
    Unstar {
        thread: String,
    },
    Read {
        thread: String,
    },
    /// Adds UNREAD on the thread's last visible message, as Gmail does.
    Unread {
        thread: String,
    },
    AddLabel {
        thread: String,
        label: String,
    },
    RemoveLabel {
        thread: String,
        label: String,
    },
}

impl Op {
    pub fn thread(&self) -> &str {
        match self {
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

    pub(crate) fn parts(&self) -> (Kind, Option<String>, Option<String>) {
        // (kind, target message, label); star/unread get their target (the
        // thread's last visible message) resolved by the store at apply time.
        match self {
            Op::Archive { .. } => (Kind::Archive, None, None),
            Op::MoveToInbox { .. } => (Kind::MoveToInbox, None, None),
            Op::Trash { .. } => (Kind::Trash, None, None),
            Op::Untrash { .. } => (Kind::Untrash, None, None),
            Op::Spam { .. } => (Kind::Spam, None, None),
            Op::NotSpam { .. } => (Kind::NotSpam, None, None),
            Op::Star { .. } => (Kind::Star, None, None),
            Op::Unstar { .. } => (Kind::Unstar, None, None),
            Op::Read { .. } => (Kind::Read, None, None),
            Op::Unread { .. } => (Kind::Unread, None, None),
            Op::AddLabel { label, .. } => (Kind::AddLabel, None, Some(label.clone())),
            Op::RemoveLabel { label, .. } => (Kind::RemoveLabel, None, Some(label.clone())),
        }
    }
}

/// Row kinds of the `pending_ops` table. [`Kind::ModifyMessages`] is not a
/// user op: it is the inverse delta undo applies for a group's rows that were
/// already sent, sent as one `messages.batchModify` per distinct delta.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Archive,
    MoveToInbox,
    Trash,
    Untrash,
    Spam,
    NotSpam,
    Star,
    Unstar,
    Read,
    Unread,
    AddLabel,
    RemoveLabel,
    ModifyMessages,
}

impl Kind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Kind::Archive => "archive",
            Kind::MoveToInbox => "move_to_inbox",
            Kind::Trash => "trash",
            Kind::Untrash => "untrash",
            Kind::Spam => "spam",
            Kind::NotSpam => "not_spam",
            Kind::Star => "star",
            Kind::Unstar => "unstar",
            Kind::Read => "read",
            Kind::Unread => "unread",
            Kind::AddLabel => "add_label",
            Kind::RemoveLabel => "remove_label",
            Kind::ModifyMessages => "modify_messages",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "archive" => Kind::Archive,
            "move_to_inbox" => Kind::MoveToInbox,
            "trash" => Kind::Trash,
            "untrash" => Kind::Untrash,
            "spam" => Kind::Spam,
            "not_spam" => Kind::NotSpam,
            "star" => Kind::Star,
            "unstar" => Kind::Unstar,
            "read" => Kind::Read,
            "unread" => Kind::Unread,
            "add_label" => Kind::AddLabel,
            "remove_label" => Kind::RemoveLabel,
            "modify_messages" => Kind::ModifyMessages,
            other => return Err(Error::Decode(format!("pending op kind {other:?}"))),
        })
    }

    /// True when the op is sent as a `threads.*` call whose response carries
    /// the whole thread (and its history id); false for per-message calls.
    pub fn thread_scope(&self) -> bool {
        matches!(
            self,
            Kind::Trash | Kind::Untrash | Kind::Spam | Kind::NotSpam
        )
    }

    /// True when the op touches the thread's last visible message only.
    pub fn last_message_only(&self) -> bool {
        matches!(self, Kind::Star | Kind::Unread)
    }

    /// The per-message label delta this op's local effect applies, for the
    /// kinds with a fixed effect; `ModifyMessages` carries its own.
    pub(crate) fn delta(&self, label: Option<&str>) -> (Vec<String>, Vec<String>) {
        fn one(l: &str) -> Vec<String> {
            vec![l.to_string()]
        }
        match self {
            Kind::Archive => (Vec::new(), one(INBOX)),
            Kind::MoveToInbox => (one(INBOX), Vec::new()),
            Kind::Trash => (one(TRASH), one(INBOX)),
            Kind::Untrash => (Vec::new(), one(TRASH)),
            Kind::Spam => (one(SPAM), one(INBOX)),
            Kind::NotSpam => (one(INBOX), one(SPAM)),
            Kind::Star => (one(STARRED), Vec::new()),
            Kind::Unstar => (Vec::new(), one(STARRED)),
            Kind::Read => (Vec::new(), one(UNREAD)),
            Kind::Unread => (one(UNREAD), Vec::new()),
            Kind::AddLabel => (label.map(one).unwrap_or_default(), Vec::new()),
            Kind::RemoveLabel => (Vec::new(), label.map(one).unwrap_or_default()),
            Kind::ModifyMessages => (Vec::new(), Vec::new()),
        }
    }
}

/// One touched message of a pending op.
///
/// `base` is the exact label set recorded before the op's effect; rebases
/// keep it fresh, so a permanent failure reverts to the newest known server
/// state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingMsg {
    pub id: String,
    pub base: Vec<String>,
    /// v2 rows could carry a restore target; never written since, ignored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<Vec<String>>,
}

/// A row of `pending_ops`, as the sender sees it.
#[derive(Debug, Clone)]
pub struct PendingOp {
    pub id: i64,
    pub group: GroupId,
    pub kind: Kind,
    pub thread: String,
    /// Message id for star/unread: the thread's last visible message.
    pub target: Option<String>,
    /// Label id for add_label/remove_label.
    pub label: Option<String>,
    /// The message ids recorded at apply time: what the op applies to.
    pub messages: Vec<PendingMsg>,
    /// The per-message delta for `Kind::ModifyMessages` (empty otherwise).
    pub adds: Vec<String>,
    pub removes: Vec<String>,
    /// How many times a send has been attempted and requeued.
    pub attempts: u32,
}

/// A confirmed send: the labels Gmail reported back (empty when the response
/// carries none: `batchModify` answers with an empty body) and the thread's
/// new history id, when the response has one.
pub(crate) struct SentOk {
    pub labels: Vec<(String, Vec<String>)>,
    pub history_id: Option<String>,
}

fn thread_sent_ok(t: &Thread) -> SentOk {
    SentOk {
        labels: t
            .messages
            .iter()
            .map(|m| (m.id.clone(), m.label_ids.clone()))
            .collect(),
        history_id: t.history_id.clone(),
    }
}

/// Sends one pending op. All calls are idempotent, so a retry after a crash
/// or a lost response is always safe. Label effects go out as
/// `messages.batchModify` over the ids recorded at apply time, so replies
/// that arrived later are untouched (Gmail's threads.modify would hit them).
pub(crate) async fn send_op(gmail: &GmailClient, op: &PendingOp) -> Result<SentOk> {
    let ids: Vec<&str> = op.messages.iter().map(|m| m.id.as_str()).collect();
    match op.kind {
        Kind::Archive => batch(gmail, &ids, &[], &[INBOX]).await,
        Kind::MoveToInbox => batch(gmail, &ids, &[INBOX], &[]).await,
        Kind::Read => batch(gmail, &ids, &[], &[UNREAD]).await,
        Kind::Unstar => batch(gmail, &ids, &[], &[STARRED]).await,
        Kind::AddLabel => {
            let l = op
                .label
                .as_deref()
                .ok_or_else(|| Error::Internal("add_label op without a label".into()))?;
            batch(gmail, &ids, &[l], &[]).await
        }
        Kind::RemoveLabel => {
            let l = op
                .label
                .as_deref()
                .ok_or_else(|| Error::Internal("remove_label op without a label".into()))?;
            batch(gmail, &ids, &[], &[l]).await
        }
        Kind::ModifyMessages => {
            let add: Vec<&str> = op.adds.iter().map(String::as_str).collect();
            let remove: Vec<&str> = op.removes.iter().map(String::as_str).collect();
            batch(gmail, &ids, &add, &remove).await
        }
        Kind::Trash => {
            let t = gmail.trash_thread(&op.thread).await?;
            Ok(thread_sent_ok(&t))
        }
        Kind::Untrash => {
            let t = gmail.untrash_thread(&op.thread).await?;
            Ok(thread_sent_ok(&t))
        }
        Kind::Spam => {
            let t = gmail.modify_thread(&op.thread, &[SPAM], &[INBOX]).await?;
            Ok(thread_sent_ok(&t))
        }
        Kind::NotSpam => {
            let t = gmail.modify_thread(&op.thread, &[INBOX], &[SPAM]).await?;
            Ok(thread_sent_ok(&t))
        }
        Kind::Star => {
            let id = op
                .target
                .as_deref()
                .ok_or_else(|| Error::Internal("star op without a target message".into()))?;
            message(gmail, id, &[STARRED], &[]).await
        }
        Kind::Unread => {
            let id = op
                .target
                .as_deref()
                .ok_or_else(|| Error::Internal("unread op without a target message".into()))?;
            message(gmail, id, &[UNREAD], &[]).await
        }
    }
}

/// `messages.batchModify` answers with an empty body: the local state is
/// already the effect, nothing to apply, no history id (the next sync pass
/// supplies one and the row drops then).
async fn batch(gmail: &GmailClient, ids: &[&str], add: &[&str], remove: &[&str]) -> Result<SentOk> {
    gmail.batch_modify_messages(ids, add, remove).await?;
    Ok(SentOk {
        labels: Vec::new(),
        history_id: None,
    })
}

async fn message(gmail: &GmailClient, id: &str, add: &[&str], remove: &[&str]) -> Result<SentOk> {
    let m: MessageMeta = gmail.modify_message(id, add, remove).await?;
    Ok(SentOk {
        labels: vec![(m.id.clone(), m.label_ids.clone())],
        history_id: None,
    })
}

/// Current labels plus `adds` minus `removes`, deduplicated.
pub(crate) fn apply_delta(current: &[String], adds: &[String], removes: &[String]) -> Vec<String> {
    let mut out = current
        .iter()
        .filter(|l| !removes.contains(l))
        .cloned()
        .collect::<Vec<_>>();
    for l in adds {
        if !out.contains(l) {
            out.push(l.clone());
        }
    }
    out
}

/// One message's contribution to a group's net delta, for the undo log.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct UndoDelta {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub added: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<String>,
}

impl UndoDelta {
    pub fn record(before: &[String], after: &[String]) -> UndoDelta {
        UndoDelta {
            added: after
                .iter()
                .filter(|l| !before.contains(l))
                .cloned()
                .collect(),
            removed: before
                .iter()
                .filter(|l| !after.contains(l))
                .cloned()
                .collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty()
    }

    /// Combine actual changes across operations in one undo group.
    pub fn compose(&mut self, other: &Self) {
        for label in &other.added {
            if let Some(i) = self.removed.iter().position(|l| l == label) {
                self.removed.remove(i);
            } else if !self.added.contains(label) {
                self.added.push(label.clone());
            }
        }
        for label in &other.removed {
            if let Some(i) = self.added.iter().position(|l| l == label) {
                self.added.remove(i);
            } else if !self.removed.contains(label) {
                self.removed.push(label.clone());
            }
        }
        self.added.sort();
        self.removed.sort();
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct UndoMsg {
    pub id: String,
    #[serde(flatten)]
    pub delta: UndoDelta,
}
