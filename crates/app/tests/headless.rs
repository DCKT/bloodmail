//! End-to-end checks through Rune's headless CLI (`--script`, `--tree`) against fixture
//! databases. Offline mode only: no core, no network, no Keychain, never the real database.

use std::path::{Path, PathBuf};
use std::process::Command;

use app::fixture;
use mail_core::store::Store;
use serde_json::Value;

const NOW: i64 = 1_750_000_000_000;

struct Tree(Value);

impl Tree {
    fn el(&self, key: &str) -> Option<&Value> {
        self.0["elements"]
            .as_array()?
            .iter()
            .find(|e| e["key"] == key)
    }
    fn has(&self, key: &str) -> bool {
        self.el(key).is_some()
    }
    fn text(&self, key: &str) -> String {
        self.el(key).unwrap_or_else(|| panic!("no element {key}"))["text"]
            .as_str()
            .unwrap_or("")
            .to_string()
    }
    fn keys_with(&self, prefix: &str) -> Vec<String> {
        self.0["elements"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["key"].as_str())
            .filter(|k| k.starts_with(prefix))
            .map(String::from)
            .collect()
    }
    /// Elements with a key prefix whose text is one of `glyphs`: the marked
    /// and visual row markers ("✓", "▶"), present only on marked or selected rows.
    fn rows_with(&self, prefix: &str, glyphs: &[&str]) -> Vec<String> {
        self.0["elements"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| {
                e["key"].as_str().is_some_and(|k| k.starts_with(prefix))
                    && e["text"].as_str().is_some_and(|t| glyphs.contains(&t))
            })
            .filter_map(|e| e["key"].as_str().map(String::from))
            .collect()
    }
    fn all_text(&self) -> String {
        self.0["elements"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }
    fn y(&self, key: &str) -> f64 {
        self.el(key).unwrap_or_else(|| panic!("no element {key}"))["rect"][1]
            .as_f64()
            .unwrap()
    }
    fn rect(&self, key: &str) -> [f64; 4] {
        let rect = &self.el(key).unwrap_or_else(|| panic!("no element {key}"))["rect"];
        std::array::from_fn(|i| rect[i].as_f64().unwrap())
    }
    fn pos(&self) -> String {
        self.text("status-pos")
    }
    fn mode(&self) -> String {
        self.text("status-mode")
    }
}

struct Run {
    dir: tempfile::TempDir,
    db: PathBuf,
}

impl Run {
    fn new(threads: usize) -> Run {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("mail.db");
        fixture::generate(&db, threads, NOW).unwrap();
        Run { dir, db }
    }

    /// Threads `step_ms` apart, newest a minute before the real now.
    fn spaced(threads: usize, step_ms: i64) -> Run {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("mail.db");
        fixture::generate_spaced(&db, threads, app::reduce::now_ms(), Some(step_ms)).unwrap();
        Run { dir, db }
    }

    fn subject(&self, id: &str) -> String {
        Store::open_readonly(&self.db)
            .unwrap()
            .get_thread(id)
            .unwrap()
            .unwrap()
            .summary
            .subject
    }

    fn play(&self, script: &str, marks: &[&str]) -> Vec<Tree> {
        self.exec(&["--script", &script_path(script)], marks, &self.db)
    }

    /// Like [`Run::play`] with a written keys.toml (e.g. a non-default preset).
    fn play_preset(&self, script: &str, marks: &[&str], toml: &str) -> Vec<Tree> {
        let keys = self.dir.path().join("preset-keys.toml");
        std::fs::write(&keys, toml).unwrap();
        self.exec_keys(&["--script", &script_path(script)], marks, &self.db, &keys)
    }

    fn exec(&self, args: &[&str], marks: &[&str], db: &Path) -> Vec<Tree> {
        self.exec_keys(args, marks, db, &self.dir.path().join("no-keys.toml"))
    }

    fn exec_keys(&self, args: &[&str], marks: &[&str], db: &Path, keys: &Path) -> Vec<Tree> {
        self.exec_with_settings(args, marks, db, keys, None)
    }

