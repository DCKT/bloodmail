//! Glue between Rune key events and the pure engine in `State::handle_key`.

use std::time::Duration;

use keymap::{Code, Key, Mods};
use rune::{KeyEvent, Tx, WakeKey};

use crate::reduce::Effect;
use crate::state::State;
use crate::surface;

const PENDING_TIMEOUT: WakeKey = WakeKey::new(1);
const MINUTE_WAKE: WakeKey = WakeKey::new(2);
const PREFETCH_WAKE: WakeKey = WakeKey::new(3);
const PENDING_WAKE: WakeKey = WakeKey::new(4);
const DRAFT_WAKE: WakeKey = WakeKey::new(5);
/// Selection must rest this long before its thread is prefetched.
const PREFETCH_DELAY: f64 = 0.12;
/// A document that is not ready after this long gives way to the plain-text reader.
const PENDING_DELAY: f64 = 0.15;

/// Rune `KeyEvent` to engine keys, following crates/keymap/README.md. Empty: not bindable.
pub fn convert(ev: &KeyEvent) -> Vec<Key> {
    let m = &ev.mods;
    let mods = Mods {
        ctrl: m.ctrl,
        shift: m.shift,
        alt: m.alt,
        cmd: m.cmd,
    };
    match &ev.key {
        rune::Key::Text(s) => s
            .chars()
            .map(|c| {
                // Option-composed characters ("{" on AZERTY) are already the typed char; only
                // Option+ASCII letters/digits stay a chord.
                let mut mods = mods;
                if mods.alt && !c.is_ascii_alphanumeric() {
                    mods.alt = false;
                }
                Key::new(Code::Char(c), mods)
            })
            .collect(),
        rune::Key::Command(c) => vec![Key::new(Code::Char(*c), mods)],
        rune::Key::Function(n) => Key::try_new(Code::F(*n), mods).into_iter().collect(),
        named => {
            let code = match named {
                rune::Key::Enter => Code::Enter,
                rune::Key::Escape => Code::Esc,
                rune::Key::Tab => Code::Tab,
                rune::Key::Backspace => Code::Backspace,
                rune::Key::Delete => Code::Delete,
                rune::Key::Left => Code::Left,
                rune::Key::Right => Code::Right,
                rune::Key::Up => Code::Up,
                rune::Key::Down => Code::Down,
                rune::Key::Home => Code::Home,
                rune::Key::End => Code::End,
                rune::Key::PageUp => Code::PageUp,
                rune::Key::PageDown => Code::PageDown,
                _ => return vec![],
            };
            vec![Key::new(code, mods)]
        }
    }
}

pub(crate) fn now_ms(tx: &Tx) -> u64 {
    (tx.clock().max(0.0) * 1000.0) as u64
}

