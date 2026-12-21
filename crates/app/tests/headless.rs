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
fn clicking_a_row_opens_it_while_the_reader_is_open() {
    let r = Run::new(10);
    let t = r.play("click_with_reader", &["opened", "clicked", "next"]);
    assert_eq!(t[0].text("reader-subject"), "Welcome to rune-mail");
    assert_eq!(t[1].text("reader-subject"), r.subject("t00004"));
    assert_eq!(t[1].text("status-notice"), "");
    assert_eq!(t[1].pos(), "5/10");
    assert_eq!(
        t[2].text("reader-subject"),
        r.subject("t00005"),
        "J steps from the clicked row"
    );
}

#[test]
fn first_frame_dates_use_the_real_clock() {
    // Rows five hours apart: the visible ones span today, yesterday and weekdays.
    let r = Run::spaced(40, 5 * 3_600_000);
    let t = r.exec(&[], &[], &r.db);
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
    assert!(t[1].has("reader-empty"), "Esc goes back");
    assert_eq!(t[1].pos(), "3/30", "selection survives the round trip");
    assert!(t[2].has("reader-empty"));
    assert_eq!(t[3].text("reader-subject"), r.subject("t00002"));
    assert!(t[4].has("reader-empty"));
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
        assert!(title_x + title_width <= settings_x);
        assert!(settings_x + settings_width <= pane_width);
        assert!(pane_width < width);
        if width < 600.0 {
            assert!(settings_width < 40.0);
        }
    }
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
fn reply_all_types_above_the_quote() {
    let run = Run::new(4);
    let mut store = Store::open(&run.db).unwrap();
    let raw = b"From: Sender <sender@example.org>\r\nReply-To: Team <reply@example.org>\r\nTo: me@example.com, person@example.org\r\nCc: PERSON@example.org, cc@example.org\r\nMessage-ID: <test@example.org>\r\nSubject: Welcome to rune-mail\r\n\r\nquote body";
    store
        .set_body("t00000-2", &mail_core::mime::parse_raw(raw).unwrap(), raw)
        .unwrap();
    drop(store);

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
    assert!(trees[8].has("reader-empty"));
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

#[test]
fn fake_account_flow_cancels_retries_connects_signs_out_and_reconnects() {
    let run = Run::new(4);
    let account_db = run.dir.path().join("account.db");
    let trees = run.exec(
        &[
            "--scene",
            "signed-out",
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

#[test]
fn unified_inbox_merges_colliding_ids_and_can_filter_by_account() {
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
    let trees = run.exec(
        &[
            "--scene",
            "unified-accounts",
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
        assert!(tree.has("reader-empty"));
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
        assert!(tree.has("reader-empty"));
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

#[test]
fn forwarding_removes_only_the_selected_file_and_preserves_the_rest_on_restart() {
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