    fn exec_with_settings(
        &self,
        args: &[&str],
        marks: &[&str],
        db: &Path,
        keys: &Path,
        settings: Option<&Path>,
    ) -> Vec<Tree> {
        let out = self.dir.path().join("tree.json");
        let at = marks
            .iter()
            .map(|m| format!("mark:{m}"))
            .collect::<Vec<_>>()
            .join(",");
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rune-mail"));
        cmd.args(["--size", "1180x720"])
            .args(args)
            .arg("--tree")
            .arg(&out);
        if !marks.is_empty() {
            cmd.args(["--tree-at", &at]);
        }
        if let Some(settings) = settings {
            cmd.env("RUNE_MAIL_SETTINGS", settings);
        } else {
            cmd.env_remove("RUNE_MAIL_SETTINGS");
        }
        let res = cmd
            .env("RUNE_MAIL_DB", db)
            .env("RUNE_MAIL_OFFLINE", "1")
            .env("RUNE_MAIL_KEYS", keys)
            .output()
            .expect("run rune-mail");
        assert!(
            res.status.success(),
            "{}",
            String::from_utf8_lossy(&res.stderr)
        );
        if args.contains(&"--chrome") {
            let diagnostics = String::from_utf8_lossy(&res.stderr);
            assert!(
                diagnostics.contains(" 0 overlapping elements"),
                "{diagnostics}"
            );
        }
        if marks.is_empty() {
            return vec![read(&out)];
        }
        (0..marks.len())
            .map(|i| read(&self.dir.path().join(format!("tree.{i}.json"))))
            .collect()
    }
}

fn read(p: &Path) -> Tree {
    Tree(
        serde_json::from_slice(&std::fs::read(p).unwrap_or_else(|e| panic!("{p:?}: {e}"))).unwrap(),
    )
}

fn script_path(name: &str) -> String {
    format!("{}/scripts/{name}.json", env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn navigation_with_counts_gg_g_and_half_pages() {
    let r = Run::new(120);
    let t = r.play(
        "navigation",
        &[
            "count",
            "after12j",
            "after-gg",
            "after-G",
            "after-3k",
            "after-ctrl-d",
        ],
    );
    assert_eq!(t[0].pos(), "1/120");
    assert_eq!(t[0].text("status-pending"), "12");
    assert_eq!(t[1].pos(), "13/120");
    assert_eq!(t[1].text("status-pending"), "");
    assert_eq!(t[2].pos(), "1/120");
    assert_eq!(t[3].pos(), "120/120", "G jumps to the end");
    assert_eq!(t[4].pos(), "117/120");
    // 630 px of list / 64 px rows = 9 rows, half a page = 4.
    assert_eq!(t[5].pos(), "5/120");
    assert_eq!(t[0].mode(), "NORMAL");
    assert_eq!(t[0].text("status-sync"), "Local");
    let unread = t[0].text("status-unread");
    let n = unread.strip_suffix(" unread").unwrap_or("");
    assert!(
        !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()),
        "{unread}"
    );
}

#[test]
fn reader_scroll_keys_move_by_exact_amounts() {
    let r = Run::new(10);
    let t = r.play(
        "reader_scroll",
        &["top", "after-3j", "after-k", "bottom", "top-again"],
    );
    let key = "body-t00002-0";
    let y0 = t[0].y(key);
    assert_eq!(y0 - t[1].y(key), 144.0, "3j is three 48 pt steps");
    assert_eq!(y0 - t[2].y(key), 96.0, "k steps back one");
    let bottom = y0 - t[3].y(key);
    assert!(
        bottom > 1000.0,
        "G reached the end of a 150-line message: {bottom}"
    );
    assert_eq!(t[4].y(key), y0, "gg returns to the top");
}

#[test]
fn scroll_keys_faster_than_a_frame_all_count() {
    let r = Run::new(10);
    let t = r.play("reader_fast_scroll", &["top", "after-20j"]);
    let key = "body-t00002-0";
    assert_eq!(t[0].y(key) - t[1].y(key), 20.0 * 48.0);
}

#[test]
fn a_jump_is_not_overwritten_by_a_scroll_read_that_started_before_it() {
    let r = Run::new(10);
    let t = r.play("reader_jump_race", &["top", "bottom", "top-plus-one"]);
    let key = "body-t00002-0";
    let y0 = t[0].y(key);
    let at_bottom = y0 - t[1].y(key);
    assert!(at_bottom > 1000.0, "jGj ends at the bottom: {at_bottom}");
    assert_eq!(y0 - t[2].y(key), 48.0, "ggj is the top plus one step");
}

#[test]
fn a_scroll_key_right_after_a_thread_switch_is_not_lost() {
    let r = Run::new(10);
    let moved = r.play("reader_switch_scroll", &["scrolled"]);
    let still = r.play("reader_switch_only", &["scrolled"]);
    let key = "body-t00002-0";
    assert_eq!(moved[0].text("reader-subject"), "A long read");
    assert_eq!(still[0].y(key) - moved[0].y(key), 48.0);
}

#[test]
fn reader_back_button_returns_to_the_list_and_rows_open_by_click() {
    let r = Run::new(10);
    let t = r.play("reader-click-back", &["opened", "back", "clicked", "next"]);
    assert_eq!(t[0].text("reader-subject"), "Welcome to rune-mail");
    assert!(!t[0].has("list"));
    assert_eq!(t[0].rect("reader")[2], 1180.0);
    assert_eq!(t[1].rect("list")[2], 1180.0);
    assert!(!t[1].has("reader"));
    assert_eq!(t[1].pos(), "1/10");
    assert_eq!(t[2].text("reader-subject"), r.subject("t00004"));
    assert_eq!(t[2].pos(), "5/10");
    assert_eq!(t[3].text("reader-subject"), r.subject("t00005"));
}

#[test]
fn inbox_week_headings_space_rows_without_counting_as_threads() {
    let r = Run::spaced(40, 7 * 24 * 3_600_000);
    let t = r.play("open_back", &["opened", "back-esc"]);
    assert_eq!(t[0].text("reader-subject"), r.subject("t00002"));
    assert_eq!(t[1].pos(), "3/40");
    for i in 0..3 {
        let heading = format!("date-section-{i}");
        let thread = format!("t{i:05}");
        assert!(t[1].y(&heading) < t[1].y(&thread));
        if i > 0 {
            let previous = format!("t{:05}", i - 1);
            assert_eq!(t[1].y(&thread) - t[1].y(&previous), 64.0 + 26.0);
        }
    }
}

#[test]
fn sender_avatars_show_monograms_before_the_thread_text() {
    let r = Run::new(4);
    let trees = r.exec(&[], &[], &r.db);
    let tree = &trees[0];
    assert_eq!(tree.text("sender-monogram-t00000"), "AL");
    assert_eq!(tree.text("sender-monogram-t00001"), "NB");
    let [x, y, w, h] = tree.rect("initial-t00000");
    let [row_x, row_y, _, row_h] = tree.rect("t00000");
    assert_eq!((w, h), (30., 30.));
    assert!(x > row_x && x - row_x <= 24.);
    assert!((y + h / 2. - row_y - row_h / 2.).abs() < 1.);
}

#[test]
fn first_frame_dates_use_the_real_clock() {
    // Rows five hours apart: the visible ones span today, yesterday and weekdays.
    let r = Run::spaced(40, 5 * 3_600_000);
    let t = r.exec(&["--size", "1180x950"], &[], &r.db);
    let all = t[0].all_text();
    assert!(all.contains("Yesterday"), "{all}");
    let weekday = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]
        .iter()
        .any(|d| all.lines().any(|l| l == *d));
    assert!(weekday, "{all}");
}

#[test]
fn open_and_back_with_every_binding() {
    let r = Run::new(30);
    let t = r.play(
        "open_back",
        &["opened", "back-esc", "back-h", "enter-opens", "back-q"],
    );
    assert_eq!(t[0].text("reader-subject"), r.subject("t00002"));
    assert!(t[0].has("body-t00002-0"));
    assert!(t[1].has("list") && !t[1].has("reader"), "Esc goes back");
    assert_eq!(t[1].pos(), "3/30", "selection survives the round trip");
    assert!(t[2].has("list"));
    assert_eq!(t[3].text("reader-subject"), r.subject("t00002"));
    assert!(t[4].has("list"));
}

#[test]
fn reader_messages_expand_collapse_and_thread_navigation() {
    let r = Run::new(30);
    let t = r.play(
        "reader",
        &[
            "open-t0",
            "expanded-all",
            "collapsed",
            "toggled",
            "next-thread",
            "prev-thread",
            "scrolled",
        ],
    );
    assert_eq!(t[0].text("reader-subject"), "Welcome to rune-mail");
    assert_eq!(t[0].text("reader-count"), "3 messages");
    assert_eq!(t[0].keys_with("msg-").len(), 3);
    // Opening expands the unread last message only; the stored body is plain text.
    assert!(t[0].has("body-t00000-2"));
    assert!(!t[0].has("body-t00000-0"));
    assert!(t[0].has("snippet-t00000-0"));
    assert!(t[0].text("body-t00000-2").contains("still unread"));
    // zR: everything open; the message without a stored body is marked per offline mode.
    assert!(t[1].has("body-t00000-0") && t[1].has("body-t00000-2"));
    assert!(t[1].has("body-failed-t00000-1"));
    assert!(t[1].text("body-failed-t00000-1").contains("Not downloaded"));
    // zM: back to the cursor message only.
    assert!(!t[2].has("body-t00000-0"));
    assert!(t[2].has("body-t00000-2"));
    // `{` then `za` expands the previous message.
    assert!(t[3].has("snippet-t00000-1") || t[3].has("body-failed-t00000-1"));
    assert!(t[3].has("body-failed-t00000-1"));
    // J / K
    assert_eq!(t[4].text("reader-subject"), "HTML only newsletter");
    assert_eq!(t[4].pos(), "2/30");
    assert_eq!(t[5].text("reader-subject"), "Welcome to rune-mail");
    assert_eq!(t[5].pos(), "1/30");
    // HTML-only mail shows its text part, never markup.
    let html = r.play("reader", &["next-thread"]);
    let all = html[0].all_text();
    assert!(all.contains("Plain text rendering of the newsletter."));
    assert!(!all.contains("RAWMARKUP") && !all.contains("<script"));
    assert_eq!(t[6].text("reader-subject"), "Welcome to rune-mail");
}

#[test]
fn help_overlay_lists_bindings_and_closes() {
    let r = Run::new(10);
    let t = r.play(
        "help",
        &[
            "help-open",
            "j-swallowed",
            "help-esc",
            "help-toggled",
            "help-q",
        ],
    );
    assert!(t[0].has("help"));
    assert!(t[0].text("help-title").contains("(vim)"));
    let all = t[0].all_text();
    for want in ["move down", "gg", "open thread", "trash", "next thread"] {
        assert!(all.contains(want), "help lacks {want:?}");
    }
    assert!(!all.contains("compose (later)"));
    assert!(all.contains("Composer"), "help lacks composer bindings");
    assert!(t[1].has("help"));
    assert_eq!(
        t[1].pos(),
        "1/10",
        "keys do not reach the list under the overlay"
    );
    assert!(!t[2].has("help"), "Esc dismisses the overlay");
    assert!(!t[3].has("help"), "? toggles");
    assert!(!t[4].has("help"));
}

#[test]
fn command_line_switches_keymaps_and_reports_errors() {
    let r = Run::new(10);
    let t = r.play(
        "keymap_switch",
        &[
            "cmd-open",
            "bad-command",
            "cmd-esc",
            "switched",
            "gmail-open",
            "gmail-help",
        ],
    );
    assert_eq!(t[0].mode(), "COMMAND");
    assert!(t[0].has("cmdline"));
    assert!(t[1].text("status-notice").contains("unknown command"));
    assert_eq!(t[1].mode(), "NORMAL");
    assert_eq!(t[2].mode(), "NORMAL");
    assert!(!t[2].has("cmdline"));
    assert_eq!(t[3].mode(), "NORMAL");
    assert_eq!(t[3].text("status-notice"), "keymap: gmail");
    assert!(!t[3].has("cmdline"));
    assert!(t[4].has("reader-subject"), "gmail `o` opens the thread");
    assert!(t[5].text("help-title").contains("(gmail)"));
}

#[test]
fn threads_changed_re_read_keeps_the_selection() {
    let r = Run::new(30);
    let t = r.play("threads_changed", &["before", "after-event", "opened"]);
    assert_eq!(t[0].pos(), "4/30");
    let unread_before: u32 = t[0]
        .text("status-unread")
        .split(' ')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(t[1].pos(), "5/31", "new mail on top, same thread selected");
    let unread_after: u32 = t[1]
        .text("status-unread")
        .split(' ')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(unread_after, unread_before + 1);
    assert_eq!(t[2].text("reader-subject"), r.subject("t00003"));
}

#[test]
fn a_pending_sequence_times_out() {
    let r = Run::new(10);
    let t = r.play("timeout", &["pending", "expired"]);
    assert_eq!(t[0].text("status-pending"), "g");
    assert_eq!(t[1].text("status-pending"), "");
}

#[test]
fn offline_actions_say_so_and_the_rest_is_still_later() {
    let r = Run::new(10);
    let t = r.play("m2", &["archive", "moved"]);
    assert_eq!(t[0].text("status-notice"), "actions unavailable offline");
    assert_eq!(t[1].pos(), "6/10");
    assert_eq!(t[1].text("status-notice"), "");
}

#[test]
fn visual_mode_highlights_the_range_and_esc_cancels() {
    let r = Run::new(12);
    let t = r.play("visual", &["visual", "range", "refused", "normal"]);
    assert_eq!(t[0].mode(), "VISUAL");
    // the anchor row carries the range marker
    assert_eq!(t[0].rows_with("rowmark-", &["▶"]), ["rowmark-t00000"]);
    // V then 2j: anchor, head and the row between
    assert_eq!(
        t[1].rows_with("rowmark-", &["▶"]),
        ["rowmark-t00000", "rowmark-t00001", "rowmark-t00002"]
    );
    // offline: the action is refused, the selection survives
    assert_eq!(t[2].text("status-notice"), "actions unavailable offline");
    assert_eq!(t[2].rows_with("rowmark-", &["▶"]).len(), 3);
    assert_eq!(t[3].mode(), "NORMAL");
    assert!(t[3].rows_with("rowmark-", &["▶"]).is_empty());
    assert_eq!(t[3].pos(), "3/12");
}

#[test]
fn the_gmail_marked_set_marks_rows_with_x() {
    let r = Run::new(12);
    let t = r.play_preset(
        "marks",
        &["two-marked", "refused", "unmarked"],
        "preset = \"gmail\"\n",
    );
    assert_eq!(
        t[0].rows_with("rowmark-", &["✓"]),
        ["rowmark-t00000", "rowmark-t00001"]
    );
    // offline: nothing applies and the marks stay for the next try
    assert_eq!(t[1].text("status-notice"), "actions unavailable offline");
    assert_eq!(t[1].rows_with("rowmark-", &["✓"]).len(), 2);
    // x toggles the head's mark off
    assert_eq!(t[2].rows_with("rowmark-", &["✓"]), ["rowmark-t00000"]);
}

#[test]
fn the_label_picker_filters_and_enter_is_refused_offline() {
    let r = Run::new(10);
    let t = r.play(
        "picker",
        &[
            "open",
            "filtered",
            "refused",
            "open-again",
            "no-match",
            "notice",
        ],
    );
    assert!(t[0].has("picker"));
    assert!(t[0].has("label-filter"));
    assert_eq!(t[0].text("picker-title"), "Add label · 1 thread");
    // typing filters: "wor" leaves exactly Work, highlighted first
    assert_eq!(t[1].text("pick-row-0"), "Work");
    assert_eq!(t[1].keys_with("pick-row-").len(), 1);
    // Enter would apply; offline it is refused and the picker closes
    assert_eq!(t[2].text("status-notice"), "actions unavailable offline");
    assert!(!t[2].has("picker"));
    // no match: the picker says so, Enter leaves a notice
    assert!(t[3].has("picker"));
    assert!(t[4].has("pick-none"));
    assert_eq!(t[4].text("pick-none"), "no label matches");
    assert_eq!(t[5].text("status-notice"), "no label matches");
    assert!(!t[5].has("picker"));
}

#[test]
fn signed_out_state_and_empty_mailbox() {
    let r = Run::new(5);
    let missing = r.dir.path().join("absent.db");
    let t = r.exec(&["--scene", "signed-out"], &[], &missing);
    assert!(t[0].has("account-sign-in"));
    assert!(!t[0].has("list"));
    let t = r.exec(&["--scene", "signed-out"], &[], &r.db);
    assert!(!t[0].all_text().contains("Welcome to rune-mail"));
    let t = r.exec(&[], &[], &r.db);
    assert!(!t[0].has("list-empty"));
    let all = t[0].all_text();
    for subject in [
        "Welcome to rune-mail",
        "HTML only newsletter",
        "A long read",
    ] {
        assert!(all.contains(subject), "{subject} missing");
    }
}

#[test]
fn native_window_controls_have_room_in_the_app_headers() {
    let run = Run::new(4);
    // Rune's headless overlay uses macOS button metrics and a 4-point clearance zone.
    let controls_end =
        f64::from(16.0 + 2.0 * rune::Chrome::TRAFFIC_PITCH + rune::Chrome::TRAFFIC_LIGHT);
    for (size, width) in [("1180x720", 1180.0), ("520x480", 520.0)] {
        let trees = run.exec(&["--size", size, "--chrome"], &[], &run.db);
        let tree = &trees[0];
        let [_, y, pane_width, height] = tree.rect("mailbox-header");
        assert_eq!((y, height), (0.0, 56.0));
        let [title_x, _, title_width, _] = tree.rect("mailbox-title");
        let [settings_x, _, settings_width, _] = tree.rect("customize");
        assert!(title_x >= controls_end + 4.0);
        let [bookmark_x, _, bookmark_width, _] = tree.rect("saved-searches");
        let [clock_x, _, clock_width, _] = tree.rect("snooze-button");
        assert!(title_x + title_width <= clock_x);
        assert!(clock_x + clock_width <= bookmark_x);
        assert!(bookmark_x + bookmark_width <= settings_x);
        assert!(settings_x + settings_width <= pane_width);
        assert_eq!(pane_width, width);
        if width < 600.0 {
            assert!(settings_width < 40.0);
        }
    }
    let reader = run.exec(
        &[
            "--size",
            "520x480",
            "--chrome",
            "--script",
            &script_path("open_back"),
        ],
        &["opened"],
        &run.db,
    );
    assert!(reader[0].rect("reader-back")[0] >= controls_end + 4.0);
    let search = run.play("search-vim", &["local"]);
    assert!(search[0].rect("search-title")[0] >= controls_end + 4.0);
    let drafts = run.play("drafts", &["drafts"]);
    assert!(drafts[0].rect("drafts-title")[0] >= controls_end + 4.0);
    let signed_out = run.exec(&["--scene", "signed-out", "--chrome"], &[], &run.db);
    assert_eq!(signed_out[0].rect("account-window-drag")[1], 0.0);
    assert!(signed_out[0].y("account-panel") >= 56.0);
    for (script, mark, dialog) in [
        ("appearance", "mark:preview", "appearance"),
        ("help", "mark:help-open", "help"),
        ("save-search", "mark:name", "saved-dialog"),
        ("snooze", "mark:picker", "snooze-dialog"),
    ] {
        let trees = run.exec(
            &[
                "--size",
                "520x440",
                "--chrome",
                "--script",
                &script_path(script),
                "--at",
                mark,
            ],
            &[],
            &run.db,
        );
        let [_, y, _, height] = trees[0].rect(dialog);
        assert!(y >= 56.0 && y + height <= 440.0);
    }
}

#[test]
fn offline_composer_persists_all_fields_and_drafts_reopens_after_restart() {
    let run = Run::new(4);
    let trees = run.play("compose", &["open", "refused", "normal"]);
    assert!(trees[0].has("composer"));
    assert_eq!(trees[0].mode(), "INSERT");
    assert_eq!(
        trees[1].text("status-notice"),
        "sending unavailable offline"
    );
    assert_eq!(trees[2].mode(), "NORMAL");
    let db = Store::open_readonly(&run.db).unwrap();
    let drafts = db.list_drafts().unwrap();
    assert_eq!(drafts.len(), 1);
    let draft = &drafts[0];
    assert_eq!(draft.to[0].address, "one@example.org");
    assert_eq!(draft.cc[0].address, "two@example.org");
    assert_eq!(draft.bcc[0].address, "three@example.org");
    assert_eq!(draft.subject, "Subject A");
    assert_eq!(draft.body, "Hello\nWorld");
    assert!(db.list_outbox().unwrap().is_empty());

    let trees = run.play("drafts", &["drafts", "reopened"]);
    assert!(trees[0].has("drafts"));
    assert!(trees[0].all_text().contains("Subject A"));
    assert!(trees[1].has("composer"));
    assert_eq!(trees[1].mode(), "INSERT");
}

#[test]
fn held_send_requires_confirmation_and_recovery_preserves_the_snapshot() {
    use mail_core::{Attachment, Draft, FormatRange, SendId, TextStyle};
    let run = Run::new(4);
    let send = SendId(42);
    let draft = Draft {
        to: vec!["recipient@example.invalid".into()],
        cc: vec!["copy@example.invalid".into()],
        bcc: vec!["private@example.invalid".into()],
        body: "Test message".into(),
        formatting: vec![FormatRange {
            start: 0,
            end: 4,
            style: TextStyle::Bold,
        }],
        attachments: vec![Attachment::new("test.bin", vec![0, 1, 255]).unwrap()],
        ..Draft::new()
    };
    // Seed a settled, uncertain send without dispatching a network request.
    let content = serde_json::to_string(&draft).unwrap().replace('\'', "''");
    let result = Command::new("/usr/bin/sqlite3")
        .args(["-init", "/dev/null", "-batch"])
        .arg(&run.db)
        .arg(format!(
            "INSERT INTO drafts(id,content,updated_at,state,send_id,send_at,failure,attempt)
             VALUES('{}','{content}',{NOW},'send','{}',{NOW},'Delivery uncertain','send')",
            draft.id, send.0
        ))
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );

