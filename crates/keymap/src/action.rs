use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Mode {
    Normal,
    Visual,
    Insert,
    Command,
    Hint,
}

impl Mode {
    pub const ALL: [Mode; 5] = [
        Mode::Normal,
        Mode::Visual,
        Mode::Insert,
        Mode::Command,
        Mode::Hint,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Mode::Normal => "normal",
            Mode::Visual => "visual",
            Mode::Insert => "insert",
            Mode::Command => "command",
            Mode::Hint => "hint",
        }
    }

    pub fn from_name(s: &str) -> Option<Mode> {
        Mode::ALL.into_iter().find(|m| m.name() == s)
    }

    // These modes own a text field or label input: single keys only, no sequences or counts.
    pub(crate) fn is_passthrough(self) -> bool {
        matches!(self, Mode::Insert | Mode::Command | Mode::Hint)
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Context {
    List,
    Reader,
    Composer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Scope {
    Global,
    // List and reader together; the composer never inherits triage bindings.
    Mail,
    Ctx(Context),
}

impl Scope {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Scope::Global => "global",
            Scope::Mail => "mail",
            Scope::Ctx(Context::List) => "list",
            Scope::Ctx(Context::Reader) => "reader",
            Scope::Ctx(Context::Composer) => "composer",
        }
    }

    pub(crate) fn from_name(s: &str) -> Option<Scope> {
        [
            Scope::Global,
            Scope::Mail,
            Scope::Ctx(Context::List),
            Scope::Ctx(Context::Reader),
            Scope::Ctx(Context::Composer),
        ]
        .into_iter()
        .find(|sc| sc.name() == s)
    }

    // Most specific first.
    pub(crate) fn chain(ctx: Context) -> &'static [Scope] {
        match ctx {
            Context::List => &[Scope::Ctx(Context::List), Scope::Mail, Scope::Global],
            Context::Reader => &[Scope::Ctx(Context::Reader), Scope::Mail, Scope::Global],
            Context::Composer => &[Scope::Ctx(Context::Composer), Scope::Global],
        }
    }
}

macro_rules! actions {
    ($($v:ident => $n:literal),* $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum Action {
            $( $v ),*
        }

        impl Action {
            pub const ALL: &'static [Action] = &[$(Action::$v),*];

            pub fn name(self) -> &'static str {
                match self { $(Action::$v => $n),* }
            }
        }
    };
}

actions! {
    MoveDown => "move_down",
    MoveUp => "move_up",
    Top => "top",
    Bottom => "bottom",
    HalfPageDown => "half_page_down",
    HalfPageUp => "half_page_up",
    PageDown => "page_down",
    PageUp => "page_up",
    OpenThread => "open_thread",
    BackToList => "back_to_list",
    ScrollDown => "scroll_down",
    ScrollUp => "scroll_up",
    NextThread => "next_thread",
    PrevThread => "prev_thread",
    NextMessage => "next_message",
    PrevMessage => "prev_message",
    ToggleMessage => "toggle_message",
    ExpandAll => "expand_all",
    CollapseAll => "collapse_all",
    Archive => "archive",
    Trash => "trash",
    Spam => "spam",
    Star => "star",
    ToggleRead => "toggle_read",
    MarkRead => "mark_read",
    MarkUnread => "mark_unread",
    Label => "label",
    Move => "move",
    MarkThread => "mark_thread",
    VisualSelect => "visual_select",
    Undo => "undo",
    Redo => "redo",
    Compose => "compose",
    Reply => "reply",
    ReplyAll => "reply_all",
    Forward => "forward",
    Send => "send",
    SaveDraft => "save_draft",
    Discard => "discard",
    CloseComposer => "close_composer",
    Search => "search",
    SaveSearch => "save_search",
    SavedSearches => "saved_searches",
    CommandLine => "command_line",
    Palette => "palette",
    Snooze => "snooze",
    GoSnoozed => "go_snoozed",
    GoInbox => "go_inbox",
    GoStarred => "go_starred",
    GoSent => "go_sent",
    GoDrafts => "go_drafts",
    GoAllMail => "go_all_mail",
    GoLabel => "go_label",
    AttachFiles => "attach_files",
    Attachments => "attachments",
    LinkHints => "link_hints",
    LoadImages => "load_images",
    CopyText => "copy_text",
    OpenInBrowser => "open_in_browser",
    Help => "help",
    ExitMode => "exit_mode",
    BodyLeft => "body_left",
    BodyDown => "body_down",
    BodyUp => "body_up",
    BodyRight => "body_right",
    BodyLineStart => "body_line_start",
    BodyLineEnd => "body_line_end",
    BodyFirstNonblank => "body_first_nonblank",
    BodyNextWord => "body_next_word",
    BodyPreviousWord => "body_previous_word",
    BodyWordEnd => "body_word_end",
    BodyFirstLine => "body_first_line",
    BodyLastLine => "body_last_line",
    BodyAppend => "body_append",
    BodyInsertStart => "body_insert_start",
    BodyAppendEnd => "body_append_end",
    EnterInsert => "enter_insert",
    Confirm => "confirm",
}

impl Action {
    pub fn from_name(s: &str) -> Option<Action> {
        Action::ALL.iter().copied().find(|a| a.name() == s)
    }
}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}
