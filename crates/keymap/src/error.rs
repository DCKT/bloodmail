use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum Error {
    #[error("invalid TOML: {0}")]
    Toml(String),
    #[error("invalid key notation {input:?}: {reason}")]
    Notation { input: String, reason: String },
    #[error("[{section}] key {key:?}: {reason}")]
    Binding {
        section: String,
        key: String,
        reason: String,
    },
    #[error("[{section}] key {key:?} is bound twice")]
    Duplicate { section: String, key: String },
    #[error(
        "unknown section {0:?} (expected counts, timeout_ms, preset, vim, gmail, or a mode: normal, visual, insert, command, hint)"
    )]
    UnknownSection(String),
    #[error("[{section}] {reason}")]
    Section { section: String, reason: String },
    #[error("[{mode}] unknown scope {scope:?} (expected global, mail, list, reader, composer)")]
    UnknownScope { mode: String, scope: String },
    #[error("setting {name:?}: {reason}")]
    Setting { name: String, reason: String },
    #[error("empty command")]
    EmptyCommand,
    #[error("unknown command {0:?}")]
    UnknownCommand(String),
    #[error("command {command:?}: {reason}")]
    BadArgument { command: String, reason: String },
}
