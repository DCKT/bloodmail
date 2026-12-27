mod common;

use common::*;
use keymap::{Action::*, Context, Context::*, Engine, Keymap, Mode, Mode::*, Outcome, Preset};

fn resolves(preset: Preset, mode: Mode, ctx: Context, cases: &[(&str, keymap::Action)]) {
    for (seq, want) in cases {
        let mut rig = Rig::new(Engine::new(Keymap::preset(preset)));
        let got = rig.last(mode, ctx, seq);
        assert_eq!(got, act(*want), "{preset} {mode} {ctx:?} {seq}");
    }
}

#[test]
fn vim_list() {
    resolves(
        Preset::Vim,
        Normal,
        List,
        &[
            ("j", MoveDown),
            ("k", MoveUp),
            ("gg", Top),
            ("G", Bottom),
            ("<C-d>", HalfPageDown),
            ("<C-u>", HalfPageUp),
            ("l", OpenThread),
            ("<CR>", OpenThread),
            ("a", Archive),
            ("dd", Trash),
            ("!", Spam),
            ("s", Star),
            ("m", ToggleRead),
            ("t", Label),
            ("M", Move),
            ("x", MarkThread),
            ("V", VisualSelect),
            ("v", VisualSelect),
            ("u", Undo),
            ("<C-r>", Redo),
            ("c", Compose),
            ("r", Reply),
            ("R", ReplyAll),
            ("F", Forward),
            ("/", Search),
            (":", CommandLine),
            ("<D-k>", Palette),
            ("gi", GoInbox),
            ("gs", GoStarred),
            ("gt", GoSent),
            ("gd", GoDrafts),
            ("ga", GoAllMail),
            ("gl", GoLabel),
            ("?", Help),
        ],
    );
}

#[test]
fn vim_reader() {
    resolves(
        Preset::Vim,
        Normal,
        Reader,
        &[
            ("j", ScrollDown),
            ("k", ScrollUp),
            ("<C-d>", HalfPageDown),
            ("<C-u>", HalfPageUp),
            ("J", NextThread),
            ("K", PrevThread),
            ("}", NextMessage),
            ("{", PrevMessage),
            ("za", ToggleMessage),
            ("zR", ExpandAll),
            ("zM", CollapseAll),
            ("h", BackToList),
            ("q", BackToList),
            ("<Esc>", BackToList),
            ("f", LinkHints),
            ("I", LoadImages),
            ("yy", CopyText),
            ("gx", OpenInBrowser),
            ("a", Archive),
            ("dd", Trash),
            ("gi", GoInbox),
            ("gg", Top),
            ("G", Bottom),
        ],
    );
}

#[test]
fn vim_composer_and_other_modes() {
    resolves(
        Preset::Vim,
        Normal,
        Composer,
        &[
            ("ZZ", Send),
            ("i", EnterInsert),
            ("h", BodyLeft),
            ("j", BodyDown),
            ("k", BodyUp),
            ("l", BodyRight),
            ("0", BodyLineStart),
            ("$", BodyLineEnd),
            ("^", BodyFirstNonblank),
            ("w", BodyNextWord),
            ("b", BodyPreviousWord),
            ("e", BodyWordEnd),
            ("gg", BodyFirstLine),
            ("G", BodyLastLine),
            ("a", BodyAppend),
            ("I", BodyInsertStart),
            ("A", BodyAppendEnd),
            (":", CommandLine),
            ("<D-CR>", Send),
        ],
    );
    resolves(
        Preset::Vim,
        Insert,
        Composer,
        &[
            ("<Esc>", ExitMode),
            ("<C-[>", ExitMode),
            ("<D-CR>", Send),
            ("<D-k>", Palette),
        ],
    );
    resolves(Preset::Vim, Insert, List, &[("<Esc>", ExitMode)]);
    resolves(
        Preset::Vim,
        Command,
        List,
        &[("<Esc>", ExitMode), ("<C-[>", ExitMode), ("<CR>", Confirm)],
    );
    resolves(Preset::Vim, Hint, Reader, &[("<Esc>", ExitMode)]);
    resolves(
        Preset::Vim,
        Visual,
        List,
        &[
            ("j", MoveDown),
            ("dd", Trash),
            ("a", Archive),
            ("<Esc>", ExitMode),
            ("V", ExitMode),
        ],
    );
}