    let trees = run.play("held-send", &["held", "confirm", "cancelled"]);
    assert!(!trees[0].has("composer"));
    assert!(
        trees[0]
            .text("draft-recovery-warning")
            .contains(&send.message_id())
    );
    assert!(trees[1].has("draft-confirm"));
    assert!(!trees[2].has("draft-confirm"));
    let db = Store::open_readonly(&run.db).unwrap();
    assert_eq!(db.list_outbox().unwrap(), [(send, NOW, draft.clone())]);
    assert!(db.list_drafts().unwrap().is_empty());

    let trees = run.play("resolve-draft", &["held", "resolved"]);
    assert!(trees[0].has("draft-recover"));
    assert!(trees[1].has("draft-open"));
    assert!(db.list_outbox().unwrap().is_empty());
    assert_eq!(db.list_drafts().unwrap(), std::slice::from_ref(&draft));
    let trees = run.play("drafts", &["drafts", "reopened"]);
    assert!(trees[1].has("composer"));
    assert_eq!(db.list_drafts().unwrap(), [draft]);
}

fn reply_fixture() -> Run {
    let run = Run::new(4);
    let mut store = Store::open(&run.db).unwrap();
    let raw = b"From: Sender <sender@example.org>\r\nReply-To: Team <reply@example.org>\r\nTo: me@example.com, person@example.org\r\nCc: PERSON@example.org, cc@example.org\r\nMessage-ID: <test@example.org>\r\nSubject: Welcome to rune-mail\r\n\r\nquote body";
    store
        .set_body("t00000-2", &mail_core::mime::parse_raw(raw).unwrap(), raw)
        .unwrap();
    drop(store);

    run
}

