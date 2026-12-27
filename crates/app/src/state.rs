//! Plain application state. No Rune types except `TextEdit` for the command line, so the
//! reducers in `reduce.rs` run in ordinary unit tests.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use keymap::{Context, Engine, Keymap, Mode, Preset, UserConfig};
use mail_core::GroupId;
use mail_core::actor::CoreHandle;
use mail_core::store::{Cursor, Store, ThreadDetail, ThreadScope, ThreadSummary};
use rune::TextEdit;

pub const INBOX: &str = "INBOX";
pub const PAGE: u32 = 100;
pub const ROW_H: f32 = 64.0;
/// How long the undo toast stays on screen; `u` keeps working after that.
pub const TOAST_MS: i64 = 8_000;
pub(crate) const UNDO_HISTORY_LIMIT: usize = 100;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pane {
    List,
    Reader,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum MailboxView {
    #[default]
    Inbox,
    Snoozed,
    Starred,
    Sent,
    AllMail,
    Spam,
    Trash,
    Label {
        id: String,
        name: String,
    },
}

impl MailboxView {
    pub fn title(&self) -> &str {
        match self {
            Self::Inbox => "Inbox",
            Self::Snoozed => "Snoozed",
            Self::Starred => "Starred",
            Self::Sent => "Sent",
            Self::AllMail => "All Mail",
            Self::Spam => "Spam",
            Self::Trash => "Trash",
            Self::Label { name, .. } => name,
        }
    }

    pub fn scope(&self) -> ThreadScope<'_> {
        ThreadScope::Folder(match self {
            Self::Inbox | Self::Snoozed => INBOX,
            Self::Starred => "STARRED",
            Self::Sent => "SENT",
            Self::AllMail => return ThreadScope::AllMail,
            Self::Spam => "SPAM",
            Self::Trash => "TRASH",
            Self::Label { id, .. } => id,
        })
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Sync {
    /// Core running, nothing reported yet.
    Starting,
    Idle,
    Syncing,
    Offline,
    Error(String),
    SignedOut,
    /// Fixture mode: no core, no network.
    Local,
}

#[derive(Clone, PartialEq, Eq, Debug, Hash)]
pub enum BodyState {
    Loading,
    /// Waiting for one of the few in-flight request slots.
    Queued,
    /// The sync core stopped while this was loading or queued; nothing will answer.
    Stopped,
    Failed {
        offline: bool,
    },
}

pub struct Reader {
    pub detail: ThreadDetail,
    pub expanded: BTreeSet<String>,
    /// Index of the message the message keys act on.
    pub cursor: usize,
    /// Per message, bumped when a re-read changed it: the memo version of its card.
    pub msg_rev: HashMap<String, u64>,
    /// Where the thread last sat in the listing; J/K step from here once it left the inbox.
    pub last_index: usize,
}

/// A contiguous slice of the mailbox view: `rows[i]` is thread number `base + i`.
#[derive(Default)]
pub struct Window {
    pub base: usize,
    pub rows: Vec<ThreadSummary>,
}

impl Window {
    pub fn end(&self) -> usize {
        self.base + self.rows.len()
    }
    pub fn get(&self, index: usize) -> Option<&ThreadSummary> {
        self.rows.get(index.checked_sub(self.base)?)
    }
    pub fn pos_of(&self, id: &str) -> Option<usize> {
        self.rows.iter().position(|r| r.id == id)
    }
}

/// Visual selection: the anchor thread id. The head is `selected`; the range
/// is every thread between the two, so both ends survive `ThreadsChanged`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Visual {
    pub anchor: String,
}

/// What the label picker was opened for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pick {
    /// `t`: add a label to the target threads.
    AddLabel,
    /// `M`: add the label and archive (a move).
    MoveToLabel,
}

/// The label picker overlay: targets fixed at open time, the filter typed
/// into its field, and the store's label list.
pub struct Picker {
    pub pick: Pick,
    pub targets: Arc<[String]>,
    pub filter: TextEdit,
    /// Label id and display name, user labels plus STARRED and IMPORTANT.
    pub labels: Vec<(String, String)>,
}

/// The last user action's undo record; the toast is its visible form.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Toast {
    pub group: GroupId,
    pub(crate) routes: Vec<(String, GroupId)>,
    /// "Archived": what the toast says, past tense.
    pub verb: &'static str,
    /// "archive": what a failure notice says about it.
    pub infinitive: &'static str,
    pub threads: usize,
    pub at_ms: i64,
}

