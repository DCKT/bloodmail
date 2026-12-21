//! Email HTML to inert documents. `sanitize` is the single-body pipeline (also used by the spike);
//! `ThreadDoc` builds one document per thread with each body in its own declarative shadow root.

mod complexity;
mod copy;
mod css;
mod links;
mod plain;
pub mod sanitize;
mod thread;

pub use copy::sanitize_copy;
pub use links::{Link, Reason};
pub use sanitize::{
    BLOCK_RULES, CSP, Cids, Prepared, load_cids, normalize_cid, references_cid, rules_id,
};
pub use thread::{
    Body, MessageAnchor, MessageFragment, MessageInput, Options, Theme, ThreadDoc, ThreadInput,
};