#[test]
fn composer_does_not_inherit_triage_bindings() {
    for p in [Preset::Vim, Preset::Gmail] {
        let mut rig = Rig::new(Engine::new(Keymap::preset(p)));
        assert_eq!(
            rig.last(Normal, Composer, "a"),
            if p == Preset::Vim {
                act(BodyAppend)
            } else {
                Outcome::Unbound
            },
            "{p}"
        );
    }
}

#[test]
fn gmail_list_and_reader() {
    resolves(
        Preset::Gmail,
        Normal,
        List,
        &[
            ("j", MoveDown),
            ("k", MoveUp),
            ("o", OpenThread),
            ("<CR>", OpenThread),
            ("e", Archive),
            ("#", Trash),
            ("!", Spam),
            ("s", Star),
            ("I", MarkRead),
            ("U", MarkUnread),
            ("l", Label),
            ("v", Move),
            ("x", MarkThread),
            ("z", Undo),
            ("c", Compose),
            ("r", Reply),
            ("a", ReplyAll),
            ("f", Forward),
            ("/", Search),
            ("<D-k>", Palette),
            ("g i", GoInbox),
            ("g s", GoStarred),
            ("g t", GoSent),
            ("g d", GoDrafts),
            ("g a", GoAllMail),
            ("g l", GoLabel),
            ("?", Help),
        ],
    );
    resolves(
        Preset::Gmail,
        Normal,
        Reader,
        &[
            ("j", NextThread),
            ("k", PrevThread),
            ("<Space>", PageDown),
            ("<S-Space>", PageUp),
            ("n", NextMessage),
            ("p", PrevMessage),
            ("<CR>", ToggleMessage),
            (";", ExpandAll),
            (":", CollapseAll),
            ("u", BackToList),
            ("F", LinkHints),
            ("e", Archive),
            ("gi", GoInbox),
        ],
    );
    resolves(
        Preset::Gmail,
        Insert,
        Composer,
        &[("<Esc>", CloseComposer), ("<D-CR>", Send)],
    );
    resolves(Preset::Gmail, Normal, Composer, &[("<D-CR>", Send)]);
}

#[test]
fn gmail_has_no_vim_only_bindings() {
    let km = Keymap::preset(Preset::Gmail);
    assert!(!km.counts());
    let mut rig = Rig::new(Engine::new(km));
    for s in ["gg", "G", "dd", "<C-d>", "yy", ":", "V"] {
        let outs = rig.keys(Normal, List, s);
        assert!(
            !outs.iter().any(|o| matches!(o, Outcome::Action { .. })),
            "{s} should not fire in gmail list: {outs:?}"
        );
    }
}

#[test]
fn presets_build_and_have_no_prefix_bindings() {
    // Building validates prefix-freedom; this just pins that both presets load.
    for p in [Preset::Vim, Preset::Gmail] {
        let km = Keymap::preset(p);
        for mode in Mode::ALL {
            for ctx in [List, Reader, Composer] {
                let b = km.bindings(mode, ctx);
                for (a, _) in &b {
                    for (c, _) in &b {
                        assert!(a == c || !c.starts_with(a), "{p} {mode} {ctx:?}");
                    }
                }
            }
        }
    }
}

#[test]
fn action_names_round_trip() {
    for a in keymap::Action::ALL {
        assert_eq!(keymap::Action::from_name(a.name()), Some(*a));
        assert_eq!(a.to_string(), a.name());
    }
}

#[test]
fn preset_sequences() {
    let mut rig = Rig::new(Engine::new(Keymap::preset(Preset::Vim)));
    assert_eq!(
        rig.keys(Normal, List, "gg"),
        vec![Outcome::Pending, act(Top)]
    );
    assert_eq!(
        rig.keys(Normal, List, "dd"),
        vec![Outcome::Pending, act(Trash)]
    );
    assert_eq!(
        rig.keys(Normal, Reader, "gx"),
        vec![Outcome::Pending, act(OpenInBrowser)]
    );
    assert_eq!(
        rig.keys(Normal, Composer, "ZZ"),
        vec![Outcome::Pending, act(Send)]
    );
}

#[test]
fn attachment_shortcuts_follow_the_active_pane() {
    for preset in [Preset::Vim, Preset::Gmail] {
        resolves(preset, Normal, Reader, &[("A", Attachments)]);
        for mode in [Normal, Insert] {
            resolves(preset, mode, Composer, &[("<D-S-a>", AttachFiles)]);
        }
    }
}