pub struct State {
    pub account: crate::account::Account,
    pub(crate) unified: crate::unified::Unified,
    pub settings: crate::settings::Settings,
    pub(crate) signatures: crate::settings::Signatures,
    pub settings_error: Option<String>,
    pub(crate) settings_panel: Option<crate::settings_panel::Panel>,
    pub(crate) window_focused: bool,
    pub(crate) settings_path: Option<std::path::PathBuf>,
    pub db: Option<Store>,
    pub db_path: Option<std::path::PathBuf>,
    pub core: Option<CoreHandle>,
    pub local_drafts: Option<mail_core::actor::LocalDraftWriter>,
    pub win: Window,
    pub mailbox: MailboxView,
    pub(crate) snoozes: crate::snooze::Snoozes,
    pub listing_epoch: u64,
    pub unread_epoch: u64,
    pub(crate) unread_handle: Option<rune::AppHandle<State>>,
    pub(crate) mailbox_index: Vec<Cursor>,
    pub(crate) mailbox_index_pending: bool,
    /// Threads in the mailbox view (the virtual list's row count).
    pub total: usize,
    pub rows_rev: u64,
    pub(crate) visible_rows: std::ops::Range<usize>,
    /// A thread id, never an index.
    pub selected: Option<String>,
    /// Last known index of the selection, for falling back to a neighbour.
    pub sel_hint: usize,
    pub pane: Pane,
    pub reader: Option<Reader>,
    pub writing: crate::compose::Writing,
    pub search: crate::search::Search,
    pub web: crate::webstate::WebState,
    /// Body requests by message id, for the open thread and the prefetched one alike. Absent means
    /// nothing is known or asked (ready, or not wanted yet); `Loading` entries mirror the core's
    /// real queue, so they outlive the thread that asked for them.
    pub bodies: HashMap<String, BodyState>,
    /// Unread inbox thread ids; `None` until the background load finishes.
    pub unread_ids: Option<HashSet<String>>,
    /// While the set is loading: threads that changed since, re-read once it lands.
    pub unread_touched: HashSet<String>,
    /// While the set is loading: a full reload happened, so the loaded snapshot may be stale.
    pub unread_stale: bool,
    /// The background load failed; the status line shows no count rather than a wrong one.
    pub unread_failed: bool,
    pub sync: Sync,
    pub notice: Option<String>,
    pub config_error: Option<String>,
    /// Visual selection, while `mode` is Visual.
    pub visual: Option<Visual>,
    /// Threads toggled with `x`; list actions apply to them when non-empty.
    pub marked: BTreeSet<String>,
    /// The label picker overlay, while open.
    pub picker: Option<Picker>,
    /// The latest action's toast, visible for [`TOAST_MS`].
    pub toast: Option<Toast>,
    pub undo_history: VecDeque<Toast>,
    /// Recent inverse groups whose failures can be named.
    pub undo_groups: VecDeque<GroupId>,
    /// Ops recorded but not yet confirmed by sync (status line).
    pub ops_pending: usize,
    pub engine: Engine,
    pub user_keys: UserConfig,
    pub preset: Preset,
    pub mode: Mode,
    pub(crate) attachments: Option<crate::attachments::Panel>,
    pub help: bool,
    pub(crate) help_origin: Option<crate::help::Origin>,
    pub cmdline: TextEdit,
    pub palette: Option<crate::palette::Palette>,
    pub(crate) completion_choice: Option<(String, usize)>,
    pub(crate) command_labels: Vec<MailboxView>,
    pub(crate) command_previous_mode: Mode,
    pub list_h: Cell<f32>,
    pub reader_h: Cell<f32>,
    /// Reader scroll distance asked for but not yet sent, and whether an offset read is out.
    /// The window moved under the selection; the next effect batch scrolls the list to it.
    pub reveal_selection: bool,
    pub scroll_pending: Cell<f32>,
    pub scroll_inflight: Cell<bool>,
    pub scroll_pending_key: RefCell<String>,
    pub scroll_gen: Cell<u64>,
    /// Offset reads still to be ignored after an absolute jump, and the clock (seconds) of that
    /// jump: reads answered shortly after it still show the old position, but only for a moment.
    pub scroll_settle: Cell<u8>,
    pub scroll_jump_at: Cell<f64>,
    pub scroll_retries: Cell<u8>,
    pub now_ms: i64,
    pub minute: i64,
    /// Set by event handling when something visible changed (drives `update_if`).
    pub dirty: bool,
}

