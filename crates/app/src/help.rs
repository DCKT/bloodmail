//! Content of the `?` overlay: the effective bindings of the active keymap, user overrides included.

use keymap::{Action, Code, Context, Key, Keymap, Mode, Mods, Preset, format_sequence};

use crate::compose::Field;
use crate::reduce::Effect;
use crate::state::State;

pub struct Section {
    pub title: &'static str,
    /// Shortcut, action label and availability in this context.
    pub rows: Vec<(String, String, bool)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scroll {
    Lines(i32),
    Pages(i32),
    Top,
    Bottom,
}

pub(crate) struct Origin {
    mode: Mode,
    context: Context,
    composer: Option<(String, Field)>,
}

/// Whether any part of the app implements this keymap action.
pub fn available(action: Action) -> bool {
    !matches!(
        action,
        Action::Redo | Action::LoadImages | Action::CopyText | Action::OpenInBrowser
    )
}

fn available_in(action: Action, mode: Mode, ctx: Context) -> bool {
    use Action::*;
    if !available(action) {
        return false;
    }
    match action {
        CommandLine => matches!(mode, Mode::Normal | Mode::Visual),
        Confirm => mode == Mode::Command,
        ExitMode => mode != Mode::Normal,
        Help | Palette => true,
        GoDrafts => true,
        BodyLeft | BodyDown | BodyUp | BodyRight | BodyLineStart | BodyLineEnd
        | BodyFirstNonblank | BodyNextWord | BodyPreviousWord | BodyWordEnd | BodyFirstLine
        | BodyLastLine | BodyAppend | BodyInsertStart | BodyAppendEnd | CloseComposer | Discard
        | SaveDraft | Send | AttachFiles | EnterInsert => ctx == Context::Composer,
        OpenThread | MoveDown | MoveUp | MarkThread => ctx == Context::List,
        VisualSelect => ctx == Context::List && mode == Mode::Normal,
        BackToList => ctx != Context::List,
        NextThread | PrevThread | NextMessage | PrevMessage | ToggleMessage | ExpandAll
        | CollapseAll | ScrollDown | ScrollUp | LinkHints | Attachments => ctx == Context::Reader,
        _ => ctx != Context::Composer,
    }
}

pub(crate) fn bound(km: &Keymap, mode: Mode, ctx: Context, action: Action) -> Option<String> {
    km.bindings(mode, ctx)
        .into_iter()
        .find_map(|(keys, bound)| (bound == action).then(|| format_sequence(&keys)))
}

pub fn sections(km: &Keymap) -> Vec<Section> {
    let normal = [
        ("Thread list", Context::List),
        ("Reader", Context::Reader),
        ("Composer", Context::Composer),
    ];
    let mut contexts: Vec<_> = normal
        .iter()
        .map(|&(title, ctx)| (title, Mode::Normal, ctx))
        .collect();
    if bound(km, Mode::Normal, Context::List, Action::VisualSelect).is_some() {
        contexts.push(("Visual selection", Mode::Visual, Context::List));
    }
    contexts.push(("Composer Insert", Mode::Insert, Context::Composer));
    for (title, ctx) in [
        ("Command line · list", Context::List),
        ("Command line · reader", Context::Reader),
        ("Command line · composer", Context::Composer),
    ] {
        if bound(km, Mode::Normal, ctx, Action::CommandLine).is_some() {
            contexts.push((title, Mode::Command, ctx));
        }
    }
    if bound(km, Mode::Normal, Context::Reader, Action::LinkHints).is_some() {
        contexts.push(("Reader link hints", Mode::Hint, Context::Reader));
    }
    contexts
        .into_iter()
        .filter_map(|(title, mode, ctx)| {
            let rows: Vec<_> = km
                .bindings(mode, ctx)
                .into_iter()
                .map(|(seq, action)| {
                    (
                        format_sequence(&seq),
                        action.name().replace('_', " "),
                        available_in(action, mode, ctx),
                    )
                })
                .collect();
            (!rows.is_empty()).then_some(Section { title, rows })
        })
        .collect()
}

pub fn switch_guidance(km: &Keymap, preset: Preset) -> String {
    let (other, name) = match preset {
        Preset::Vim => (Preset::Gmail, "Gmail"),
        Preset::Gmail => (Preset::Vim, "Vim"),
    };
    for (ctx, where_) in [(Context::List, "thread list"), (Context::Reader, "reader")] {
        if let Some(keys) = bound(km, Mode::Normal, ctx, Action::Palette) {
            return format!(
                "In the {where_}, open the palette with {keys} and choose Switch to {name}. The switch lasts for this session."
            );
        }
    }
    for (ctx, where_) in [(Context::List, "thread list"), (Context::Reader, "reader")] {
        if let Some(keys) = bound(km, Mode::Normal, ctx, Action::CommandLine) {
            return format!(
                "In the {where_}, open the command line with {keys} and enter set keymap={other}. The switch lasts for this session."
            );
        }
    }
    "Set a startup preset in your key configuration. Your current bindings have no palette or command-line shortcut in mail.".into()
}

impl State {
    pub(crate) fn toggle_help(&mut self, repeat: bool) -> Vec<Effect> {
        if repeat || self.writing.decision.is_some() {
            return vec![];
        }
        if self.help {
            return self.close_help();
        }
        self.help_origin =
            Some(Origin {
                mode: self.mode,
                context: self.ctx(),
                composer: self.writing.editor.as_ref().and_then(|editor| {
                    editor.focused.map(|field| (editor.draft.id.clone(), field))
                }),
            });
        self.help = true;
        self.engine.reset();
        self.dirty = true;
        vec![Effect::ScrollHelp(Scroll::Top)]
    }