#[test]
fn reply_all_types_above_the_quote() {
    let run = reply_fixture();
    let trees = run.play("compose-reply", &["prefilled", "written"]);
    assert!(trees[0].has("composer"));
    assert_eq!(trees[0].mode(), "INSERT");
    let store = Store::open_readonly(&run.db).unwrap();
    let drafts = store.list_drafts().unwrap();
    let draft = &drafts[0];
    assert!(draft.body.starts_with("Reply text\n\n"));
    assert!(draft.body.contains("> quote body"));
    assert_eq!(draft.in_reply_to.as_deref(), Some("test@example.org"));
    assert_eq!(draft.to[0].address, "reply@example.org");
    assert_eq!(draft.to[1].address, "person@example.org");
    assert_eq!(draft.cc[0].address, "cc@example.org");
}

#[test]
fn gmail_escape_closes_and_flushes_a_partially_addressed_draft() {
    let run = Run::new(4);
    let trees = run.play_preset("compose-close", &["closed"], "preset = \"gmail\"\n");
    assert!(!trees[0].has("composer"));
    let store = Store::open_readonly(&run.db).unwrap();
    let drafts = store.list_drafts().unwrap();
    assert_eq!(drafts[0].body, "Fast edit");
    assert_eq!(drafts[0].to[0].address, "partial");
}