impl State {
    pub fn new(db: Option<Store>, core: Option<CoreHandle>, sync: Sync, keys: Keys) -> State {
        let mut s = State {
            account: Default::default(),
            unified: Default::default(),
            settings: Default::default(),
            signatures: Default::default(),
            settings_error: None,
            settings_panel: None,
            window_focused: false,
            settings_path: None,
            db,
            db_path: None,
            core,
            local_drafts: None,
            win: Window::default(),
            mailbox: MailboxView::Inbox,
            snoozes: Default::default(),
            listing_epoch: 0,
            unread_epoch: 0,
            unread_handle: None,
            mailbox_index: vec![],
            mailbox_index_pending: false,
            total: 0,
            rows_rev: 0,
            visible_rows: 0..0,
            selected: None,
            sel_hint: 0,
            pane: Pane::List,
            reader: None,
            writing: Default::default(),
            search: Default::default(),
            web: Default::default(),
            bodies: HashMap::new(),
            unread_ids: None,
            unread_touched: HashSet::new(),
            unread_stale: false,
            unread_failed: false,
            sync,
            notice: None,
            config_error: keys.error,
            visual: None,
            marked: BTreeSet::new(),
            picker: None,
            toast: None,
            undo_history: VecDeque::new(),
            undo_groups: VecDeque::new(),
            ops_pending: 0,
            engine: Engine::new(keys.keymap),
            preset: keys.config.preset().unwrap_or(Preset::Vim),
            user_keys: keys.config,
            mode: Mode::Normal,
            attachments: None,
            help: false,
            help_origin: None,
            cmdline: TextEdit::new(""),
            palette: None,
            completion_choice: None,
            command_labels: vec![],
            command_previous_mode: Mode::Normal,
            list_h: Cell::new(600.0),
            reader_h: Cell::new(600.0),
            reveal_selection: false,
            scroll_pending: Cell::new(0.0),
            scroll_inflight: Cell::new(false),
            scroll_pending_key: RefCell::new(String::new()),
            scroll_gen: Cell::new(0),
            scroll_settle: Cell::new(0),
            scroll_jump_at: Cell::new(f64::NEG_INFINITY),
            scroll_retries: Cell::new(0),
            now_ms: crate::reduce::now_ms(),
            minute: crate::reduce::now_ms() / 60_000,
            dirty: false,
        };
        s.reload_list();
        s.reveal_selection = false;
        s.reload_outbox();
        s.unread_stale = false;
        s
    }

    pub fn ctx(&self) -> Context {
        if self.writing.editor.is_some() {
            return Context::Composer;
        }
        match self.pane {
            Pane::List => Context::List,
            Pane::Reader => Context::Reader,
        }
    }

    pub fn unread_count(&self) -> Option<usize> {
        if self.writing.drafts {
            Some(0)
        } else if let Some(results) = &self.search.results {
            Some(
                results
                    .hits
                    .iter()
                    .filter(|hit| hit.thread.unread())
                    .count(),
            )
        } else {
            self.unread_ids.as_ref().map(HashSet::len)
        }
    }

    pub fn listing_selected(&self) -> Option<&str> {
        match &self.search.results {
            Some(results) => results.selected.as_deref(),
            None if self.mailbox_index_pending => None,
            None => self.selected.as_deref(),
        }
    }

    pub(crate) fn uses_inbox_slots(&self) -> bool {
        self.mailbox == MailboxView::Inbox && self.search.results.is_none()
    }

    pub fn listing_total(&self) -> usize {
        self.search
            .results
            .as_ref()
            .map_or(self.total, |results| results.hits.len())
    }

    pub fn row_at(&self, index: usize) -> Option<&ThreadSummary> {
        match &self.search.results {
            Some(results) => results.hits.get(index).map(|hit| &hit.thread),
            None => self.win.get(index),
        }
    }

    pub fn listing_marked(&self) -> &BTreeSet<String> {
        self.search
            .results
            .as_ref()
            .map_or(&self.marked, |results| &results.marked)
    }

    pub(crate) fn listing_marked_mut(&mut self) -> &mut BTreeSet<String> {
        self.search
            .results
            .as_mut()
            .map_or(&mut self.marked, |results| &mut results.marked)
    }
}

/// The result of loading keys.toml: always a usable keymap, plus the error to show if any.
pub struct Keys {
    pub keymap: Keymap,
    pub config: UserConfig,
    pub error: Option<String>,
}

impl Keys {
    pub fn defaults() -> Keys {
        Keys {
            keymap: Keymap::preset(Preset::Vim),
            config: UserConfig::default(),
            error: None,
        }
    }

    pub fn from_toml(src: &str) -> Keys {
        let attempt = UserConfig::parse(src).and_then(|cfg| {
            let preset = cfg.preset().unwrap_or(Preset::Vim);
            Keymap::build(preset, &cfg).map(|km| (km, cfg))
        });
        match attempt {
            Ok((keymap, config)) => Keys {
                keymap,
                config,
                error: None,
            },
            Err(e) => Keys {
                error: Some(format!("keys.toml: {e}; using defaults")),
                ..Keys::defaults()
            },
        }
    }

    /// `RUNE_MAIL_KEYS`, else `~/.config/rune-mail/keys.toml`. A missing file is not an error.
    pub fn load() -> Keys {
        let path = std::env::var_os("RUNE_MAIL_KEYS")
            .map(std::path::PathBuf::from)
            .or_else(|| dirs::home_dir().map(|h| h.join(".config/rune-mail/keys.toml")));
        let Some(path) = path else {
            return Keys::defaults();
        };
        match std::fs::read_to_string(&path) {
            Ok(src) => Keys::from_toml(&src),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Keys::defaults(),
            Err(e) => Keys {
                error: Some(format!("keys.toml: {e}; using defaults")),
                ..Keys::defaults()
            },
        }
    }
}