pub fn apply(s: &State, effects: Vec<Effect>, tx: &mut Tx) {
    for e in effects {
        if crate::web::apply_effect(s, &e) {
            continue;
        }
        match e {
            Effect::SchedulePrefetch => {
                s.web.prefetch_due.set(tx.clock() + PREFETCH_DELAY);
                tx.wake_after_key(PREFETCH_WAKE, Duration::from_secs_f64(PREFETCH_DELAY));
            }
            Effect::SchedulePending => {
                s.web.pending_due.set(tx.clock() + PENDING_DELAY);
                tx.wake_after_key(PENDING_WAKE, Duration::from_secs_f64(PENDING_DELAY));
            }
            Effect::CaptureListOffset => {
                tx.read_scroll_offset("list-viewport", |s: &mut State, pos, _| {
                    if let Some(pos) = pos {
                        s.remember_list_offset(pos.offset[1]);
                    }
                })
            }
            Effect::RestoreListOffset(y) => tx.scroll_to_y("list-viewport", y),
            Effect::ScrollList(id) => {
                if s.uses_inbox_slots()
                    && let Some(index) = s.win.pos_of(&id)
                {
                    tx.scroll_into_view_in("list-viewport", format!("g{}", s.win.base + index));
                } else {
                    tx.scroll_into_view(id);
                }
            }
            Effect::ShiftListRows(rows) => tx.scroll_by_f64(
                "list-viewport",
                None,
                Some(rows as f64 * f64::from(s.settings.density.row_height())),
            ),
            Effect::ScrollHelp(scroll) => match scroll {
                crate::help::Scroll::Lines(lines) => {
                    tx.scroll_by_f64("help-scroll", None, Some(24.0 * f64::from(lines)))
                }
                crate::help::Scroll::Pages(pages) => tx.scroll_page("help-scroll", pages),
                crate::help::Scroll::Top => tx.scroll_to_y("help-scroll", 0.0),
                crate::help::Scroll::Bottom => tx.scroll_to_bottom_instant("help-scroll"),
            },
            Effect::ScrollReaderBy(dy) => surface::scroll_by(s, tx, dy),
            Effect::ScrollReaderTop => surface::scroll_top(s, tx),
            Effect::ScrollReaderBottom => surface::scroll_bottom(s, tx),
            Effect::ScrollMessage(id) => surface::scroll_to_message(s, tx, &id),
            Effect::ReaderExpansion => surface::expansion(s, tx),
            Effect::FetchBody(id) => {
                let (owner, raw) = crate::unified::split(&id);
                if let Some(core) = s.mailbox_core(owner) {
                    core.fetch_body_now(raw);
                }
            }
            Effect::FocusCmdline => tx.focus_when_shown("cmdline", true),
            Effect::FocusPalette => tx.focus_when_shown("palette-input", true),
            Effect::FocusPicker => tx.focus_when_shown("label-filter", true),
            Effect::FocusSignature => tx.focus_when_shown("signature-input", true),
            Effect::FocusSavedName => tx.focus_when_shown("saved-name", true),
            Effect::FocusSearch => tx.focus_when_shown("search-input", true),
            Effect::RunSearch { generation, query } => {
                if let Some(worker) = &s.search.worker {
                    worker.submit(generation, query);
                }
            }
            Effect::CancelSearch => {
                if let Some(worker) = &s.search.worker {
                    worker.cancel();
                }
            }
            Effect::RunRemoteSearch { generation, query } => {
                s.start_remote_search(generation, query);
            }
            Effect::CancelRemoteSearch => {
                for core in s.core.iter().chain(
                    s.unified
                        .sessions
                        .values()
                        .filter_map(|session| session.core.as_ref()),
                ) {
                    core.cancel_remote_search();
                }
            }
            Effect::RevealBodyCaret => tx.scroll_center_highlight_unless_visible_in_instant(
                "compose-body-scroll",
                "compose-body",
                "compose-caret",
            ),
            Effect::FocusComposer(field) => tx.focus_when_shown(field.key(), true),
            Effect::Blur => tx.blur(),
            Effect::Quit => tx.quit(),
            // Web-only effects the platform module already handled (or that have no web view).
            _ => {}
        }
    }
}

/// (Re)arms the timeout wake for a pending key sequence.
pub fn schedule(s: &State, tx: &mut Tx) {
    match s
        .engine
        .deadline()
        .into_iter()
        .chain(s.writing.discard_prefix)
        .min()
    {
        Some(d) => tx.wake_after_key(
            PENDING_TIMEOUT,
            Duration::from_millis(d.saturating_sub(now_ms(tx))),
        ),
        None => tx.cancel_wake(PENDING_TIMEOUT),
    }
    match s.writing.editor.as_ref().and_then(|editor| editor.save_at) {
        Some(deadline) => tx.wake_after_key(
            DRAFT_WAKE,
            Duration::from_millis(deadline.saturating_sub(now_ms(tx))),
        ),
        None => tx.cancel_wake(DRAFT_WAKE),
    }
}

pub fn composer_changed(s: &mut State, tx: &mut Tx) {
    s.composer_changed(now_ms(tx));
    schedule(s, tx);
}

