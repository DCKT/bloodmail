//! Runs `rune-mail --webkit-selftest`: the real web module against real WebKit, windowless (no
//! window is shown, the app is never activated). Needs a login session for WebKit's helper
//! processes; set `RUNE_MAIL_SKIP_WEBKIT=1` where there is none.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn windowless_webkit_selftest_passes() {
    if std::env::var_os("RUNE_MAIL_SKIP_WEBKIT").is_some() {
        eprintln!("skipped: RUNE_MAIL_SKIP_WEBKIT");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_rune-mail"))
        .arg("--webkit-selftest")
        .arg("--db")
        .arg(dir.path().join("mail.db"))
        .env("TMPDIR", dir.path())
        .env("RUNE_MAIL_OFFLINE", "1")
        .env("RUNE_MAIL_KEYS", dir.path().join("no-keys.toml"))
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("run rune-mail");
    let pid = child.id();
    let out = {
        use std::io::Read;
        let mut stdout = child.stdout.take().unwrap();
        let reader = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = stdout.read_to_string(&mut s);
            s
        });
        let deadline = Instant::now() + Duration::from_secs(240);
        let status = loop {
            if let Some(s) = child.try_wait().unwrap() {
                break Some(s);
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        let text = reader.join().unwrap();
        assert!(status.is_some(), "selftest (pid {pid}) timed out:\n{text}");
        assert!(
            status.unwrap().success(),
            "selftest failed:\n{}",
            text.lines()
                .filter(|l| l.contains("FAIL") || l.contains("checks"))
                .collect::<Vec<_>>()
                .join("\n")
        );
        text
    };
    assert!(out.contains("0 failed"), "{out}");
}
