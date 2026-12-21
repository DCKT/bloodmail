use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::Bound;
use std::str::FromStr;

use crate::action::{Action, Context, Mode, Scope};
use crate::error::Error;
use crate::key::{Code, Key, format_sequence, parse_sequence};

const VIM: &str = include_str!("../presets/vim.toml");
const GMAIL: &str = include_str!("../presets/gmail.toml");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Preset {
    Vim,
    Gmail,
}

impl Preset {
    pub fn name(self) -> &'static str {
        match self {
            Preset::Vim => "vim",
            Preset::Gmail => "gmail",
        }
    }
}

impl fmt::Display for Preset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Preset {
    type Err = ();

    fn from_str(s: &str) -> Result<Preset, ()> {
        match s {
            "vim" => Ok(Preset::Vim),
            "gmail" => Ok(Preset::Gmail),
            _ => Err(()),
        }
    }
}

// `source` is the config section the binding came from (e.g. "vim.normal.global"), kept for
// error messages; `order` says which binding was applied last.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Slot {
    action: Option<Action>,
    source: String,
    order: u32,
}

type Table = BTreeMap<Vec<Key>, Slot>;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    mode: Mode,
    scope: Scope,
    seq: Vec<Key>,
    action: Option<Action>,
    section: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Overlay {
    counts: Option<bool>,
    timeout_ms: Option<u64>,
    entries: Vec<Entry>,
}

// keys.toml: optional `preset = "vim" | "gmail"`, sections that apply to both presets, and
// `[vim.<mode>.<scope>]` / `[gmail.<mode>.<scope>]` sections that apply to one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserConfig {
    preset: Option<Preset>,
    shared: Overlay,
    vim: Overlay,
    gmail: Overlay,
}

impl UserConfig {
    // Also checks the config against both presets, so a bad `[vim.*]` section fails at load
    // time even when `preset = "gmail"`.
    pub fn parse(src: &str) -> Result<UserConfig, Error> {
        let cfg = UserConfig::parse_unchecked(src)?;
        for preset in [Preset::Vim, Preset::Gmail] {
            Keymap::build(preset, &cfg)?;
        }
        Ok(cfg)
    }

    fn parse_unchecked(src: &str) -> Result<UserConfig, Error> {
        let mut doc = parse_toml(src)?;
        let mut cfg = UserConfig::default();
        if let Some(v) = doc.remove("preset") {
            let name = v
                .as_str()
                .ok_or_else(|| setting("preset", "expected \"vim\" or \"gmail\""))?;
            cfg.preset = Some(name.parse().map_err(|_| {
                setting(
                    "preset",
                    &format!("unknown preset {name:?} (expected \"vim\" or \"gmail\")"),
                )
            })?);
        }
        for (key, slot) in [("vim", &mut cfg.vim), ("gmail", &mut cfg.gmail)] {
            if let Some(v) = doc.remove(key) {
                let table = v.as_table().ok_or_else(|| Error::Section {
                    section: key.to_string(),
                    reason: format!(
                        "expected a table of [{key}.<mode>.<scope>] sections, found {}",
                        v.type_str()
                    ),
                })?;
                *slot = parse_overlay(table.clone(), &format!("{key}."))?;
            }
        }
        cfg.shared = parse_overlay(doc, "")?;
        Ok(cfg)
    }

    pub fn preset(&self) -> Option<Preset> {
        self.preset
    }
}

