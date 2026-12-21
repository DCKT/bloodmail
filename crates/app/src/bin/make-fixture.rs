//! `make-fixture <path> [--threads N]`: writes a deterministic mail.db for headless runs.

#[cfg(not(any(debug_assertions, feature = "tooling")))]
fn main() {
    eprintln!("make-fixture is only built in debug or with --features tooling");
    std::process::exit(2);
}

#[cfg(any(debug_assertions, feature = "tooling"))]
fn main() {
    let mut args = std::env::args().skip(1);
    let mut path = None;
    let mut threads = 200usize;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--threads" => {
                threads = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or_else(|| usage())
            }
            _ if path.is_none() => path = Some(std::path::PathBuf::from(a)),
            _ => usage(),
        }
    }
    let path = path.unwrap_or_else(|| usage());
    if path.exists() {
        eprintln!("{} exists; refusing to overwrite", path.display());
        std::process::exit(1);
    }
    if let Err(e) = app::fixture::generate(&path, threads, app::reduce::now_ms()) {
        eprintln!("make-fixture: {e}");
        std::process::exit(1);
    }
    println!("{}: {threads} threads", path.display());
}

#[cfg(any(debug_assertions, feature = "tooling"))]
fn usage() -> ! {
    eprintln!("usage: make-fixture <path> [--threads N]");
    std::process::exit(2)
}