/// `App::on_key_capture` hook.
pub fn capture(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.mods.cmd
        && !s.account.blocks_mail()
        && s.snoozes.dialog.is_none()
        && s.search.saved.is_none()
        && s.attachments.is_none()
        && !s.help
        && s.settings_panel.is_none()
        && s.search.prompt.is_none()
        && s.mode != keymap::Mode::Command
        && s.web_shown()
    {
        match ev.key {
            rune::Key::Command('c') => {
                if let Some(p) = crate::web::current() {
                    p.copy(|_| {});
                }
                return true;
            }
            rune::Key::Command('a') => {
                if let (Some(p), Some(r)) = (crate::web::current(), &s.reader) {
                    p.select_all(r.cursor);
                }
                return true;
            }
            _ => {}
        }
    }
    let keys = convert(ev);
    if keys.is_empty() {
        return false;
    }
    let (now, repeat) = (now_ms(tx), tx.key_repeat());
    let mut consumed = false;
    let mut fx = Vec::new();
    for k in keys {
        let (c, f) = s.handle_key(k, now, repeat);
        consumed |= c;
        fx.extend(f);
    }
    apply(s, fx, tx);
    schedule(s, tx);
    consumed
}

/// `AppSpec::poll`: expires a pending sequence.
pub fn poll(s: &mut State, clock: f64, tx: &mut Tx) -> bool {
    let expired = s.tick((clock.max(0.0) * 1000.0) as u64);
    if s.web.prefetch_for.is_some() && clock >= s.web.prefetch_due.get() {
        let fx = s.web_take_prefetch();
        apply(s, fx, tx);
    }
    crate::web::sync_dark();
    crate::web::sync_size(s.web_shown() || s.web_pending());
    let due = s.web.pending_due.get();
    let slow = due > 0.0 && clock >= due && s.web_pending_elapsed();
    // An early wake must not strand a pending sequence.
    schedule(s, tx);
    let toast_up = s.toast_end_ms().is_some();
    let send_seconds = s.send_seconds();
    let new_minute = s.refresh_clock();
    let mut to_next_minute = 60_000 - (s.now_ms.rem_euclid(60_000)) as u64 + 50;
    // The undo toast leaves on its own: wake for its expiry, not just the minute.
    if let Some(end) = s.toast_end_ms() {
        to_next_minute = to_next_minute.min((end - s.now_ms).max(1) as u64);
    }
    let wake = s.wake_snoozes(s.now_ms);
    let woke = wake.is_some();
    if let Some(fx) = wake {
        apply(s, fx, tx);
    }
    if let Some(deadline) = s.snoozes.next {
        to_next_minute = to_next_minute.min(deadline.saturating_sub(s.now_ms).max(1) as u64);
    }
    if let Some(send_wake) = s.send_wake_ms() {
        to_next_minute = to_next_minute.min(send_wake);
    }
    tx.wake_after_key(MINUTE_WAKE, Duration::from_millis(to_next_minute));
    // The toast was up when the poll started and is past its time now.
    let toast_gone = toast_up && s.toast_end_ms().is_none();
    woke || expired || new_minute || slow || toast_gone || send_seconds != s.send_seconds()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::Mods as RMods;

    fn ev(key: rune::Key, mods: RMods) -> KeyEvent {
        KeyEvent { key, mods }
    }

    #[test]
    fn ctrl_letters_and_shift_space_follow_the_readme() {
        let ctrl = RMods {
            ctrl: true,
            ..RMods::default()
        };
        assert_eq!(
            convert(&ev(rune::Key::Text("d".into()), ctrl)),
            [Key::ctrl('d')]
        );
        let shift = RMods {
            shift: true,
            ..RMods::default()
        };
        let k = convert(&ev(rune::Key::Text(" ".into()), shift));
        assert_eq!(k[0].code(), Code::Space);
        assert!(k[0].mods().shift);
        assert_eq!(
            convert(&ev(rune::Key::Text("g".into()), shift)),
            [Key::char('G')]
        );
    }

    #[test]
    fn option_composed_punctuation_is_plain_and_unbindable_keys_are_dropped() {
        let alt = RMods {
            alt: true,
            ..RMods::default()
        };
        assert_eq!(
            convert(&ev(rune::Key::Text("}".into()), alt)),
            [Key::char('}')]
        );
        assert!(convert(&ev(rune::Key::Function(13), RMods::default())).is_empty());
        assert!(convert(&ev(rune::Key::CapsLock, RMods::default())).is_empty());
        assert_eq!(
            convert(&ev(rune::Key::Escape, RMods::default())),
            [Key::plain(Code::Esc)]
        );
    }
}
