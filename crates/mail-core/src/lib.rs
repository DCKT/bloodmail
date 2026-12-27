//! rune-mail core: Gmail client, SQLite store and sync. No UI.

pub mod actor;
pub mod attachment;
pub use attachment::Attachment;
pub mod auth;
pub mod error;
pub mod gmail;
pub mod mime;
pub mod ops;
pub mod store;
pub mod sync;

pub use error::{Error, Result};
pub use ops::{GroupId, Op};
pub mod compose;
mod formatting;
pub use compose::{Draft, DraftKind, Mailbox, SendId};
pub use formatting::{FormatRange, TextStyle};
