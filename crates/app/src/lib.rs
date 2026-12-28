//! rune-mail app shell: pure state and reducers (`state`, `reduce`), the key glue (`keys`),
//! Rune views (`view`, `reader`) and startup wiring (`boot`).

pub mod account;
mod account_catalog;
mod attachments;
mod avatar;
pub mod boot;
pub mod build;
pub mod compose;
mod compose_files;
mod compose_format;
mod compose_motion;
mod compose_view;
pub mod dates;
#[cfg(any(debug_assertions, feature = "tooling"))]
pub mod fixture;
pub mod help;
pub mod keys;
pub mod links;
mod mailto;
mod notifications;
pub mod palette;
pub mod reader;
mod recipients;
pub mod reduce;
mod saved_search;
pub mod search;
#[cfg(any(debug_assertions, feature = "tooling"))]
pub mod selftest;
pub mod settings;
mod settings_panel;
mod snooze;
pub mod state;
pub mod surface;
pub mod text;
mod unified;
pub mod view;
pub mod web;
pub mod webstate;
