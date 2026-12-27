use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use mail_core::sync::SyncOptions;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Accent {
    #[default]
    Indigo,
    Jade,
    Rose,
    Ocean,
}

impl Accent {
    pub const ALL: [Self; 4] = [Self::Indigo, Self::Jade, Self::Rose, Self::Ocean];
    pub fn name(self) -> &'static str {
        match self {
            Self::Indigo => "indigo",
            Self::Jade => "jade",
            Self::Rose => "rose",
            Self::Ocean => "ocean",
        }
    }
}

pub(crate) const MAX_SEND_UNDO_SECONDS: u32 = 300;
pub(crate) const MAX_CACHE_DAYS: u32 = 3650;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

impl Theme {
    pub fn dark(self, system_dark: bool) -> bool {
        match self {
            Self::System => system_dark,
            Self::Light => false,
            Self::Dark => true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Density {
    #[default]
    Comfortable,
    Compact,
}

impl Density {
    pub fn row_height(self) -> f32 {
        match self {
            Self::Comfortable => crate::state::ROW_H,
            Self::Compact => 50.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub send_undo_seconds: u32,
    pub theme: Theme,
    pub density: Density,
    pub accent: Accent,
    pub initials: bool,
    pub cache_days: u32,
    pub notifications: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            send_undo_seconds: 10,
            theme: Theme::System,
            density: Density::Comfortable,
            accent: Accent::default(),
            initials: true,
            cache_days: 30,
            notifications: true,
        }
    }
}

pub(crate) type Signatures = BTreeMap<String, String>;

pub(crate) struct SignatureChange<'a> {
    pub owner: &'a str,
    pub original: &'a str,
    pub text: &'a str,
}

fn signatures(value: &toml::Value) -> Result<Signatures, ()> {
    let mut result = Signatures::new();
    for (owner, body) in value.as_table().ok_or(())? {
        let text = body.as_str().ok_or(())?;
        if !owner.contains('@')
            || owner.chars().any(char::is_whitespace)
            || text.contains('\0')
            || result
                .insert(owner.to_ascii_lowercase(), text.to_owned())
                .is_some()
        {
            return Err(());
        }
    }
    Ok(result)
}

fn write_signature(
    doc: &mut toml_edit::DocumentMut,
    change: SignatureChange<'_>,
) -> Result<(), ()> {
    use toml_edit::{Item, Table, value};
    let entries = doc
        .entry("signatures")
        .or_insert(Item::Table(Table::new()))
        .as_table_like_mut()
        .ok_or(())?;
    let mut keys = entries
        .iter()
        .map(|(key, _)| key)
        .filter(|k| k.eq_ignore_ascii_case(change.owner));
    let key = keys.next().unwrap_or(change.owner).to_owned();
    if keys.next().is_some() {
        return Err(());
    }
    drop(keys);
    let mut next = value(change.text);
    if let Some(old) = entries.get(&key) {
        if old.as_str() != Some(change.original) {
            return Err(());
        }
        *next.as_value_mut().unwrap().decor_mut() = old.as_value().unwrap().decor().clone();
    } else if !change.original.is_empty() {
        return Err(());
    }
    if change.text.trim().is_empty() {
        entries.remove(&key);
    } else {
        entries.insert(&key, next);
    }
    Ok(())
}

#[derive(Default)]
pub struct Loaded {
    pub(crate) signatures: Signatures,
    pub settings: Settings,
    pub diagnostic: Option<String>,
}

impl Settings {
    pub(crate) fn path(offline: bool) -> Option<PathBuf> {
        let override_path = std::env::var_os("RUNE_MAIL_SETTINGS").map(PathBuf::from);
        let default_path = (!offline && override_path.is_none())
            .then(|| dirs::home_dir().map(|home| home.join(".config/rune-mail/settings.toml")))
            .flatten();
        override_path.or(default_path)
    }

    pub fn load(offline: bool) -> Loaded {
        Self::load_from(Self::path(offline).as_deref(), None)
    }

    fn load_from(override_path: Option<&Path>, default_path: Option<&Path>) -> Loaded {
        if override_path.is_some_and(|path| !path.is_absolute()) {
            return invalid("RUNE_MAIL_SETTINGS must be an absolute path");
        }
        let Some(path) = override_path.or(default_path) else {
            return Loaded::default();
        };
        match std::fs::read_to_string(path) {
            Ok(source) => Self::parse(&source),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Loaded::default(),
            Err(_) => invalid("Could not read settings.toml"),
        }
    }

    pub fn parse(source: &str) -> Loaded {
        let Ok(table) = source.parse::<toml::Table>() else {
            return invalid("settings.toml must contain valid TOML");
        };
        Self::from_table(table)
    }

    fn from_table(table: toml::Table) -> Loaded {
        let mut settings = Self::default();
        let mut saved_signatures = Signatures::new();
        let mut errors = Vec::new();
        for (key, value) in table {
            match key.as_str() {
                "signatures" => match signatures(&value) {
                    Ok(items) => saved_signatures = items,
                    Err(()) => {
                        errors.push("signatures must map unique mailbox addresses to plain text")
                    }
                },
                "send_undo_seconds" => match integer(&value, 0, MAX_SEND_UNDO_SECONDS) {
                    Some(seconds) => settings.send_undo_seconds = seconds,
                    None => errors.push("send_undo_seconds must be an integer from 0 to 300"),
                },
                "theme" => match value.as_str() {
                    Some("system") => settings.theme = Theme::System,
                    Some("light") => settings.theme = Theme::Light,
                    Some("dark") => settings.theme = Theme::Dark,
                    _ => errors.push("theme must be system, light or dark"),
                },
                "density" => match value.as_str() {
                    Some("comfortable") => settings.density = Density::Comfortable,
                    Some("compact") => settings.density = Density::Compact,
                    _ => errors.push("density must be comfortable or compact"),
                },
                "accent" => match Accent::ALL
                    .into_iter()
                    .find(|a| value.as_str() == Some(a.name()))
                {
                    Some(a) => settings.accent = a,
                    None => errors.push("accent must be indigo, jade, rose or ocean"),
                },
                "initials" => match value.as_bool() {
                    Some(show) => settings.initials = show,
                    None => errors.push("initials must be true or false"),
                },
                "notifications" => match value.as_bool() {
                    Some(enabled) => settings.notifications = enabled,
                    None => errors.push("notifications must be true or false"),
                },
                "cache_days" => match integer(&value, 1, MAX_CACHE_DAYS) {
                    Some(days) => settings.cache_days = days,
                    None => errors.push("cache_days must be an integer from 1 to 3650"),
                },
                _ if !errors.contains(&"unknown settings were ignored") => {
                    errors.push("unknown settings were ignored")
                }
                _ => {}
            }
        }
        let diagnostic =
            (!errors.is_empty()).then(|| format!("settings.toml: {}", errors.join(". ")));
        Loaded {
            signatures: saved_signatures,
            settings,
            diagnostic,
        }
    }

    pub(crate) fn save_changes(
        self,
        path: &Path,
        original: Settings,
        signature: Option<SignatureChange<'_>>,
    ) -> Result<Loaded, ()> {
        use std::{
            fs,
            io::{ErrorKind, Write},
        };
        use toml_edit::{DocumentMut, value};
        let parent = path.parent().ok_or(())?;
        if !path.is_absolute() || path.is_symlink() {
            return Err(());
        }
        let source = match fs::read_to_string(path) {
            Ok(source) => source,
            Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
            _ => return Err(()),
        };
        let mut doc = source.parse::<DocumentMut>().map_err(|_| ())?;
        let s = self;
        let values = [
            (
                s.theme != original.theme,
                "theme",
                value(match s.theme {
                    Theme::System => "system",
                    Theme::Light => "light",
                    Theme::Dark => "dark",
                }),
            ),
            (
                s.density != original.density,
                "density",
                value(match s.density {
                    Density::Compact => "compact",
                    Density::Comfortable => "comfortable",
                }),
            ),
            (
                s.accent != original.accent,
                "accent",
                value(s.accent.name()),
            ),
            (
                s.initials != original.initials,
                "initials",
                value(s.initials),
            ),
            (
                s.notifications != original.notifications,
                "notifications",
                value(s.notifications),
            ),
            (
                s.send_undo_seconds != original.send_undo_seconds,
                "send_undo_seconds",
                value(i64::from(s.send_undo_seconds)),
            ),
            (
                s.cache_days != original.cache_days,
                "cache_days",
                value(i64::from(s.cache_days)),
            ),
        ];
        for (changed, key, mut item) in values {
            if !changed {
                continue;
            }
            if let Some(old) = doc.get(key) {
                let old = old.as_value().filter(|v| !v.is_inline_table()).ok_or(())?;
                *item.as_value_mut().unwrap().decor_mut() = old.decor().clone();
            }
            doc[key] = item;
        }
        let signature_changed = signature.is_some();
        if let Some(change) = signature {
            write_signature(&mut doc, change)?;
        }
        let edited = doc.to_string();
        let table = edited.parse::<toml::Table>().map_err(|_| ())?;
        if signature_changed
            && table
                .get("signatures")
                .is_some_and(|v| signatures(v).is_err())
        {
            return Err(());
        }
        let loaded = Self::from_table(table);
        fs::create_dir_all(parent).map_err(|_| ())?;
        let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|_| ())?;
        file.write_all(edited.as_bytes()).map_err(|_| ())?;
        file.persist(path).map_err(|_| ())?;
        Ok(loaded)
    }

    pub fn send_delay(self) -> Duration {
        Duration::from_secs(u64::from(self.send_undo_seconds))
    }

    pub fn sync_options(self) -> SyncOptions {
        SyncOptions {
            days: self.cache_days,
            ..SyncOptions::default()
        }
    }
}

fn integer(value: &toml::Value, min: u32, max: u32) -> Option<u32> {
    let value = u32::try_from(value.as_integer()?).ok()?;
    (min..=max).contains(&value).then_some(value)
}

fn invalid(message: &str) -> Loaded {
    Loaded {
        signatures: Signatures::new(),
        settings: Settings::default(),
        diagnostic: Some(message.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mail_core::Draft;
    use mail_core::actor::{Core, Event};
    use mail_core::auth::StaticToken;
    use mail_core::gmail::GmailClient;
    use mail_core::store::Store;
    use std::sync::Arc;

    #[test]
    fn signature_edits_preserve_comments_other_mailboxes_and_external_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let s = Settings::default();
        std::fs::write(
            &path,
            r#"[signatures]
"Me@example.org" = 'Old' # keep
"other@example.org" = 'Other'
"#,
        )
        .unwrap();
        let save = |original: &str, text: &str| {
            s.save_changes(
                &path,
                s,
                Some(SignatureChange {
                    owner: "me@example.org",
                    original,
                    text,
                }),
            )
        };
        let signature = "Regards,\nAndré";
        let loaded = save("Old", signature).unwrap();
        assert_eq!(loaded.signatures["me@example.org"], signature);
        assert!(std::fs::read_to_string(&path).unwrap().contains("# keep"));
        assert!(save("Old", "stale").is_err());
        let loaded = save(signature, "").unwrap();
        assert_eq!(loaded.signatures.len(), 1);
        assert_eq!(loaded.signatures["other@example.org"], "Other");
        assert!(save(signature, "stale").is_err());
        assert_eq!(
            save("", signature).unwrap().signatures["me@example.org"],
            signature
        );
    }

    #[test]
    fn invalid_signatures_are_private_and_never_used() {
        for source in [
            "[signatures]\n'private@example.org' = ['Secret']",
            "[signatures]\n'private@example.org' = 'Secret'\n'PRIVATE@example.org' = 'Other'",
            "[signatures]\n'private@example.org' = 'Secret",
        ] {
            let loaded = Settings::parse(source);
            assert!(loaded.signatures.is_empty());
            let diagnostic = loaded.diagnostic.unwrap();
            assert!(!diagnostic.contains("private") && !diagnostic.contains("Secret"));
        }
    }

    #[test]
    fn appearance_save_preserves_unrelated_values_and_rejects_broken_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config/settings.toml");
        let original = Settings {
            theme: Theme::Dark,
            ..Settings::default()
        };
        let settings = Settings {
            accent: Accent::Ocean,
            initials: false,
            ..Settings::default()
        };
        settings.save_changes(&path, original, None).unwrap();
        assert_eq!(Settings::load_from(Some(&path), None).settings, settings);
        std::fs::write(
            &path,
            "theme='dark' # retained\nsend_undo_seconds=22\n[future]\nx=2",
        )
        .unwrap();
        settings.save_changes(&path, original, None).unwrap();
        let result = std::fs::read_to_string(&path).unwrap();
        assert!(result.contains("# retained"));
        assert!(result.contains("[future]\nx=2"));
        assert_eq!(Settings::parse(&result).settings.send_undo_seconds, 22);
        for bad in ["theme = [", "[theme]\nx=2"] {
            std::fs::write(&path, bad).unwrap();
            assert!(settings.save_changes(&path, original, None).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), bad);
        }
    }

