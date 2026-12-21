use crate::action::{Action, Context, Mode};
use crate::key::{Code, Key};
use crate::keymap::Keymap;

const MAX_COUNT: u32 = 99_999;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Action { action: Action, count: u32 },
    Pending,
    // Not consumed: the caller handles its own key event (text field, or ignore it).
    Unbound,
    // A pending sequence or count was dropped: by Esc, by a key that cannot extend it, or by
    // timeout (from `tick`). The key that caused it is consumed. The app should clear its status line.
    Cancelled,
}

#[derive(Debug, Clone)]
pub struct Engine {
    keymap: Keymap,
    pending: Vec<Key>,
    count: Option<u32>,
    scope: Option<(Mode, Context)>,
    last_ms: u64,
}

impl Engine {
    pub fn new(keymap: Keymap) -> Engine {
        Engine {
            keymap,
            pending: Vec::new(),
            count: None,
            scope: None,
            last_ms: 0,
        }
    }

    pub fn keymap(&self) -> &Keymap {
        &self.keymap
    }

    pub fn set_keymap(&mut self, keymap: Keymap) {
        self.keymap = keymap;
        self.reset();
    }

    pub fn reset(&mut self) {
        self.pending.clear();
        self.count = None;
    }

    // For a status-line "5g" display.
    pub fn pending(&self) -> (&[Key], Option<u32>) {
        (&self.pending, self.count)
    }

    // When `tick` should next be called; None when no sequence is pending. A bare count never
    // expires (as in vim).
    pub fn deadline(&self) -> Option<u64> {
        (!self.pending.is_empty()).then(|| self.last_ms.saturating_add(self.keymap.timeout_ms()))
    }

    fn expired(&self, now_ms: u64) -> bool {
        self.deadline().is_some_and(|d| now_ms >= d)
    }

    // A pending sequence from another mode/context, or one the caller never ticked, is dropped
    // so a stale prefix cannot swallow the new key.
    pub fn feed(&mut self, mode: Mode, ctx: Context, key: Key, now_ms: u64) -> Outcome {
        if self.scope != Some((mode, ctx)) || self.expired(now_ms) {
            self.reset();
        }
        self.scope = Some((mode, ctx));
        if mode.is_passthrough() {
            return match self.keymap.lookup(mode, ctx, &[key]) {
                Some(action) => Outcome::Action { action, count: 1 },
                None => Outcome::Unbound,
            };
        }
        self.step(mode, ctx, key, now_ms)
    }

    fn step(&mut self, mode: Mode, ctx: Context, key: Key, now_ms: u64) -> Outcome {
        if self.keymap.counts()
            && self.pending.is_empty()
            && key.mods().is_none()
            && let Code::Char(c) = key.code()
            && let Some(d) = c.to_digit(10)
            && (d != 0 || self.count.is_some())
        {
            let n = self.count.unwrap_or(0).saturating_mul(10).saturating_add(d);
            self.count = Some(n.min(MAX_COUNT));
            return Outcome::Pending;
        }

        if key.is_esc() && self.pending.is_empty() && self.count.is_some() {
            self.reset();
            return Outcome::Cancelled;
        }

        self.pending.push(key);
        self.last_ms = now_ms;
        let exact = self.keymap.lookup(mode, ctx, &self.pending);
        let longer = self.keymap.has_longer(mode, ctx, &self.pending);

        match (exact, longer) {
            // The keymap rejects bindings that are also prefixes, so these never overlap.
            (_, true) => Outcome::Pending,
            (Some(action), false) => {
                let count = self.count.take().unwrap_or(1);
                self.reset();
                Outcome::Action { action, count }
            }
            (None, false) => {
                // Like vim: a key that cannot extend the pending input cancels all of it
                // (keys and count) and is itself consumed.
                let had_input = self.pending.len() > 1 || self.count.is_some();
                self.reset();
                if had_input {
                    Outcome::Cancelled
                } else {
                    Outcome::Unbound
                }
            }
        }
    }

    // Discards an expired pending sequence; never fires one.
    pub fn tick(&mut self, now_ms: u64) -> Option<Outcome> {
        if !self.expired(now_ms) {
            return None;
        }
        self.reset();
        Some(Outcome::Cancelled)
    }
}
