//! Reducer timings on a big fixture. Run by hand:
//! `RUNE_MAIL_PERF_DB=<db> cargo test --release -p app --test perf -- --ignored --nocapture`

use std::time::Instant;

use app::state::{Keys, State, Sync};
use keymap::Key;
use mail_core::actor::Event;
use mail_core::store::Store;

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

#[test]
#[ignore]
fn windowed_list_stays_cheap() {
    let path = std::env::var("RUNE_MAIL_PERF_DB").expect("RUNE_MAIL_PERF_DB");
    let t = Instant::now();
    let mut s = State::new(
        Some(Store::open_readonly(path.as_ref()).unwrap()),
        None,
        Sync::Local,
        Keys::defaults(),
    );
    println!(
        "state build (first window + count): {:.2} ms, total {}",
        ms(t),
        s.total
    );
    if s.total == 100_000 {
        profile_destinations(s.db.as_ref().unwrap());
    }
    let t = Instant::now();
    s.load_unread_sync();
    println!("unread set load (background in the app): {:.2} ms", ms(t));
    let press = |s: &mut State, keys: &str| {
        let t = Instant::now();
        for (i, c) in keys.chars().enumerate() {
            s.handle_key(Key::char(c), 1000 + i as u64 * 10, false);
        }
        ms(t)
    };
    s.on_visible(0..10);
    println!("first G: {:.2} ms", press(&mut s, "G"));
    println!("gg: {:.2} ms", press(&mut s, "gg"));
    println!("G again: {:.2} ms", press(&mut s, "G"));
    println!("gg then 20000j: {:.2} ms", {
        press(&mut s, "gg");
        press(&mut s, "20000j")
    });
    press(&mut s, "G");
    println!("l at the end: {:.2} ms", press(&mut s, "l"));
    println!("J at the end: {:.2} ms", press(&mut s, "J"));
    println!("K at the end: {:.2} ms", press(&mut s, "K"));
    press(&mut s, "h");
    press(&mut s, "gg");
    // ThreadsChanged for 25 threads near the top, the size of a sync batch.
    let ids: Vec<String> = s.win.rows.iter().take(25).map(|r| r.id.clone()).collect();
    let mut worst: f64 = 0.0;
    let mut sum = 0.0;
    for _ in 0..20 {
        let t = Instant::now();
        s.apply_event(Event::ThreadsChanged {
            ids: ids.clone(),
            full_reload: false,
        });
        let d = ms(t);
        worst = worst.max(d);
        sum += d;
    }
    println!(
        "ThreadsChanged (25 ids, nothing changed): mean {:.2} ms, worst {:.2} ms",
        sum / 20.0,
        worst
    );
    press(&mut s, "G");
    let ids: Vec<String> = s
        .win
        .rows
        .iter()
        .rev()
        .take(25)
        .map(|r| r.id.clone())
        .collect();
    let t = Instant::now();
    s.apply_event(Event::ThreadsChanged {
        ids,
        full_reload: false,
    });
    println!("ThreadsChanged at the bottom window: {:.2} ms", ms(t));
    let t = Instant::now();
    s.apply_event(Event::ThreadsChanged {
        ids: vec![],
        full_reload: true,
    });
    println!("full_reload (with unread recount): {:.2} ms", ms(t));
}

// Compare different page sizes on disjoint parts of the synthetic fixture.
// Re-read each page immediately to separate first access from warm reads.
fn profile_destinations(db: &Store) {
    for (offset, limit) in [
        (12_000, 100),
        (19_000, 28),
        (32_000, 28),
        (39_000, 100),
        (63_000, 100),
        (70_000, 28),
        (82_000, 28),
        (89_000, 100),
    ] {
        for trial in ["first", "repeat"] {
            let t = Instant::now();
            let after = db
                .thread_cursor_at_in("INBOX", offset - 1, 100_000)
                .unwrap()
                .unwrap();
            let seek = ms(t);
            let t = Instant::now();
            let rows = db.list_threads("INBOX", limit, Some(&after)).unwrap();
            let fetch = ms(t);
            assert_eq!(rows.len(), limit as usize);
            assert_eq!(rows[0].id, format!("t{offset:05}"));
            println!(
                "{trial} offset {offset}, {limit} rows: cursor {seek:.2} ms, summaries {fetch:.2} ms"
            );
        }
    }
}