#[test]
fn vim_search_prompt_cancels_and_results_return_to_the_original_reader() {
    let run = Run::new(4);
    let trees = run.play(
        "search-vim",
        &[
            "prompt",
            "cancelled",
            "local",
            "opened",
            "returned",
            "restored",
        ],
    );
    assert!(trees[0].has("search-input"));
    assert_eq!(trees[0].mode(), "INSERT");
    assert!(
        trees[1]
            .el("search-input")
            .is_none_or(|input| input["exiting"] == true)
    );
    assert_eq!(trees[1].mode(), "NORMAL");
    assert!(trees[1].all_text().contains("Welcome to rune-mail"));
    assert_eq!(trees[2].text("search-title"), "Local search");
    assert_eq!(trees[2].text("search-query"), r#"subject:"sent item""#);
    assert_eq!(trees[2].pos(), "1/1");
    assert!(trees[3].all_text().contains("Sent item"));
    assert!(trees[3].has("reader-head"));
    assert_eq!(trees[4].pos(), "1/1");
    assert!(!trees[5].has("search-title"));
    assert!(trees[5].all_text().contains("Welcome to rune-mail"));
    assert!(trees[5].has("reader-head"));
}

#[test]
fn gmail_search_shows_empty_and_reopens_a_non_inbox_hit_offline() {
    let run = Run::new(4);
    let trees = run.play_preset(
        "search-gmail",
        &["empty", "local", "opened", "returned"],
        "preset = \"gmail\"\n",
    );
    assert_eq!(trees[0].text("list-state"), "No local results");
    assert_eq!(trees[1].text("search-query"), "sent item");
    assert_eq!(trees[1].text("search-title"), "Local search");
    assert!(trees[2].has("reader-head"));
    assert!(trees[2].all_text().contains("Sent item"));
    assert_eq!(trees[3].pos(), "1/1");
    assert_eq!(trees[3].text("search-query"), "sent item");
}

#[test]
fn remote_search_marks_only_gmail_hits_and_opens_them_in_the_reader() {
    let run = Run::new(4);
    let trees = run.play("search-remote", &["merged", "opened", "returned"]);
    assert_eq!(trees[0].pos(), "1/2");
    assert_eq!(trees[0].text("remote-s00000"), "Gmail");
    assert!(!trees[0].has("remote-t00000"));
    assert!(trees[1].has("reader-head"));
    assert!(trees[1].all_text().contains("Sent item"));
    assert_eq!(trees[2].pos(), "2/2");
    assert_eq!(trees[2].text("search-query"), "welcome");
}

#[test]
fn vim_mailbox_commands_open_sent_empty_labels_and_all_mail() {
    let run = Run::new(4);
    let trees = run.play("mailbox-vim", &["sent", "empty", "all"]);
    assert_eq!(trees[0].text("status-mailbox"), "Sent");
    assert_eq!(trees[0].pos(), "1/1");
    assert_eq!(trees[1].text("status-mailbox"), "Receipts");
    assert_eq!(trees[1].pos(), "");
    assert_eq!(trees[1].text("status-unread"), "0 unread");
    assert_eq!(trees[2].text("status-mailbox"), "All Mail");
    assert_eq!(trees[2].pos(), "1/5");
}

#[test]
fn gmail_palette_opens_trash_and_label_picker_cancels_to_the_same_scope() {
    let run = Run::new(4);
    let trees = run.play_preset(
        "mailbox-gmail",
        &[
            "palette",
            "trash",
            "labels",
            "cancelled",
            "inbox",
            "clicked",
        ],
        "preset = \"gmail\"\n",
    );
    assert!(trees[0].has("palette-input"));
    assert_eq!(trees[0].text("status-mailbox"), "Sent");
    assert_eq!(trees[1].text("status-mailbox"), "Trash");
    assert!(trees[2].has("palette-input"));
    assert_eq!(trees[3].text("status-mailbox"), "Trash");
    assert_eq!(trees[3].mode(), "NORMAL");
    assert_eq!(trees[4].text("status-mailbox"), "Inbox");
    assert!(trees[5].has("reader-head"));
}

#[test]
fn session_palette_switches_preserve_reader_and_gmail_colon_with_remapped_help() {
    let run = Run::new(4);
    let trees = run.play_preset(
        "keyboard-presets",
        &[
            "visual",
            "gmail-list",
            "gmail-expanded",
            "gmail-collapsed",
            "help-top",
            "help-end",
            "help-closed",
            "vim-reader",
            "gmail-returned",
        ],
        "[gmail.normal.reader]\n'?'='none'\nH='help'\n",
    );
    assert_eq!(trees[0].mode(), "VISUAL");
    assert_eq!(trees[1].mode(), "NORMAL");
    assert_eq!(trees[1].pos(), "2/4");
    assert!(trees[2].has("body-t00000-0"));
    assert!(!trees[3].has("body-t00000-0"));
    assert!(!trees[3].has("cmdline"));
    assert_eq!(trees[4].text("help-title"), "Keyboard shortcuts (gmail)");
    assert!(trees[4].all_text().contains("Composer Insert"));
    assert!(trees[4].all_text().contains("Reader link hints"));
    assert!(trees[5].y("help-persistence") < trees[4].y("help-persistence"));
    assert!(trees[5].text("help-switch-back").contains("Switch to Vim"));
    assert!(!trees[6].has("help"));
    assert_eq!(
        trees[7].text("reader-subject"),
        trees[3].text("reader-subject")
    );
    assert_eq!(trees[8].pos(), "1/4");
    assert!(trees[8].has("list"));
}

#[test]
fn remapped_insert_help_and_palette_cancellation_preserve_composer_focus() {
    let run = Run::new(4);
    let trees = run.play_preset(
        "keyboard-composer-help",
        &["help", "palette", "restored"],
        "preset = \"gmail\"\n[insert.composer]\n'<F2>'='help'\n",
    );
    assert!(trees[0].has("help"));
    assert!(trees[1].has("palette-input"));
    assert!(!trees[2].has("help"));
    assert_eq!(trees[2].mode(), "INSERT");
    assert_eq!(trees[2].text("compose-subject"), "Fixture draft test");
    assert_eq!(trees[2].pos(), "1/4");
}

// Account scripts use wall-clock pacing so the background cache operations can finish
// before the next input or snapshot.
#[test]
fn fake_account_flow_cancels_retries_connects_signs_out_and_reconnects() {
    let run = Run::new(4);
    let account_db = run.dir.path().join("account.db");
    let trees = run.exec(
        &[
            "--scene",
            "signed-out",
            "--realtime",
            "--script",
            &script_path("account-lifecycle"),
        ],
        &[
            "first",
            "waiting",
            "cancelled",
            "failed",
            "connected",
            "confirm",
            "kept",
            "signed-out",
            "reconnected",
        ],
        &account_db,
    );
    assert!(trees[0].has("account-sign-in"));
    assert!(trees[1].has("account-cancel"));
    assert!(!trees[1].has("list"));
    assert!(trees[2].has("account-sign-in"));
    assert!(!trees[2].has("account-error"));
    assert!(trees[3].has("account-error"));
    assert!(trees[4].has("list"));
    assert!(trees[5].all_text().contains("pending work stay"));
    assert!(trees[5].has("account-sign-out"));
    assert!(trees[6].has("list"));
    assert!(trees[7].has("account-sign-in"));
    assert!(!trees[7].has("list"));
    assert!(trees[8].has("list"));
    assert!(!trees[8].has("account-panel"));
}

#[test]
fn switching_mailboxes_does_not_reuse_plain_reader_bodies_for_matching_ids() {
    use mail_core::mime::ParsedMessage;
    use sha2::{Digest, Sha256};

    let run = Run::new(12);
    let primary = "primary@example.invalid";
    let secondary = "secondary@example.invalid";
    let accounts = run.dir.path().join("mail.db.accounts");
    let digest: String = Sha256::digest(secondary)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let other_db = accounts.join(format!("{digest}.db"));
    fixture::generate(&other_db, 12, NOW).unwrap();
    for (db, owner, body) in [
        (&run.db, primary, "Primary mailbox body"),
        (&other_db, secondary, "Secondary mailbox body"),
    ] {
        let mut store = Store::open(db).unwrap();
        store.set_account(owner).unwrap();
        store
            .set_body(
                "t00000-2",
                &ParsedMessage {
                    text: Some(body.into()),
                    html: None,
                    attachment_names: vec![],
                },
                b"",
            )
            .unwrap();
    }

    let trees = run.exec(
        &[
            "--scene",
            "accounts",
            "--realtime",
            "--script",
            &script_path("account-switch"),
        ],
        &["primary", "secondary"],
        &run.db,
    );
    assert_eq!(trees[0].text("status-account"), primary);
    assert_eq!(trees[0].text("body-t00000-2"), "Primary mailbox body");
    assert_eq!(trees[1].text("status-account"), secondary);
    assert_eq!(trees[1].text("body-t00000-2"), "Secondary mailbox body");
    assert_eq!(
        std::fs::read_to_string(accounts.join("active")).unwrap(),
        secondary
    );
}

fn unified_fixture() -> (Run, &'static str, &'static str) {
    use mail_core::mime::ParsedMessage;
    use sha2::{Digest, Sha256};

    let run = Run::new(4);
    let primary = "me@alpha.invalid";
    let secondary = "me@beta.invalid";
    let accounts = run.dir.path().join("mail.db.accounts");
    let digest: String = Sha256::digest(secondary)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let other_db = accounts.join(format!("{digest}.db"));
    fixture::generate(&other_db, 4, NOW).unwrap();
    for (db, owner, body) in [
        (&run.db, primary, "sharedfixture primary body"),
        (&other_db, secondary, "sharedfixture secondary body"),
    ] {
        let mut store = Store::open(db).unwrap();
        store.set_account(owner).unwrap();
        store
            .set_body(
                "t00000-2",
                &ParsedMessage {
                    text: Some(body.into()),
                    html: None,
                    attachment_names: vec![],
                },
                b"",
            )
            .unwrap();
    }
    (run, primary, secondary)
}

#[test]
fn unified_inbox_merges_colliding_ids_and_can_filter_by_account() {
    let (run, primary, secondary) = unified_fixture();
    let trees = run.exec(
        &[
            "--scene",
            "unified-accounts",
            "--realtime",
            "--script",
            &script_path("unified-accounts"),
        ],
        &[
            "merged",
            "secondary",
            "primary",
            "search",
            "filtered",
            "restored",
        ],
        &run.db,
    );
    let alpha = format!("owner-{primary}|t00000");
    let beta = format!("owner-{secondary}|t00000");
    assert_eq!(trees[0].text("status-account"), "All accounts");
    assert_eq!(trees[0].text(&alpha), primary);
    assert_eq!(trees[0].text(&beta), secondary);
    for owner in [primary, secondary] {
        let [x, y, width, _] = trees[0].rect(&format!("owner-{owner}|t00000"));
        let [dx, dy, dw, dh] = trees[0].rect(&format!("date-{owner}|t00000"));
        assert!(y >= dy + dh);
        assert!((x + width - dx - dw).abs() < 1.0);
    }
    assert_eq!(trees[1].text("reader-account"), secondary);
    assert_eq!(
        trees[1].text(&format!("body-{secondary}|t00000-2")),
        "sharedfixture secondary body"
    );
    assert_eq!(trees[2].text("reader-account"), primary);
    assert_eq!(
        trees[2].text(&format!("body-{primary}|t00000-2")),
        "sharedfixture primary body"
    );
    assert!(trees[3].has(&alpha) && trees[3].has(&beta));
    assert_eq!(trees[4].text("status-account"), primary);
    assert!(!trees[4].has(&beta));
    assert_eq!(trees[5].text("status-account"), "All accounts");
    assert!(trees[5].has(&alpha) && trees[5].has(&beta));
}

#[test]
fn settings_apply_both_themes_and_page_using_the_rendered_row_height() {
    let run = Run::new(40);
    let keys = run.dir.path().join("no-keys.toml");
    let settings = run.dir.path().join("settings.toml");
    let mut screenshots = Vec::new();
    for (density, theme, height, page_pos) in [
        ("comfortable", "light", 64.0, "5/40"),
        ("compact", "dark", 50.0, "7/40"),
    ] {
        std::fs::write(
            &settings,
            format!("density = '{density}'\ntheme = '{theme}'"),
        )
        .unwrap();
        let trees = run.exec_with_settings(
            &["--script", &script_path("settings-density")],
            &["start", "paged", "reader", "last"],
            &run.db,
            &keys,
            Some(&settings),
        );
        assert_eq!(trees[0].y("t00001") - trees[0].y("t00000"), height);
        assert_eq!(trees[1].pos(), page_pos);
        assert!(trees[2].has("reader-subject"));
        assert_eq!(trees[3].pos(), "40/40");
        assert!(!trees[3].has("settings-error"));
        std::fs::write(&settings, format!("theme = '{theme}'")).unwrap();
        let snap = run.dir.path().join(format!("{theme}.png"));
        run.exec_with_settings(
            &["--snap", snap.to_str().unwrap()],
            &[],
            &run.db,
            &keys,
            Some(&settings),
        );
        screenshots.push(std::fs::read(snap).unwrap());
    }
    assert_ne!(screenshots[0], screenshots[1]);
}

#[test]
fn invalid_settings_report_safe_errors_and_keep_valid_fields() {
    let run = Run::new(4);
    let settings = run.dir.path().join("settings.toml");
    std::fs::write(
        &settings,
        "send_undo_seconds = 'fixture private data'\ndensity = 'compact'",
    )
    .unwrap();
    let trees = run.exec_with_settings(
        &[],
        &[],
        &run.db,
        &run.dir.path().join("no-keys.toml"),
        Some(&settings),
    );
    assert!(
        trees[0]
            .text("settings-error")
            .contains("send_undo_seconds")
    );
    assert!(!trees[0].all_text().contains("fixture private data"));
    assert_eq!(trees[0].y("t00001") - trees[0].y("t00000"), 50.0);
}

#[test]
fn appearance_previews_cancels_saves_and_resets_without_acting_on_mail() {
    let run = Run::new(40);
    let path = run.dir.path().join("settings.toml");
    let keys = run.dir.path().join("no-keys.toml");
    std::fs::write(&path, "cache_days=55 # keep\n").unwrap();
    let trees = run.exec_with_settings(
        &["--script", &script_path("appearance")],
        &["preview", "cancel", "saved", "reset", "restored"],
        &run.db,
        &keys,
        Some(&path),
    );
    for (tree, (open, compact)) in trees.iter().zip([
        (true, true),
        (false, false),
        (false, true),
        (true, false),
        (false, true),
    ]) {
        assert_eq!(tree.has("appearance"), open);
        assert_eq!(tree.pos(), "1/40");
        assert!(tree.has("list"));
        assert_eq!(tree.has("initial-t00000"), !compact);
        assert_eq!(
            tree.y("t00001") - tree.y("t00000"),
            if compact { 50. } else { 64. }
        );
    }
    let file = std::fs::read_to_string(path).unwrap();
    assert!(file.contains("cache_days=55 # keep"));
    let saved = app::settings::Settings::parse(&file).settings;
    assert_eq!(saved.theme, app::settings::Theme::Light);
    assert_eq!(saved.accent, app::settings::Accent::Jade);
    assert_eq!(saved.density, app::settings::Density::Compact);
    assert!(!saved.initials);
}

#[test]
fn mail_settings_cancel_save_and_reset_without_opening_mail() {
    let run = Run::new(40);
    let path = run.dir.path().join("settings.toml");
    std::fs::write(
        &path,
        "theme='dark' # keep\nnotifications=false\nsend_undo_seconds=17 # delay\ncache_days=45\n",
    )
    .unwrap();
    let trees = run.exec_with_settings(
        &["--script", &script_path("settings-mail")],
        &["edited", "cancelled", "saved", "defaults"],
        &run.db,
        &run.dir.path().join("no-keys.toml"),
        Some(&path),
    );
    for tree in &trees {
        assert!(tree.has("list"));
        assert_eq!(tree.pos(), "1/40");
    }
    assert!(trees[0].all_text().contains("Default email app"));
    assert!(!trees[0].has("make-default"));
    assert!(trees[0].all_text().contains("18 sec"));
    assert!(trees[1].all_text().contains("17 sec"));
    assert!(trees[1].all_text().contains("45 days"));
    assert!(!trees[2].has("appearance"));
    assert!(trees[3].all_text().contains("10 sec"));
    assert!(trees[3].all_text().contains("30 days"));
    let file = std::fs::read_to_string(path).unwrap();
    assert!(file.contains("theme='dark' # keep"));
    assert!(file.contains("# delay"));
    let saved = app::settings::Settings::parse(&file).settings;
    assert!(saved.notifications);
    assert_eq!(saved.send_undo_seconds, 25);
    assert_eq!(saved.cache_days, 120);
}

#[test]
fn attachment_picker_pages_and_returns_to_the_same_reader() {
    let run = Run::new(4);
    let mut raw =
        String::from("MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=test\r\n\r\n");
    for i in 0..9 {
        raw.push_str(&format!(
            "--test\r\nContent-Type: application/octet-stream\r\n\
             Content-Disposition: attachment; filename=file{i}.bin\r\n\r\n{i}\r\n"
        ));
    }
    raw.push_str("--test--\r\n");
    let parsed = mail_core::mime::parse_raw(raw.as_bytes()).unwrap();
    Store::open(&run.db)
        .unwrap()
        .set_body("t00000-2", &parsed, raw.as_bytes())
        .unwrap();
    let trees = run.play_preset(
        "attachments",
        &["picker", "last", "reader", "keyboard"],
        "preset='gmail'",
    );
    for tree in &trees {
        assert_eq!(tree.text("reader-subject"), run.subject("t00000"));
        assert!(tree.has("attachments"));
    }
    assert!(trees[0].has("attachment-7"));
    assert!(!trees[0].has("attachment-8"));
    assert!(trees[1].has("attachment-8"));
    assert!(!trees[2].has("attachment-dialog"));
    assert!(trees[3].has("attachment-0"));
}

fn forward_fixture() -> Run {
    let run = Run::new(4);
    let raw = b"MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=test\r\n\r\n\
        --test\r\nContent-Type: text/plain\r\n\r\nForward this\r\n\
        --test\r\nContent-Type: application/octet-stream\r\n\
        Content-Disposition: attachment; filename=report.bin\r\n\r\none\r\n\
        --test\r\nContent-Type: application/octet-stream\r\n\
        Content-Disposition: attachment; filename=report.bin\r\n\r\ntwo\r\n--test--\r\n";
    Store::open(&run.db)
        .unwrap()
        .set_body("t00000-2", &mail_core::mime::parse_raw(raw).unwrap(), raw)
        .unwrap();
    run
}

#[test]
fn forwarding_removes_only_the_selected_file_and_preserves_the_rest_on_restart() {
    let run = forward_fixture();
    let trees = run.play("compose-files", &["forward", "removed"]);
    assert!(
        trees[0].has("compose-attach"),
        "{}",
        trees[0].text("status-notice")
    );
    assert_eq!(trees[0].text("compose-file-1"), "report.bin");
    assert!(!trees[1].has("compose-file-1"));
    let drafts = Store::open_readonly(&run.db)
        .unwrap()
        .list_drafts()
        .unwrap();
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].attachments.len(), 1);
    assert_eq!(drafts[0].attachments[0].bytes(), b"two");
    assert!(drafts[0].body.contains("Forward this"));
    let trees = run.play("drafts", &["drafts", "reopened"]);
    assert_eq!(trees[1].text("compose-file-0"), "report.bin");
    assert!(!trees[1].has("compose-file-1"));
}

