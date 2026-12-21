//! The reader surface: where reader effects land. Today a Rune scroll column; slice C swaps this
//! module's bodies for calls into the hosted web view (scroll selectors and page scripts) and
//! pushes `Reader.expanded` / `Reader.cursor` to the page on `expansion`.

use rune::Tx;

use crate::state::State;

fn scroll_key(s: &State) -> String {
    match &s.reader {
        Some(r) => key_for(&r.detail.summary.id, s.account.core_epoch),
        None => "reader-scroll".into(),
    }
}

/// The key of the scroll column of a thread (a fresh column per thread resets the offset).
pub fn key_for(thread_id: &str, epoch: u64) -> String {
    format!("reader-scroll-{epoch}-{thread_id}")
}

/// The offset read answers a frame later and `scroll_to_y` lands a frame after that, so keys in
/// between add to `scroll_pending` and one request stays in flight until a read taken after
/// the scroll was sent shows the offset it started from. Absolute jumps bump `scroll_gen`: a
/// read that started before one is stale and is redone instead of overwriting the jump.
pub fn scroll_by(s: &State, tx: &mut Tx, dy: f32) {
    let key = scroll_key(s);
    if *s.scroll_pending_key.borrow() != key {
        // Distance meant for another thread's column does not carry over.
        s.scroll_pending.set(0.0);
        *s.scroll_pending_key.borrow_mut() = key.clone();
    }
    s.scroll_pending.set(s.scroll_pending.get() + dy);
    if s.scroll_inflight.replace(true) {
        return;
    }
    s.scroll_retries.set(0);
    pump(key, s.scroll_gen.get(), tx);
}

const MAX_RETRIES: u8 = 6;
/// Seconds after a jump during which an offset read may not be trusted (about three frames).
const SETTLE: f64 = 0.05;

fn pump(key: String, gen_at_start: u64, tx: &mut Tx) {
    tx.read_scroll_offset(key.clone(), move |s: &mut State, pos, tx| {
        let current = scroll_key(s);
        // A jump lands a frame or two after it was sent; reads answered before that still
        // show the old offset. That holds for two reads at most and for `SETTLE` seconds at most, so
        // a key pressed long after the jump does not wait for reads that have nothing to ignore.
        let reads = s.scroll_settle.get();
        s.scroll_settle.set(reads.saturating_sub(1));
        let settling = reads > 0 && tx.clock() - s.scroll_jump_at.get() < SETTLE;
        let stale = s.scroll_gen.get() != gen_at_start || settling;
        let moved = current != key;
        let tries = s.scroll_retries.get();
        let pending = s.scroll_pending.get();
        if pending == 0.0 && !moved {
            s.scroll_inflight.set(false);
            return;
        }
        match pos {
            Some(p) if !stale && !moved && pending != 0.0 => {
                s.scroll_pending.set(0.0);
                tx.scroll_to_y(key.clone(), (p.offset[1] + pending).max(0.0));
                pump(key, gen_at_start, tx);
            }
            // The surface changed, a jump overtook the read, or the column was not mounted
            // yet: read again, for the current surface, keeping what is pending.
            _ if pending != 0.0 && tries < MAX_RETRIES => {
                s.scroll_retries.set(tries + 1);
                pump(current, s.scroll_gen.get(), tx);
            }
            _ => s.scroll_inflight.set(false),
        }
    });
}

pub fn scroll_top(s: &State, tx: &mut Tx) {
    jump(s, tx);
    tx.scroll_to_y(scroll_key(s), 0.0);
}

pub fn scroll_bottom(s: &State, tx: &mut Tx) {
    jump(s, tx);
    // Clamped to the content's end.
    tx.scroll_to_y(scroll_key(s), 1.0e9);
}

fn jump(s: &State, tx: &Tx) {
    s.scroll_pending.set(0.0);
    s.scroll_gen.set(s.scroll_gen.get() + 1);
    s.scroll_settle.set(2);
    s.scroll_jump_at.set(tx.clock());
}

pub fn scroll_to_message(s: &State, tx: &mut Tx, id: &str) {
    jump(s, tx);
    tx.scroll_into_view(format!("msg-{id}"));
}

/// Expansion changed; the Rune cards re-render from state on their own.
pub fn expansion(_: &State, _: &mut Tx) {}
