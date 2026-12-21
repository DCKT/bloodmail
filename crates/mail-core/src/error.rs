use std::io;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("http: {0}")]
    Http(#[from] reqwest::Error),
    #[error("gmail api returned {status}: {body}")]
    Api { status: u16, body: String },
    /// `history.list` answered 404: the stored history id is too old.
    #[error("gmail history id expired")]
    HistoryExpired,
    #[error("auth: {0}")]
    Auth(String),
    #[error("keychain: {0}")]
    Keyring(String),
    /// The keychain has no refresh token for this account: not signed in yet.
    #[error("no stored sign-in (run `rmail login`)")]
    NoToken,
    #[error("database: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("io: {0}")]
    Io(#[from] io::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("decode: {0}")]
    Decode(String),
    #[error(
        "database schema v{found} is newer than this build supports (v{supported}); upgrade rune-mail"
    )]
    SchemaTooNew { found: i64, supported: i64 },
    #[error("database is open by another rune-mail process ({0})")]
    Locked(String),
    #[error("internal error: {0}")]
    Internal(String),
    #[error("sync failed: {0}")]
    Sync(String),
    #[error("the store writer has stopped")]
    Closed,
    #[error("not found: {0}")]
    NotFound(String),
}