    #[test]
    fn notifications_default_on_and_respect_opt_out() {
        assert!(Settings::default().notifications);
        assert!(Settings::parse("theme = 'dark'").settings.notifications);
        assert!(
            !Settings::parse("notifications = false")
                .settings
                .notifications
        );
        let invalid = Settings::parse("notifications = 'true'");
        assert!(invalid.settings.notifications);
        assert!(invalid.diagnostic.unwrap().contains("notifications"));
    }

    #[test]
    fn valid_fields_are_retained_and_errors_do_not_echo_toml_contents() {
        let loaded = Settings::parse(
            "theme = 'dark'\ndensity = 'compact'\ncache_days = -3\nsend_undo_seconds = 301\nPrivateKey = 'secret'",
        );
        assert_eq!(loaded.settings.theme, Theme::Dark);
        assert!(loaded.settings.theme.dark(false));
        assert!(!Theme::Light.dark(true));
        assert!(Theme::System.dark(true));
        assert_eq!(loaded.settings.density.row_height(), 50.0);
        assert_eq!(loaded.settings.cache_days, 30);
        assert_eq!(loaded.settings.send_undo_seconds, 10);
        let diagnostic = loaded.diagnostic.unwrap();
        assert!(diagnostic.contains("cache_days"));
        assert!(diagnostic.contains("send_undo_seconds"));
        assert!(!diagnostic.contains("PrivateKey"));
        assert!(!diagnostic.contains("secret"));
        let malformed = Settings::parse("secret data {{");
        assert_eq!(malformed.settings, Settings::default());
        assert!(!malformed.diagnostic.unwrap().contains("secret"));
    }