#[test]
fn spacing_preview_cancel_restores_the_deep_inbox_viewport() {
    let run = Run::new(500);
    let path = run.dir.path().join("settings.toml");
    for (density, original, preview) in [("comfortable", 64., 50.), ("compact", 50., 64.)] {
        std::fs::write(&path, format!("density='{density}'\n")).unwrap();
        let trees = run.exec_with_settings(
            &["--script", &script_path("spacing-preview")],
            &["base", "preview", "cancel", "pointer", "applied"],
            &run.db,
            &run.dir.path().join("no-keys.toml"),
            Some(&path),
        );
        for (tree, height) in trees
            .iter()
            .zip([original, preview, original, original, preview])
        {
            assert_eq!(tree.pos(), "351/500");
            let [_, top, _, viewport] = tree.rect("list-viewport");
            let [_, y, _, h] = tree.rect("t00350");
            assert_eq!(h, height);
            assert!(y >= top && y + h <= top + viewport, "{density} row at {y}");
        }
        for i in [2, 3] {
            assert!(!trees[i].has("appearance"));
            assert_eq!(trees[i].y("t00350"), trees[0].y("t00350"));
        }
        assert!(!trees[4].has("appearance"));
    }
}

#[test]
fn saved_searches_survive_restart_and_rerun_against_new_mail() {
    let run = Run::new(4);
    let query = r#"subject:"Fresh arrival" is:unread"#;
    let trees = run.play("save-search", &["empty", "name", "saved", "cancelled"]);
    assert_eq!(trees[0].text("list-state"), "No local results");
    assert_eq!(trees[1].text("saved-name"), "New arrivals");
    for tree in &trees[2..] {
        assert!(!tree.has("saved-dialog"));
        assert_eq!(tree.text("search-query"), query);
    }

    fixture::add_new_mail(&run.db, NOW + 1000).unwrap();
    let trees = run.play_preset(
        "run-saved-search",
        &[
            "origin", "list", "results", "back", "confirm", "kept", "deleted",
        ],
        "preset='gmail'",
    );
    assert_eq!(trees[0].text("reader-subject"), run.subject("t00000"));
    assert!(!trees[0].has("search-query"));
    assert!(trees[1].all_text().contains("New arrivals"));
    assert!(!trees[1].all_text().contains("Cancelled"));
    assert_eq!(trees[2].text("search-query"), query);
    assert_eq!(trees[2].pos(), "1/1");
    assert!(trees[2].all_text().contains("Fresh arrival"));
    assert_eq!(
        trees[3].text("reader-subject"),
        trees[0].text("reader-subject")
    );
    assert_eq!(trees[3].pos(), trees[0].pos());
    assert!(trees[4].has("saved-confirm"));
    assert!(trees[5].has("saved-run-0"));
    assert!(!trees[6].has("saved-run-0"));
    let trees = run.play("list-saved-searches", &["list", "closed"]);
    assert!(trees[0].has("saved-dialog"));
    assert!(!trees[0].has("saved-run-0"));
    assert!(!trees[1].has("saved-dialog"));
    assert_eq!(trees[1].pos(), "1/5");
}

#[test]
fn saved_searches_stay_scoped_when_the_active_account_changes() {
    let (run, primary, secondary) = unified_fixture();
    let trees = run.exec(
        &[
            "--scene",
            "unified-accounts",
            "--realtime",
            "--script",
            &script_path("saved-search-accounts"),
        ],
        &["single", "all", "results"],
        &run.db,
    );
    assert_eq!(trees[0].text("status-account"), secondary);
    assert!(trees[0].has("saved-dialog"));
    assert!(!trees[0].all_text().contains("Across both"));
    assert!(!trees[0].has("saved-run-0"));
    assert_eq!(trees[1].text("status-account"), "All accounts");
    assert!(trees[1].all_text().contains("Across both"));
    assert_eq!(trees[2].text("search-query"), "sharedfixture");
    for owner in [primary, secondary] {
        assert!(trees[2].has(&format!("owner-{owner}|t00000")));
    }
}

#[test]
fn saved_searches_page_and_reselect_after_keyboard_delete() {
    let run = Run::new(4);
    let trees = run.exec(
        &[
            "--size",
            "520x360",
            "--chrome",
            "--script",
            &script_path("saved-search-pages"),
        ],
        &["duplicate", "last", "confirm", "previous"],
        &run.db,
    );
    assert!(trees[0].has("saved-error"));
    assert!(trees[1].has("saved-run-2"));
    assert!(!trees[1].has("saved-run-0"));
    assert!(trees[2].has("saved-confirm"));
    assert!(trees[2].all_text().lines().any(|text| text == "C"));
    assert!(!trees[3].has("saved-run-2"));
    assert!(trees[3].has("saved-run-1"));
    assert_eq!(trees[3].text("search-query"), "is:unread");
}

impl Run {
    fn with_signatures(&self, script: &str, marks: &[&str]) -> Vec<Tree> {
        self.exec_with_settings(
            &["--script", &script_path(script)],
            marks,
            &self.db,
            &self.dir.path().join("no-keys.toml"),
            Some(&self.dir.path().join("settings.toml")),
        )
    }
}

#[test]
fn signature_settings_save_cancel_and_clear_only_the_current_mailbox() {
    let run = Run::new(4);
    let path = run.dir.path().join("settings.toml");
    std::fs::write(
        &path,
        "cache_days=55 # keep\n[signatures]\n\"other@example.org\" = 'Other signoff'\n",
    )
    .unwrap();
    let trees = run.with_signatures("signature", &["editing", "cleared", "new"]);
    let signature = "Kind regards,\nSam";
    assert_eq!(trees[0].text("signature-input"), signature);
    assert_eq!(trees[1].text("signature-input"), "");
    assert_eq!(
        trees[2].text("compose-body"),
        format!("\n\n-- \n{signature}")
    );
    let trees = run.with_signatures("signature-clear", &["loaded", "new"]);
    assert_eq!(trees[0].text("signature-input"), signature);
    assert_eq!(trees[1].text("compose-body"), "");
    let contents = std::fs::read_to_string(&path).unwrap();
    assert!(contents.contains("# keep"));
    assert!(contents.contains("Other signoff"));
    assert!(!contents.contains("Kind regards"));
}