    pub(crate) fn close_help(&mut self) -> Vec<Effect> {
        if !self.help {
            return vec![];
        }
        self.help = false;
        self.dirty = true;
        let Some(origin) = self.help_origin.take() else {
            return vec![];
        };
        if let Some((id, field)) = origin.composer
            && self
                .writing
                .editor
                .as_ref()
                .is_some_and(|editor| editor.draft.id == id)
            && self.writing.decision.is_none()
        {
            return vec![Effect::FocusComposer(field)];
        }
        if origin.mode == Mode::Command && self.mode == Mode::Command && self.palette.is_none() {
            return vec![Effect::FocusCmdline];
        }
        vec![]
    }

    pub(crate) fn help_key(&mut self, key: Key, repeat: bool) -> (bool, Vec<Effect>) {
        if key == Key::plain(Code::Esc) {
            // Keep Rune's modal dismissal and focus restoration.
            return (false, self.close_help());
        }
        let (mode, ctx) = self.help_origin.as_ref().map_or_else(
            || (self.mode, self.ctx()),
            |origin| (origin.mode, origin.context),
        );
        let toggle = self.engine.keymap().lookup(mode, ctx, &[key]) == Some(Action::Help);
        if key == Key::char('q') || toggle {
            return (true, if repeat { vec![] } else { self.close_help() });
        }
        // Leave system command chords available while the dialog is open.
        if key.mods().cmd {
            return (false, vec![]);
        }
        let scroll = match (key.mods(), key.code()) {
            (Mods::NONE, Code::Up | Code::Char('k')) => Some(Scroll::Lines(-1)),
            (Mods::NONE, Code::Down | Code::Char('j')) => Some(Scroll::Lines(1)),
            (Mods::NONE, Code::PageUp) => Some(Scroll::Pages(-1)),
            (Mods::NONE, Code::PageDown | Code::Space) => Some(Scroll::Pages(1)),
            (
                Mods {
                    shift: true,
                    ctrl: false,
                    alt: false,
                    cmd: false,
                },
                Code::Space,
            ) => Some(Scroll::Pages(-1)),
            (Mods::NONE, Code::Home) => Some(Scroll::Top),
            (Mods::NONE, Code::End) => Some(Scroll::Bottom),
            _ => None,
        };
        (true, scroll.map(Effect::ScrollHelp).into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keymap::Preset;

    #[test]
    fn lists_effective_bindings_per_context() {
        let s = sections(&Keymap::preset(Preset::Vim));
        let list = &s[0].rows;
        assert!(list.contains(&("j".into(), "move down".into(), true)));
        // M2 actions are available; later milestones stay marked
        assert!(list.contains(&("dd".into(), "trash".into(), true)));
        assert!(list.contains(&("V".into(), "visual select".into(), true)));
        assert!(list.iter().any(|(_, a, ok)| a == "compose" && *ok));
        let reader = &s[1].rows;
        assert!(reader.contains(&("J".into(), "next thread".into(), true)));
        assert!(!reader.iter().any(|(_, a, _)| a == "move down"));
        assert!(reader.iter().any(|(_, a, ok)| a == "link hints" && *ok));
        assert!(reader.iter().any(|(_, a, ok)| a == "copy text" && !ok));
        assert!(s.iter().any(|section| section.title == "Visual selection"));
        let gmail = sections(&Keymap::preset(Preset::Gmail));
        assert!(
            !gmail
                .iter()
                .any(|section| section.title == "Visual selection")
        );
        assert!(gmail.iter().any(|section| {
            section.title == "Composer Insert"
                && section
                    .rows
                    .iter()
                    .any(|(_, a, ok)| a == "close composer" && *ok)
        }));
    }

    #[test]
    fn follows_overrides() {
        let km = Keymap::preset(Preset::Vim)
            .with_overrides("[normal.list]\nn = \"move_down\"\n")
            .unwrap();
        assert!(sections(&km)[0].rows.iter().any(|(k, ..)| k == "n"));
        let km = Keymap::preset(Preset::Gmail)
            .with_overrides("[normal.global]\n'<D-k>'='none'\n[normal.list]\nP='palette'\n[insert.composer]\n'<D-CR>'='none'\n")
            .unwrap();
        let sections = sections(&km);
        let insert = sections
            .iter()
            .find(|section| section.title == "Composer Insert")
            .unwrap();
        assert!(!insert.rows.iter().any(|(_, action, _)| action == "send"));
        assert!(switch_guidance(&km, Preset::Gmail).contains("with P"));
    }
}
