use std::cell::Cell;

use rune::{NativeView, Pixels};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pane {
    List,
    Reader,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Normal,
    Hint,
}

#[derive(Clone, Debug)]
pub struct Hint {
    pub label: String,
    pub url: String,
    pub rect: [f32; 4],
}

/// One stacked tile of option A, at most 8192 px per side.
pub struct Tile {
    pub px: Pixels,
    pub w: u32,
    pub h: u32,
}

pub struct State {
    pub names: Vec<String>,
    pub selected: usize,
    pub pane: Pane,
    pub open: Option<usize>,
    pub mode: Mode,
    pub pending: String,
    pub slot: NativeView,
    /// Reader viewport as laid out, written by `view`.
    pub reader_rect: Cell<[f32; 4]>,
    pub hints: Vec<Hint>,
    pub typed: String,
    pub palette: bool,
    pub toast: Option<String>,
    pub keys_seen: u32,
    pub last_key: String,
    pub shown_n: u32,
    pub picks: Vec<String>,
    pub prefetch: bool,
    pub tiles: Vec<Tile>,
}

impl Default for State {
    fn default() -> Self {
        let init = crate::INIT.lock().unwrap().clone();
        State {
            names: crate::fixtures::names(),
            selected: 0,
            pane: Pane::List,
            open: None,
            mode: Mode::Normal,
            pending: String::new(),
            slot: crate::host_slot(),
            reader_rect: Cell::new([0.0; 4]),
            hints: vec![],
            typed: String::new(),
            palette: init == "palette",
            toast: (init == "toast").then(|| "Archived 1 conversation".to_string()),
            keys_seen: 0,
            last_key: String::new(),
            shown_n: 0,
            picks: vec![],
            prefetch: crate::cfg().prefetch,
            tiles: vec![],
        }
    }
}