#[test]
fn signature_is_editable_body_text_and_never_reapplied_to_reopened_drafts() {
    let run = Run::new(4);
    let path = run.dir.path().join("settings.toml");
    std::fs::write(
        &path,
        "[signatures]\n\"me@example.com\" = 'First signoff'\n",
    )
    .unwrap();
    let trees = run.with_signatures("compose", &["normal"]);
    let expected = "Hello\nWorld\n\n-- \nFirst signoff";
    assert_eq!(trees[0].text("compose-body"), expected);
    std::fs::write(&path, "[signatures]\n\"me@example.com\" = 'New signoff'\n").unwrap();
    let trees = run.with_signatures("drafts", &["reopened"]);
    assert_eq!(trees[0].text("compose-body"), expected);
}

#[test]
fn signature_settings_require_a_single_mailbox_and_follow_account_switches() {
    let (run, primary, secondary) = unified_fixture();
    let path = run.dir.path().join("settings.toml");
    std::fs::write(
        &path,
        format!(
            "[signatures]\n\"{primary}\" = 'First signoff'\n\"{secondary}\" = 'Second signoff'\n"
        ),
    )
    .unwrap();
    let trees = run.exec_with_settings(
        &[
            "--scene",
            "unified-accounts",
            "--realtime",
            "--script",
            &script_path("signature-sender"),
        ],
        &["unified", "secondary"],
        &run.db,
        &run.dir.path().join("no-keys.toml"),
        Some(&path),
    );
    assert_eq!(trees[0].text("status-account"), "All accounts");
    assert!(!trees[0].has("signature-input"));
    assert!(!trees[0].all_text().contains("signoff"));
    assert!(trees[0].has("signature-unavailable"));
    assert_eq!(trees[1].text("signature-owner"), secondary);
    assert_eq!(trees[1].text("signature-input"), "Second signoff");
    assert!(!trees[1].all_text().contains("First signoff"));
}

#[test]
fn signature_precedes_reply_quotes_and_attachment_forwards() {
    for (run, script, mark, prefix, quote) in [
        (
            reply_fixture(),
            "compose-reply",
            "written",
            "Reply text",
            "> quote body",
        ),
        (
            forward_fixture(),
            "compose-files",
            "removed",
            "",
            "Forward this",
        ),
    ] {
        std::fs::write(
            run.dir.path().join("settings.toml"),
            "[signatures]\n\"me@example.com\" = 'Sam'\n",
        )
        .unwrap();
        let trees = run.with_signatures(script, &[mark]);
        let body = trees[0].text("compose-body");
        assert!(body.starts_with(&format!("{prefix}\n\n-- \nSam\n\n")));
        assert!(body.contains(quote));
        assert_eq!(body.matches("Sam").count(), 1);
    }
}

fn body_fixture(body: &str) -> Run {
    let run = Run::new(4);
    let mut draft = mail_core::Draft::new();
    draft.to.push("test@example.invalid".into());
    draft.subject = "Navigation".into();
    draft.body = body.into();
    let writer = mail_core::actor::LocalDraftWriter::spawn(Store::open(&run.db).unwrap(), |_| {});
    writer.save_draft(draft);
    writer.shutdown();
    run
}

#[test]
fn body_motions_resume_typing_at_the_target_and_persist_the_edits() {
    let body = "alpha beta\n  indented\nthird\nfourth";
    let run = body_fixture(body);
    let trees = run.play("body-motions", &["word", "end", "edited", "closed"]);
    assert_eq!(trees[0].mode(), "NORMAL");
    assert!(trees[0].has("compose-position"));
    assert_eq!(trees[0].text("compose-body"), body);
    assert_eq!(
        trees[1].text("compose-body"),
        "alpha New beta\n  indented\nthird\nfourth"
    );
    let expected = "alpha New beta\n  *indented\nthird!\nfourth?";
    assert_eq!(trees[2].mode(), "INSERT");
    assert_eq!(trees[2].text("compose-body"), expected);
    assert!(!trees[3].has("composer"));
    let store = Store::open_readonly(&run.db).unwrap();
    let drafts = store.list_drafts().unwrap();
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].body, expected);
    assert_eq!(drafts[0].to[0].address, "test@example.invalid");
    assert_eq!(drafts[0].subject, "Navigation");
    assert!(store.list_outbox().unwrap().is_empty());
}

#[test]
fn body_motions_keep_grapheme_columns_across_short_lines() {
    let body = "abcde\nx\n👩‍💻e\u{301}🇧🇪zb";
    let run = body_fixture(body);
    let trees = run.play("body-columns", &["target", "edited"]);
    assert_eq!(trees[0].mode(), "NORMAL");
    assert_eq!(trees[0].text("compose-body"), body);
    assert_eq!(trees[1].text("compose-body"), "abcde\nx\n👩‍💻e\u{301}🇧🇪zXb");
}

#[test]
fn body_motions_are_literal_in_insert_and_gmail_keeps_escape_to_close() {
    for gmail in [false, true] {
        let run = body_fixture("Start ");
        let trees = run.play_preset(
            "body-literal",
            &["typed", "escaped"],
            if gmail {
                "preset='gmail'"
            } else {
                "preset='vim'"
            },
        );
        assert_eq!(trees[0].mode(), "INSERT");
        assert_eq!(trees[0].text("compose-body"), "Start hjkl0$^wbeGgaiIA");
        assert_eq!(trees[1].has("composer"), !gmail);
    }
}

#[test]
fn body_motions_respect_unbound_and_remapped_keys() {
    let run = body_fixture("abc");
    let trees = run.play_preset(
        "body-remap",
        &["edited"],
        "preset='vim'\n[normal.composer]\nl='none'\nq='body_right'\n",
    );
    assert_eq!(trees[0].text("compose-body"), "aXbc");
}