fn parse_toml(src: &str) -> Result<toml::Table, Error> {
    src.parse()
        .map_err(|e: toml::de::Error| Error::Toml(e.to_string()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keymap {
    preset: Preset,
    counts: bool,
    timeout_ms: u64,
    order: u32,
    // A stored `None` is an explicit "none": it hides the same sequence in less specific scopes.
    tables: BTreeMap<(Mode, Scope), Table>,
}

impl Keymap {
    pub fn preset(preset: Preset) -> Keymap {
        let src = match preset {
            Preset::Vim => VIM,
            Preset::Gmail => GMAIL,
        };
        let built = parse_toml(src)
            .and_then(|t| parse_overlay(t, ""))
            .and_then(|ov| {
                let mut km = Keymap {
                    preset,
                    counts: false,
                    timeout_ms: 1000,
                    order: 0,
                    tables: BTreeMap::new(),
                };
                km.apply_overlay(&ov);
                km.validate()?;
                Ok(km)
            });
        built.unwrap_or_else(|e| panic!("built-in {preset} preset is invalid: {e}"))
    }

    pub fn build(preset: Preset, config: &UserConfig) -> Result<Keymap, Error> {
        Keymap::preset(preset).apply(config)
    }

    // Merges the shared sections and the sections for this keymap's own preset.
    pub fn with_overrides(&self, toml: &str) -> Result<Keymap, Error> {
        self.apply(&UserConfig::parse_unchecked(toml)?)
    }

    fn apply(&self, config: &UserConfig) -> Result<Keymap, Error> {
        let mut km = self.clone();
        km.apply_overlay(&config.shared);
        km.apply_overlay(match self.preset {
            Preset::Vim => &config.vim,
            Preset::Gmail => &config.gmail,
        });
        km.validate()?;
        Ok(km)
    }

    pub fn counts(&self) -> bool {
        self.counts
    }

    pub fn timeout_ms(&self) -> u64 {
        self.timeout_ms
    }

    pub fn lookup(&self, mode: Mode, ctx: Context, seq: &[Key]) -> Option<Action> {
        for scope in Scope::chain(ctx) {
            if let Some(slot) = self.tables.get(&(mode, *scope)).and_then(|t| t.get(seq)) {
                return slot.action;
            }
        }
        None
    }

    fn slot(&self, mode: Mode, ctx: Context, seq: &[Key]) -> Option<&Slot> {
        Scope::chain(ctx)
            .iter()
            .find_map(|scope| self.tables.get(&(mode, *scope)).and_then(|t| t.get(seq)))
    }

    pub(crate) fn has_longer(&self, mode: Mode, ctx: Context, seq: &[Key]) -> bool {
        Scope::chain(ctx).iter().any(|scope| {
            let Some(table) = self.tables.get(&(mode, *scope)) else {
                return false;
            };
            table
                .range::<[Key], _>((Bound::Included(seq), Bound::Unbounded))
                .take_while(|(k, _)| k.starts_with(seq))
                .any(|(k, _)| k.len() > seq.len() && self.lookup(mode, ctx, k).is_some())
        })
    }

    // Effective bindings for a (mode, context), sorted by sequence.
    pub fn bindings(&self, mode: Mode, ctx: Context) -> Vec<(Vec<Key>, Action)> {
        let seqs: BTreeSet<&Vec<Key>> = Scope::chain(ctx)
            .iter()
            .filter_map(|scope| self.tables.get(&(mode, *scope)))
            .flat_map(|t| t.keys())
            .collect();
        seqs.into_iter()
            .filter_map(|s| self.lookup(mode, ctx, s).map(|a| (s.clone(), a)))
            .collect()
    }

    fn apply_overlay(&mut self, ov: &Overlay) {
        if let Some(c) = ov.counts {
            self.counts = c;
        }
        if let Some(t) = ov.timeout_ms {
            self.timeout_ms = t;
        }
        for e in &ov.entries {
            self.order += 1;
            let slot = Slot {
                action: e.action,
                source: e.section.clone(),
                order: self.order,
            };
            self.tables
                .entry((e.mode, e.scope))
                .or_default()
                .insert(e.seq.clone(), slot);
        }
    }

    // Rules that depend on the merged result: digits vs counts, and prefix ambiguity. Rejecting
    // ambiguity here means a timeout can only ever discard a sequence, never decide between two.
    fn validate(&self) -> Result<(), Error> {
        if self.counts {
            for ((mode, _), table) in &self.tables {
                if mode.is_passthrough() {
                    continue;
                }
                for (seq, slot) in table {
                    let first = seq[0];
                    if slot.action.is_some()
                        && first.mods().is_none()
                        && matches!(first.code(), Code::Char('1'..='9'))
                    {
                        return Err(Error::Binding {
                            section: slot.source.clone(),
                            key: format_sequence(seq),
                            reason: "digits 1-9 start a count while counts are enabled; \
                                     disable counts or bind another key"
                                .into(),
                        });
                    }
                }
            }
        }
        for mode in Mode::ALL.into_iter().filter(|m| !m.is_passthrough()) {
            for ctx in [Context::List, Context::Reader, Context::Composer] {
                let b = self.bindings(mode, ctx);
                for (a, _) in &b {
                    if let Some((longer, _)) = b
                        .iter()
                        .find(|(c, _)| c.len() > a.len() && c.starts_with(a))
                    {
                        // Blame the section applied last: that is the one the user just wrote.
                        let (Some(sa), Some(sl)) =
                            (self.slot(mode, ctx, a), self.slot(mode, ctx, longer))
                        else {
                            continue;
                        };
                        let culprit = if sa.order >= sl.order { sa } else { sl };
                        return Err(Error::Binding {
                            section: culprit.source.clone(),
                            key: format_sequence(a),
                            reason: format!(
                                "is bound but is also a prefix of {:?}; a binding may not be a prefix of another \
                                 (unbind one with \"none\")",
                                format_sequence(longer)
                            ),
                        });
                    }
                }
            }
        }
        Ok(())
    }
}

fn setting(name: &str, reason: &str) -> Error {
    Error::Setting {
        name: name.to_string(),
        reason: reason.to_string(),
    }
}

fn describe(v: &toml::Value) -> String {
    let t = v.type_str();
    let article = if t.starts_with(['a', 'e', 'i', 'o', 'u']) {
        "an"
    } else {
        "a"
    };
    format!("{article} {t}")
}

fn parse_overlay(doc: toml::Table, prefix: &str) -> Result<Overlay, Error> {
    let mut ov = Overlay::default();
    for (name, value) in doc {
        match name.as_str() {
            "counts" => {
                ov.counts = Some(
                    value
                        .as_bool()
                        .ok_or_else(|| setting(&name, "expected true or false"))?,
                );
            }
            "timeout_ms" => {
                let n = value
                    .as_integer()
                    .and_then(|n| u64::try_from(n).ok())
                    .filter(|n| *n > 0)
                    .ok_or_else(|| setting(&name, "expected a positive integer (milliseconds)"))?;
                ov.timeout_ms = Some(n);
            }
            _ => {
                let mode =
                    Mode::from_name(&name).ok_or_else(|| Error::UnknownSection(name.clone()))?;
                let scopes = value.as_table().ok_or_else(|| Error::Section {
                    section: format!("{prefix}{name}"),
                    reason: format!(
                        "expected a table with scope sections such as [{prefix}{name}.list], found {}",
                        describe(&value)
                    ),
                })?;
                for (scope_name, scope_val) in scopes {
                    let section = format!("{prefix}{name}.{scope_name}");
                    let mut seen = BTreeSet::new();
                    let Some(binds) = scope_val.as_table() else {
                        return Err(Error::Section {
                            section: format!("{prefix}{name}"),
                            reason: format!(
                                "{scope_name:?} is {}, not a scope table. Bindings belong under a scope header, \
                                 e.g. [{prefix}{name}.list] with {scope_name} = ... (scopes: global, mail, list, reader, composer)",
                                describe(scope_val)
                            ),
                        });
                    };
                    let scope =
                        Scope::from_name(scope_name).ok_or_else(|| Error::UnknownScope {
                            mode: name.clone(),
                            scope: scope_name.clone(),
                        })?;
                    for (key, val) in binds {
                        let binding_err = |reason: String| Error::Binding {
                            section: section.clone(),
                            key: key.clone(),
                            reason,
                        };
                        let seq = parse_sequence(key).map_err(|e| match e {
                            Error::Notation { reason, .. } => binding_err(reason),
                            other => other,
                        })?;
                        if !seen.insert(seq.clone()) {
                            return Err(Error::Duplicate {
                                section: section.clone(),
                                key: format_sequence(&seq),
                            });
                        }
                        if mode.is_passthrough() && seq.len() > 1 {
                            return Err(binding_err(format!(
                                "{mode} mode binds single keys only, not sequences (text input must reach the editor)"
                            )));
                        }
                        let action_name = val.as_str().ok_or_else(|| {
                            binding_err(format!("action must be a string, found {}", describe(val)))
                        })?;
                        let action = if action_name == "none" {
                            None
                        } else {
                            Some(Action::from_name(action_name).ok_or_else(|| {
                                binding_err(format!("unknown action {action_name:?}"))
                            })?)
                        };
                        ov.entries.push(Entry {
                            mode,
                            scope,
                            seq,
                            action,
                            section: section.clone(),
                        });
                    }
                }
            }
        }
    }
    Ok(ov)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tables_of(km: &Keymap) -> Vec<(Mode, Scope, &Table)> {
        km.tables.iter().map(|((m, s), t)| (*m, *s, t)).collect()
    }

    // A narrower scope repeating a key of a broader one is dead weight or a hidden override.
    #[test]
    fn presets_have_no_shadowed_keys_across_scopes() {
        for p in [Preset::Vim, Preset::Gmail] {
            let km = Keymap::preset(p);
            for (mode, scope, table) in tables_of(&km) {
                let broader: &[Scope] = match scope {
                    Scope::Ctx(Context::Composer) | Scope::Mail => &[Scope::Global],
                    Scope::Ctx(_) => &[Scope::Mail, Scope::Global],
                    Scope::Global => &[],
                };
                for seq in table.keys() {
                    // gmail: Esc closes the composer instead of just leaving insert mode.
                    let intentional = p == Preset::Gmail
                        && mode == Mode::Insert
                        && format_sequence(seq) == "<Esc>";
                    if intentional {
                        continue;
                    }
                    for b in broader {
                        let shadowed = km
                            .tables
                            .get(&(mode, *b))
                            .is_some_and(|t| t.contains_key(seq));
                        assert!(
                            !shadowed,
                            "{p} {mode}.{} repeats {} from {}",
                            scope.name(),
                            format_sequence(seq),
                            b.name()
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn presets_do_not_use_none() {
        for p in [Preset::Vim, Preset::Gmail] {
            let km = Keymap::preset(p);
            assert!(
                tables_of(&km)
                    .iter()
                    .all(|(_, _, t)| t.values().all(|s| s.action.is_some())),
                "{p}"
            );
        }
    }
}
