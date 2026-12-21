use std::path::PathBuf;

use crate::pool::Doc;
use crate::sanitize::{self, Cids};

pub fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures")
}

pub fn raw() -> Vec<(String, String)> {
    let mut v: Vec<_> = std::fs::read_dir(dir())
        .expect("fixtures dir")
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "html"))
        .map(|e| {
            let n = e.path().file_stem().unwrap().to_string_lossy().into_owned();
            (n, std::fs::read_to_string(e.path()).unwrap())
        })
        .collect();
    v.sort();
    v
}

pub fn names() -> Vec<String> {
    raw().into_iter().map(|(n, _)| n).collect()
}

pub fn docs() -> Vec<Doc> {
    let cids: Cids = sanitize::load_cids(&dir());
    raw()
        .into_iter()
        .map(|(name, html)| {
            let p = sanitize::prepare(&html, &cids, true);
            Doc {
                plain: sanitize::plain(&html),
                html: p.html,
                links: p.links,
                name,
            }
        })
        .collect()
}
