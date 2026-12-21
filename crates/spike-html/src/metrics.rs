//! Process-wide event log and memory sampling, dumped to JSON at the end of an automated run.

use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use serde_json::{Value, json};

static START: OnceLock<Instant> = OnceLock::new();
static LOG: Mutex<Vec<Value>> = Mutex::new(Vec::new());

pub fn start() -> Instant {
    *START.get_or_init(Instant::now)
}

pub fn ms_since(t: Instant) -> f64 {
    (t.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0
}

pub fn ms_between(a: Instant, b: Instant) -> f64 {
    (b.saturating_duration_since(a).as_secs_f64() * 1000.0 * 100.0).round() / 100.0
}

pub fn log(v: Value) {
    eprintln!("[m] {v}");
    LOG.lock().unwrap().push(v);
}

pub fn events() -> Vec<Value> {
    LOG.lock().unwrap().clone()
}

pub fn dump(path: &str, extra: Value) {
    let events = LOG.lock().unwrap().clone();
    // Stamp artifacts with the binary that produced them so stale files are obvious.
    let exe = std::env::current_exe().ok();
    let mtime = exe
        .as_ref()
        .and_then(|p| std::fs::metadata(p).ok())
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let out = json!({
        "build": {"exe": exe.map(|p| p.display().to_string()), "exe_mtime_unix": mtime, "run_unix": now, "pid": std::process::id()},
        "extra": extra,
        "events": events,
    });
    std::fs::write(path, serde_json::to_string_pretty(&out).unwrap()).unwrap();
}

fn ps() -> Vec<(u32, u64, String)> {
    let out = Command::new("ps")
        .args(["-axo", "pid=,rss=,command="])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    out.lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let pid = it.next()?.parse().ok()?;
            let rss = it.next()?.parse().ok()?;
            Some((pid, rss, it.collect::<Vec<_>>().join(" ")))
        })
        .collect()
}

fn is_webkit(cmd: &str) -> bool {
    cmd.contains("com.apple.WebKit.")
}

/// Pids of every WebKit helper process present now (baseline, taken before the first webview).
pub fn webkit_pids() -> Vec<u32> {
    ps().into_iter()
        .filter(|(_, _, c)| is_webkit(c))
        .map(|(p, _, _)| p)
        .collect()
}

#[repr(C)]
#[derive(Default)]
struct RusageV2 {
    uuid: [u8; 16],
    user_time: u64,
    system_time: u64,
    pkg_idle_wkups: u64,
    interrupt_wkups: u64,
    pageins: u64,
    wired_size: u64,
    resident_size: u64,
    phys_footprint: u64,
    rest: [u64; 9],
}

unsafe extern "C" {
    fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut RusageV2) -> i32;
}

/// Physical footprint (what Activity Monitor calls Memory) in bytes. RSS keeps freed malloc pages and over-reports.
fn footprint(pid: u32) -> Option<u64> {
    let mut r = RusageV2::default();
    // SAFETY: `r` matches `rusage_info_v2` (RUSAGE_INFO_V2 = 2) and outlives the call.
    let rc = unsafe { proc_pid_rusage(pid as i32, 2, &raw mut r) };
    (rc == 0).then_some(r.phys_footprint)
}

static BASELINE: OnceLock<Vec<u32>> = OnceLock::new();

/// WebKit helper pids present before this app created any webview (the user's Safari or Mail, say).
/// Call once at startup; later calls return the first snapshot.
pub fn baseline() -> &'static [u32] {
    BASELINE.get_or_init(webkit_pids)
}

/// Physical footprint in MiB of this process, of our own WebContent processes, and of WebKit helpers
/// (GPU, Networking) that appeared after `baseline`.
pub fn memory(baseline: &[u32], own_web_pids: &[u32]) -> Value {
    let me = std::process::id();
    let mib = |b: u64| b / (1024 * 1024);
    let app = footprint(me).unwrap_or(0);
    let mut web_content = 0;
    let mut other_web = 0;
    let mut detail = vec![];
    for (p, _rss, c) in &ps() {
        if !is_webkit(c) {
            continue;
        }
        let short = c
            .split('/')
            .next_back()
            .unwrap_or("")
            .split_whitespace()
            .next()
            .unwrap_or("");
        let own = own_web_pids.contains(p);
        if !own && baseline.contains(p) {
            continue;
        }
        let fp = footprint(*p);
        if own {
            web_content += fp.unwrap_or(0);
        } else {
            other_web += fp.unwrap_or(0);
        }
        detail.push(json!({"pid": p, "footprint_mib": fp.map(mib), "readable": fp.is_some(), "name": short, "own": own}));
    }
    json!({
        "app_footprint_mib": mib(app),
        "webcontent_footprint_mib": mib(web_content),
        "other_new_webkit_footprint_mib": mib(other_web),
        "total_mib": mib(app + web_content + other_web),
        "detail": detail,
    })
}
