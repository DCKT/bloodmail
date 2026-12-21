use std::process::Command;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use mail_core::actor::{Core, Event, SyncState};
use mail_core::auth::{self, ClientSecret, OAuthTokenProvider, StaticToken};
use mail_core::gmail::GmailClient;
use mail_core::store::{Store, ThreadSummary, default_db_path};
use mail_core::sync::SyncOptions;
use mail_core::{Error, Result};
use std::collections::BTreeSet;

#[derive(Parser)]
#[command(name = "rmail", about = "rune-mail command line client")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Authorize with Google in the browser and store the refresh token in the Keychain
    Login,
    /// Sync INBOX into the local database
    Sync {
        /// Window in days; only used by the first sync (and full resyncs)
        #[arg(long, default_value_t = 30)]
        days: u32,
    },
    /// List inbox threads from the local database
    Inbox {
        #[arg(long, default_value_t = 30)]
        limit: u32,
    },
    /// Show a thread with its messages
    Thread { id: String },
    /// Full-text search the local database
    Search {
        #[arg(required = true, num_args = 1..)]
        query: Vec<String>,
    },
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();
    if let Err(e) = run(Cli::parse()).await {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

async fn run(cli: Cli) -> Result<()> {
    let db = default_db_path();
    match cli.cmd {
        Cmd::Login => {
            let client = ClientSecret::load(&ClientSecret::default_path())?;
            let http = auth::http_client();
            let res = auth::login(&http, &client, |url| {
                println!("Opening the browser to authorize rune-mail...");
                let ok = Command::new("open").arg(url).status().map(|s| s.success());
                if !matches!(ok, Ok(true)) {
                    println!("Could not open the browser. Visit:\n{url}");
                }
                Ok(())
            })
            .await?;
            let gmail = GmailClient::new(Arc::new(StaticToken(res.access_token)));
            let email = gmail.get_profile().await?.email_address;
            let store = Store::open(&db)?;
            let email = match store.account()? {
                Some(owner) if owner.eq_ignore_ascii_case(&email) => owner,
                Some(_) => {
                    return Err(Error::Auth(
                        "This cache belongs to another account. Use a separate RUNE_MAIL_DB path or add the account in rune-mail.".into(),
                    ));
                }
                None if store.has_mailbox_data()? => {
                    return Err(Error::Auth(
                        "This cache contains data without an account owner.".into(),
                    ));
                }
                None => email,
            };
            if email.trim().is_empty() {
                return Err(Error::Auth(
                    "Google did not return an account address.".into(),
                ));
            }
            auth::store_refresh_token(&email, &res.refresh_token)?;
            store.set_account(&email)?;
            println!("Logged in as {email}. Refresh token saved in the Keychain.");
        }
        Cmd::Sync { days } => {
            let store = Store::open(&db)?;
            let account = store
                .account()?
                .ok_or_else(|| Error::Auth("not logged in; run `rmail login`".into()))?;
            let client = ClientSecret::load(&ClientSecret::default_path())?;
            let provider = OAuthTokenProvider::from_keyring(client, &account)?;
            let gmail = GmailClient::new(Arc::new(provider));
            let opts = SyncOptions {
                days,
                ..Default::default()
            };
            let (core, events) = Core::spawn(store, gmail, opts);
            core.sync_now();
            let mut changed = BTreeSet::new();
            let mut failure = None;
            while let Ok(ev) = events.recv() {
                match ev {
                    Event::ThreadsChanged { ids, .. } => changed.extend(ids),
                    Event::SyncState(SyncState::Syncing { phase }) => {
                        eprintln!("syncing: {phase:?}")
                    }
                    Event::SyncState(SyncState::Idle) => core.shutdown(),
                    Event::SyncState(SyncState::Offline) => {
                        failure = Some("offline (cannot reach Gmail)".to_string());
                        core.shutdown();
                    }
                    Event::SyncState(SyncState::Error(m)) => {
                        failure = Some(m);
                        core.shutdown();
                    }
                    Event::AuthRequired => eprintln!("authorization expired; run `rmail login`"),
                    Event::Undone { .. } => {}
                    Event::OpFailed { thread, reason, .. } => {
                        eprintln!(
                            "warning: an action on thread {thread} failed and was reverted ({reason})"
                        )
                    }
                    Event::DraftsChanged
                    | Event::SendQueued { .. }
                    | Event::Sent { .. }
                    | Event::SendFailed { .. }
                    | Event::NewInboxMail(_)
                    | Event::OpsPending(_) => {}
                    Event::BodyReady(_)
                    | Event::BodyFailed { .. }
                    | Event::RemoteSearchFinished { .. }
                    | Event::Stopped => {}
                }
            }
            if let Some(m) = failure {
                return Err(Error::Sync(m));
            }
            println!("sync done: {} threads changed", changed.len());
        }
        Cmd::Inbox { limit } => {
            let store = open_ro(&db)?;
            for t in store.list_threads("INBOX", limit, None)? {
                print_summary(&t);
            }
        }
        Cmd::Thread { id } => {
            let store = open_ro(&db)?;
            let t = store
                .get_thread(&id)?
                .ok_or_else(|| Error::NotFound(format!("thread {id}")))?;
            println!("# {}", t.summary.subject);
            for m in t.messages {
                println!("\n--- {} ({})", m.from, fmt_date(m.internal_date));
                if !m.to.is_empty() {
                    println!("To: {}", m.to);
                }
                if !m.cc.is_empty() {
                    println!("Cc: {}", m.cc);
                }
                match m.body {
                    Some(b) => {
                        if !b.attachment_names.is_empty() {
                            println!("Attachments: {}", b.attachment_names.join(", "));
                        }
                        println!("\n{}", b.text.as_deref().unwrap_or("(no text part)").trim());
                    }
                    None => println!("\n{} (body not synced)", m.snippet),
                }
            }
        }
        Cmd::Search { query } => {
            let store = open_ro(&db)?;
            for h in store.search(&query.join(" "), 50)? {
                print_summary(&h.thread);
                println!("      {}", h.excerpt.replace('\n', " "));
            }
        }
    }
    Ok(())
}

fn open_ro(db: &std::path::Path) -> Result<Store> {
    if !db.exists() {
        return Err(Error::NotFound(format!(
            "database {} (run `rmail login` and `rmail sync`)",
            db.display()
        )));
    }
    Store::open_readonly(db)
}

fn print_summary(t: &ThreadSummary) {
    let sender: String = t.senders.chars().take(24).collect();
    let count = if t.message_count > 1 {
        format!(" ({})", t.message_count)
    } else {
        String::new()
    };
    println!(
        "{} {}  {:<24}  {}{}  [{}]",
        if t.unread() { "*" } else { " " },
        fmt_date(t.last_date),
        sender,
        t.subject,
        count,
        t.id
    );
}

fn fmt_date(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|d| {
            d.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}