#[test]
fn body_motions_scroll_long_messages_in_normal_mode() {
    let body = (1..=140)
        .map(|i| format!("Line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let run = body_fixture(&body);
    let trees = run.play("body-long", &["top", "middle", "bottom", "first", "edited"]);
    for tree in &trees[..4] {
        assert_eq!(tree.mode(), "NORMAL");
        assert_eq!(tree.text("compose-body"), body);
    }
    let top = trees[0].y("compose-body");
    let middle = trees[1].y("compose-body");
    assert!(top - middle > 300.);
    assert!(middle - trees[2].y("compose-body") > 300.);
    assert!((top - trees[3].y("compose-body")).abs() < 2.);
    assert_eq!(trees[4].text("compose-body"), format!("X{body}"));
}

#[test]
fn body_motions_leave_addresses_alone_and_resume_after_help() {
    let run = body_fixture("one two");
    let trees = run.play(
        "body-fields",
        &["address", "insert", "word", "help", "edited"],
    );
    assert_eq!(trees[0].mode(), "NORMAL");
    assert!(!trees[0].has("compose-position"));
    assert_eq!(trees[1].mode(), "INSERT");
    assert_eq!(trees[2].text("compose-position"), "1:3");
    assert!(trees[3].has("help"));
    assert_eq!(trees[4].text("compose-to"), "test@example.invalid");
    assert_eq!(trees[4].text("compose-body"), "one! two");
}

#[test]
fn snooze_from_reader_persists_across_presets_without_changing_gmail() {
    let run = Run::new(120);
    let unread = Store::open_readonly(&run.db)
        .unwrap()
        .unread_thread_count("INBOX")
        .unwrap();
    let trees = run.play(
        "snooze",
        &[
            "before",
            "picker",
            "cancelled",
            "reader",
            "after",
            "last",
            "first",
        ],
    );
    assert_eq!(trees[0].pos(), "1/120");
    assert!(trees[1].has("snooze-dialog"));
    assert!(!trees[2].has("snooze-dialog"));
    assert_eq!(trees[2].pos(), "1/120");
    assert_eq!(trees[3].text("reader-subject"), run.subject("t00000"));
    assert_eq!(trees[4].pos(), "1/119");
    assert!(!trees[4].has("t00000"));
    assert!(!trees[4].all_text().contains(&run.subject("t00000")));
    assert_eq!(
        trees[4].text("status-unread"),
        format!("{} unread", unread - 1)
    );
    assert_eq!(trees[5].pos(), "119/119");
    assert!(trees[5].has("t00119"));
    assert_eq!(trees[6].pos(), "1/119");
    let store = Store::open_readonly(&run.db).unwrap();
    assert_eq!(store.count_threads("INBOX").unwrap(), 120);
    assert_eq!(store.unread_thread_count("INBOX").unwrap(), unread);
    assert_eq!(store.pending_count().unwrap(), 0);
    drop(store);
    let trees = run.play_preset(
        "snooze-manage",
        &[
            "restart", "all", "search", "deferred", "reader", "restored", "inbox",
        ],
        "preset='gmail'",
    );
    assert_eq!(trees[0].pos(), "1/119");
    assert!(!trees[0].has("t00000"));
    assert!(trees[1].has("t00000"));
    assert!(trees[2].has("t00000"));
    assert_eq!(trees[3].text("mailbox-title"), "Snoozed");
    assert_eq!(trees[3].pos(), "1/1");
    assert!(!trees[3].text("snooze-until-t00000").is_empty());
    assert_eq!(trees[4].text("reader-subject"), run.subject("t00000"));
    assert!(!trees[5].has("snooze-until-t00000"));
    assert_eq!(trees[6].pos(), "1/120");
    assert!(trees[6].has("t00000"));
    assert_eq!(trees[6].text("status-unread"), format!("{unread} unread"));
    let trees = run.play("snooze-expiry", &["inbox", "deferred"]);
    assert_eq!(trees[0].pos(), "1/120");
    assert!(!trees[1].has("t00000"));
}

#[test]
fn snooze_last_thread_can_be_reached_from_an_empty_inbox() {
    let run = Run::new(1);
    let trees = run.play("snooze-all", &["empty", "deferred", "back"]);
    assert!(!trees[0].has("t00000"));
    assert!(trees[0].has("snooze-button"));
    assert_eq!(trees[1].text("mailbox-title"), "Snoozed");
    assert!(trees[1].has("t00000"));
    assert_eq!(trees[2].text("mailbox-title"), "Inbox");
    assert!(trees[2].has("t00000"));
}

#[test]
fn snooze_in_all_accounts_hides_only_the_selected_mailbox_copy() {
    let (run, primary, secondary) = unified_fixture();
    let trees = run.exec(
        &[
            "--scene",
            "unified-accounts",
            "--realtime",
            "--script",
            &script_path("snooze-accounts"),
        ],
        &["both", "hidden", "deferred", "back"],
        &run.db,
    );
    let a = format!("owner-{primary}|t00000");
    let b = format!("owner-{secondary}|t00000");
    assert!(trees[0].has(&a) && trees[0].has(&b));
    assert!(trees[1].has(&a) && !trees[1].has(&b));
    assert_eq!(trees[1].pos(), "1/7");
    assert!(!trees[2].has(&a) && trees[2].has(&b));
    assert_eq!(trees[2].pos(), "1/1");
    assert!(trees[3].has(&a) && trees[3].has(&b));
    assert_eq!(trees[3].pos(), "1/8");
}

#[test]
fn snooze_expiry_respects_current_inbox_membership_after_restart() {
    let run = Run::new(4);
    let mut store = Store::open(&run.db).unwrap();
    let now = app::reduce::now_ms();
    let file = run.dir.path().join("mail.db.snoozes.json");
    let records = serde_json::json!({
        "owner":"me@example.com",
        "threads":{"t00000":now-1, "t00001":now+3_600_000, "t00002":now-1, "t00003":now+3_600_000}
    });
    std::fs::write(&file, records.to_string()).unwrap();
    for message in store.get_thread("t00002").unwrap().unwrap().messages {
        store
            .apply_label_change(&message.id, &[], &["INBOX".to_owned()])
            .unwrap();
    }
    store.delete_thread("t00003").unwrap();
    assert_eq!(store.count_threads("INBOX").unwrap(), 2);
    drop(store);
    let trees = run.play("snooze-expiry", &["inbox", "deferred", "back"]);
    for tree in [&trees[0], &trees[2]] {
        assert_eq!(tree.pos(), "1/1");
        assert!(tree.has("t00000"));
        assert!(!tree.has("t00001"));
        assert!(!tree.has("t00002"));
        assert!(!tree.has("t00003"));
    }
    assert_eq!(trees[1].pos(), "1/1");
    assert!(trees[1].has("t00001"));
    let store = Store::open_readonly(&run.db).unwrap();
    assert_eq!(store.count_threads("INBOX").unwrap(), 2);
    assert_eq!(store.pending_count().unwrap(), 0);
}

#[test]
fn snooze_refuses_corrupt_records_without_hiding_mail() {
    let run = Run::new(4);
    let file = run.dir.path().join("mail.db.snoozes.json");
    let corrupt = "{private fixture";
    std::fs::write(&file, corrupt).unwrap();
    let trees = run.play("snooze-error", &["after"]);
    assert_eq!(trees[0].pos(), "1/4");
    assert!(trees[0].has("t00000"));
    assert!(!trees[0].all_text().contains(corrupt));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), corrupt);
}

#[test]
fn snooze_palette_follows_the_thread_owner_after_account_switch() {
    let (run, _, secondary) = unified_fixture();
    let trees = run.exec(
        &[
            "--scene",
            "unified-accounts",
            "--realtime",
            "--script",
            &script_path("snooze-switch"),
        ],
        &["dialog", "hidden", "single", "deferred", "restored"],
        &run.db,
    );
    assert!(trees[0].has("snooze-dialog"));
    assert_eq!(trees[1].pos(), "1/7");
    assert_eq!(trees[2].text("status-account"), secondary);
    assert_eq!(trees[2].pos(), "1/3");
    assert!(!trees[2].has("t00000"));
    assert_eq!(trees[3].pos(), "1/1");
    assert!(trees[3].has("t00000"));
    assert_eq!(trees[4].pos(), "1/4");
    assert!(trees[4].has("t00000"));
}

fn only_draft(run: &Run) -> mail_core::Draft {
    let store = Store::open_readonly(&run.db).unwrap();
    let mut drafts = store.list_drafts().unwrap();
    assert_eq!(drafts.len(), 1);
    assert!(store.list_outbox().unwrap().is_empty());
    drafts.pop().unwrap()
}

#[test]
fn rich_selection_persists_without_typing_and_clears_after_restart() {
    use mail_core::{FormatRange, TextStyle};
    let body = "Café 👩‍💻 & <mail>";
    let run = body_fixture(body);
    let trees = run.play("rich-selection", &["styled", "normal", "closed"]);
    assert_eq!(trees[0].mode(), "INSERT");
    assert_eq!(trees[0].text("compose-body"), body);
    assert_eq!(trees[1].mode(), "NORMAL");
    assert!(!trees[2].has("composer"));
    let draft = only_draft(&run);
    assert_eq!(draft.body, body);
    assert_eq!(draft.formatting.len(), 3);
    for style in [TextStyle::Bold, TextStyle::Italic, TextStyle::Underline] {
        assert!(draft.formatting.contains(&FormatRange {
            start: 0,
            end: body.len(),
            style
        }));
    }
    let trees = run.play_preset(
        "rich-clear",
        &["loaded", "cleared", "closed"],
        "preset='gmail'",
    );
    assert_eq!(trees[0].text("compose-body"), body);
    assert_eq!(trees[1].mode(), "INSERT");
    assert!(!trees[2].has("composer"));
    let plain = only_draft(&run);
    assert_eq!(plain.body, body);
    assert!(plain.formatting.is_empty());
    assert!(
        !plain
            .mime(&"me@example.com".into())
            .unwrap()
            .contains("text/html")
    );
}

#[test]
fn rich_typing_survives_vim_insertion_and_keyboard_clear() {
    use mail_core::{FormatRange, TextStyle};
    let run = body_fixture("Start ");
    let trees = run.play_preset("rich-type", &["done", "closed"], "preset='gmail'");
    assert_eq!(trees[0].text("compose-body"), "Start bold and slanted");
    assert!(!trees[1].has("composer"));
    let saved = only_draft(&run);
    assert_eq!(
        saved.formatting,
        [
            FormatRange {
                start: 6,
                end: 10,
                style: TextStyle::Bold
            },
            FormatRange {
                start: 15,
                end: 22,
                style: TextStyle::Italic
            },
        ]
    );
    let trees = run.play("rich-vim", &["insert", "edited"]);
    assert_eq!(trees[0].mode(), "INSERT");
    assert_eq!(trees[1].text("compose-body"), "Start Xbold and slanted");
    let edited = only_draft(&run);
    assert!(
        edited
            .formatting
            .iter()
            .any(|r| r.style == TextStyle::Bold && r.start <= 7 && r.end == 11)
    );
    assert!(edited.formatting.contains(&FormatRange {
        start: 16,
        end: 23,
        style: TextStyle::Italic
    }));
    let trees = run.play("rich-clear-key", &["cleared"]);
    assert_eq!(trees[0].text("compose-body"), edited.body);
    assert!(only_draft(&run).formatting.is_empty());
}

#[test]
fn rich_undo_after_autosave_removes_the_persisted_style() {
    let run = body_fixture("Keep the words");
    let trees = run.play("rich-undo", &["bold", "saved", "undo"]);
    let fill = |i: usize| &trees[i].el("compose-bold").unwrap()["fill"];
    assert_eq!(fill(0), fill(1));
    assert_ne!(fill(1), fill(2));
    for tree in &trees {
        assert_eq!(tree.text("compose-body"), "Keep the words");
    }
    let draft = only_draft(&run);
    assert_eq!(draft.body, "Keep the words");
    assert!(draft.formatting.is_empty());
}

#[test]
fn rich_redo_after_autosave_restores_the_persisted_style() {
    let run = body_fixture("Keep the words");
    let trees = run.play("rich-redo", &["bold", "undo", "redo"]);
    let fill = |i: usize| &trees[i].el("compose-bold").unwrap()["fill"];
    assert_ne!(fill(0), fill(1));
    assert_eq!(fill(0), fill(2));
    let draft = only_draft(&run);
    assert_eq!(draft.body, "Keep the words");
    assert_eq!(
        draft.formatting,
        [mail_core::FormatRange {
            start: 0,
            end: draft.body.len(),
            style: mail_core::TextStyle::Bold
        }]
    );
}