    #[test]
    fn override_takes_precedence_and_no_path_means_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let fallback = dir.path().join("settings.toml");
        let explicit = dir.path().join("override.toml");
        std::fs::write(&fallback, "theme = 'dark'").unwrap();
        std::fs::write(&explicit, "theme = 'light'").unwrap();
        assert_eq!(
            Settings::load_from(None, None).settings,
            Settings::default()
        );
        assert_eq!(
            Settings::load_from(None, Some(&fallback)).settings.theme,
            Theme::Dark
        );
        assert_eq!(
            Settings::load_from(Some(&explicit), Some(&fallback))
                .settings
                .theme,
            Theme::Light
        );
        assert!(
            Settings::load_from(Some(Path::new("relative.toml")), Some(&fallback))
                .diagnostic
                .is_some()
        );
        assert_eq!(
            Settings::load_from(Some(&dir.path().join("absent.toml")), None).settings,
            Settings::default()
        );
        assert!(
            Settings::load_from(Some(dir.path()), None)
                .diagnostic
                .is_some()
        );
    }

    #[test]
    fn new_actor_delay_does_not_change_existing_outbox_deadlines() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("mail.db");
        let queue = |settings: Settings| {
            let client = GmailClient::with_base_url(
                Arc::new(StaticToken("fixture".into())),
                "http://127.0.0.1:1",
            );
            let options = settings.sync_options();
            assert_eq!(options.days, settings.cache_days);
            let (core, events) = Core::spawn(Store::open(&db).unwrap(), client, options);
            core.set_send_delay(settings.send_delay());
            let started = crate::reduce::now_ms();
            let id = core.send(Draft::new());
            let submitted = crate::reduce::now_ms();
            let deadline = loop {
                match events.recv_timeout(Duration::from_secs(3)).unwrap() {
                    Event::SendQueued {
                        id: queued,
                        send_at,
                    } if id == queued => break send_at,
                    Event::SendFailed { reason, .. } => panic!("{reason}"),
                    _ => {}
                }
            };
            assert!(core.shutdown_wait(Duration::from_secs(3)));
            let delay = i64::from(settings.send_undo_seconds) * 1000;
            assert!((started + delay..=submitted + delay).contains(&deadline));
            (id, deadline)
        };
        let (old_id, old_deadline) = queue(Settings {
            send_undo_seconds: 120,
            cache_days: 9,
            ..Settings::default()
        });
        let (new_id, new_deadline) = queue(Settings {
            send_undo_seconds: 180,
            cache_days: 12,
            ..Settings::default()
        });
        let outbox = Store::open_readonly(&db).unwrap().list_outbox().unwrap();
        for (id, deadline) in [(old_id, old_deadline), (new_id, new_deadline)] {
            assert!(
                outbox
                    .iter()
                    .any(|(stored_id, stored_deadline, _)| *stored_id == id
                        && *stored_deadline == deadline)
            );
        }
    }
}
