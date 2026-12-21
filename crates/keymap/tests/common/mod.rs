#![allow(dead_code)]
use keymap::{Action, Context, Engine, Mode, Outcome, parse_sequence};

pub struct Rig {
    pub engine: Engine,
    pub now: u64,
}

impl Rig {
    pub fn new(engine: Engine) -> Rig {
        Rig { engine, now: 1000 }
    }

    // Feeds each key of `seq` 10 ms apart and returns every outcome.
    pub fn keys(&mut self, mode: Mode, ctx: Context, seq: &str) -> Vec<Outcome> {
        parse_sequence(seq)
            .unwrap()
            .into_iter()
            .map(|k| {
                self.now += 10;
                self.engine.feed(mode, ctx, k, self.now)
            })
            .collect()
    }

    pub fn last(&mut self, mode: Mode, ctx: Context, seq: &str) -> Outcome {
        self.keys(mode, ctx, seq).pop().unwrap()
    }

    pub fn wait(&mut self, ms: u64) -> Option<Outcome> {
        self.now += ms;
        self.engine.tick(self.now)
    }
}

pub fn act(action: Action) -> Outcome {
    Outcome::Action { action, count: 1 }
}

pub fn act_n(action: Action, count: u32) -> Outcome {
    Outcome::Action { action, count }
}
