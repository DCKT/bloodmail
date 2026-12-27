use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use mail_core::actor::{Core, CoreHandle};
use mail_core::auth::{self, ClientSecret, OAuthTokenProvider, StaticToken};
use mail_core::gmail::GmailClient;
use mail_core::store::Store;
use rune::AppHandle;
use tokio::sync::oneshot;
use tracing::instrument::WithSubscriber;

use crate::account_catalog::{self, Catalog, Mailbox};
use crate::reduce::Effect;
use crate::state::{MailboxView, Pane, State, Sync};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Unmanaged,
    Checking,
    SignedOut,
    Connected,
    Expired,
    Authorizing,
    Finishing,
    Switching,
    ConfirmSignOut,
    SigningOut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    Configuration,
    Browser,
    Authorization,
    Profile,
    DifferentAccount,
    AlreadyAdded,
    UnownedCache,
    Cache,
    Credentials,
    Stop,
}

impl Problem {
    pub fn message(self) -> &'static str {
        match self {
            Self::Configuration => {
                "Add a Google Desktop app OAuth client configuration, then retry."
            }
            Self::Browser => "Could not open the browser. Try signing in again.",
            Self::Authorization => "Google authorization did not complete. Try signing in again.",
            Self::Profile => "Could not verify the Gmail account. Try signing in again.",
            Self::DifferentAccount => {
                "Use the same Google account as this mailbox. Cached mail and credentials were kept."
            }
            Self::AlreadyAdded => {
                "This Gmail account is already on this Mac. Choose it in Accounts to switch or reconnect."
            }
            Self::UnownedCache => {
                "This cache contains mail or drafts without an account owner. It was kept and was not connected."
            }
            Self::Cache => {
                "Could not open the local mailbox. Close any other copy of rune-mail and retry."
            }
            Self::Credentials => {
                "Could not access the local credential. Check Keychain access and retry."
            }
            Self::Stop => "The mail service is still stopping. Try again in a moment.",
        }
    }
}

type Result<T> = std::result::Result<T, Problem>;
type Authorization<'a> = Pin<Box<dyn Future<Output = Result<Verified>> + Send + 'a>>;

struct Verified {
    client: ClientSecret,
    email: String,
    refresh: String,
}

trait Backend: Send + std::marker::Sync {
    fn configuration(&self) -> Result<ClientSecret>;
    fn authorize(&self, client: ClientSecret) -> Authorization<'_>;
    fn load(&self, email: &str) -> Result<Option<String>>;
    fn save(&self, email: &str, refresh: &str) -> Result<()>;
    fn remove(&self, email: &str) -> Result<()>;
    fn gmail(&self, _: ClientSecret, _: String) -> Option<GmailClient> {
        None
    }
}

struct Native;

impl Backend for Native {
    fn configuration(&self) -> Result<ClientSecret> {
        ClientSecret::load(&ClientSecret::default_path()).map_err(|_| Problem::Configuration)
    }

    fn authorize(&self, client: ClientSecret) -> Authorization<'_> {
        Box::pin(async move {
            let http = auth::http_client();
            let mut browser_failed = false;
            let response = auth::login(&http, &client, |url| {
                let opened = std::process::Command::new("/usr/bin/open")
                    .arg(url)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .is_ok_and(|status| status.success());
                if !opened {
                    browser_failed = true;
                    return Err(mail_core::Error::Auth("browser launch failed".into()));
                }
                Ok(())
            })
            .await
            .map_err(|_| {
                if browser_failed {
                    Problem::Browser
                } else {
                    Problem::Authorization
                }
            })?;
            let email = GmailClient::new(Arc::new(StaticToken(response.access_token)))
                .get_profile()
                .await
                .map_err(|_| Problem::Profile)?
                .email_address;
            if email.trim().is_empty() {
                return Err(Problem::Profile);
            }
            Ok(Verified {
                client,
                email,
                refresh: response.refresh_token,
            })
        })
    }

    fn load(&self, email: &str) -> Result<Option<String>> {
        match auth::load_refresh_token(email) {
            Ok(token) => Ok(Some(token)),
            Err(mail_core::Error::NoToken) => Ok(None),
            Err(_) => Err(Problem::Credentials),
        }
    }

    fn save(&self, email: &str, refresh: &str) -> Result<()> {
        auth::store_refresh_token(email, refresh).map_err(|_| Problem::Credentials)
    }

    fn remove(&self, email: &str) -> Result<()> {
        auth::remove_refresh_token(email).map_err(|_| Problem::Credentials)
    }

    fn gmail(&self, client: ClientSecret, refresh: String) -> Option<GmailClient> {
        Some(GmailClient::new(Arc::new(OAuthTokenProvider::new(
            client, refresh,
        ))))
    }
}

#[derive(Default)]
pub struct Account {
    pub phase: Phase,
    pub problem: Option<Problem>,
    pub sign_out_failed: bool,
    pub(crate) pending_mailto: Option<mail_core::Draft>,
    visible: bool,
    expired: bool,
    owner: Option<String>,
    catalog: Option<Catalog>,
    pub(crate) mailboxes: Vec<Mailbox>,
    adding: bool,
    generation: u64,
    pub(crate) core_epoch: u64,
    cancel: Option<oneshot::Sender<()>>,
    handle: Option<AppHandle<State>>,
    backend: Option<Arc<dyn Backend>>,
}

impl Account {
    pub fn hides_mail(&self) -> bool {
        self.phase != Phase::Unmanaged && !self.visible
    }

    pub fn blocks_mail(&self) -> bool {
        self.hides_mail()
            || matches!(
                self.phase,
                Phase::Authorizing
                    | Phase::Finishing
                    | Phase::Switching
                    | Phase::ConfirmSignOut
                    | Phase::SigningOut
            )
    }

    pub fn owner(&self) -> Option<&str> {
        self.owner.as_deref()
    }

    pub(crate) fn can_choose(&self) -> bool {
        self.catalog.is_some()
            && matches!(
                self.phase,
                Phase::SignedOut | Phase::Connected | Phase::Expired
            )
    }

    pub(crate) fn authorization_expired(&self) -> bool {
        self.expired
    }

    pub fn allows_editing(&self, core: Option<&CoreHandle>) -> bool {
        self.phase == Phase::Unmanaged
            || (!self.blocks_mail() && core.is_some_and(|core| !core.is_stopped()))
    }

    fn advance(&mut self, phase: Phase) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.phase = phase;
        self.problem = None;
        self.generation
    }

    fn signed_out_phase(&self) -> Phase {
        if self.visible {
            Phase::Expired
        } else {
            Phase::SignedOut
        }
    }
}

struct Connected {
    path: PathBuf,
    writer: Store,
    reader: Store,
    client: ClientSecret,
    refresh: String,
    owner: String,
}

fn existing(path: &Path, expected: &str, backend: &dyn Backend) -> Result<Option<Connected>> {
    let writer = Store::open(path).map_err(|_| Problem::Cache)?;
    let owner = writer.account().map_err(|_| Problem::Cache)?;
    let owner = owner
        .filter(|owner| owner == expected && !owner.trim().is_empty())
        .ok_or(Problem::DifferentAccount)?;
    let client = backend.configuration()?;
    let Some(refresh) = backend.load(&owner)? else {
        return Ok(None);
    };
    if refresh.trim().is_empty() {
        return Err(Problem::Credentials);
    }
    let reader = Store::open_readonly(path).map_err(|_| Problem::Cache)?;
    Ok(Some(Connected {
        path: path.into(),
        writer,
        reader,
        client,
        refresh,
        owner,
    }))
}

fn finish(path: &Path, backend: &dyn Backend, verified: Verified) -> Result<Connected> {
    if verified.email.trim().is_empty() {
        return Err(Problem::Profile);
    }
    if verified.refresh.trim().is_empty() {
        return Err(Problem::Authorization);
    }
    let writer = Store::open(path).map_err(|_| Problem::Cache)?;
    let owner = writer.account().map_err(|_| Problem::Cache)?;
    if owner
        .as_ref()
        .is_some_and(|owner| !owner.eq_ignore_ascii_case(&verified.email))
    {
        return Err(Problem::DifferentAccount);
    }
    let first = owner.is_none();
    let email = owner.unwrap_or(verified.email);
    let reader = Store::open_readonly(path).map_err(|_| Problem::Cache)?;
    if first {
        if writer.has_mailbox_data().map_err(|_| Problem::Cache)? {
            return Err(Problem::UnownedCache);
        }
        let previous = backend.load(&email)?;
        backend.save(&email, &verified.refresh)?;
        if writer.set_account(&email).is_err() {
            match previous {
                Some(token) => backend.save(&email, &token)?,
                None => backend.remove(&email)?,
            }
            return Err(Problem::Cache);
        }
    } else {
        backend.save(&email, &verified.refresh)?;
    }
    Ok(Connected {
        path: path.into(),
        writer,
        reader,
        client: verified.client,
        refresh: verified.refresh,
        owner: email,
    })
}

fn connect(
    path: PathBuf,
    catalog: Option<&Catalog>,
    owner: Option<&str>,
    adding: bool,
    old_core: Option<CoreHandle>,
    backend: &dyn Backend,
    verified: Verified,
) -> Result<(Connected, Vec<Mailbox>)> {
    let _lock = catalog
        .map(Catalog::lock)
        .transpose()
        .map_err(|_| Problem::Cache)?;
    let mailboxes = catalog
        .map(Catalog::mailboxes)
        .transpose()
        .map_err(|_| Problem::Cache)?
        .unwrap_or_default();
    if adding && account_catalog::find(&mailboxes, &verified.email).is_some() {
        return Err(Problem::AlreadyAdded);
    }
    if !adding && owner.is_some_and(|owner| !owner.eq_ignore_ascii_case(&verified.email)) {
        return Err(Problem::DifferentAccount);
    }
    let path = match catalog {
        Some(catalog) if adding => {
            if mailboxes.is_empty()
                && !catalog.primary().try_exists().map_err(|_| Problem::Cache)?
            {
                catalog.primary().to_owned()
            } else {
                catalog.additional(&verified.email)
            }
        }
        Some(catalog) if !mailboxes.iter().any(|entry| entry.path == path) => {
            account_catalog::find(&mailboxes, &verified.email)
                .map_or_else(|| catalog.primary().to_owned(), |entry| entry.path.clone())
        }
        _ => path,
    };
    // Reconnect may need to replace a stopped/expired writer for the same database.
    let connected = if adding {
        let connected = finish(&path, backend, verified)?;
        stop_core(old_core)?;
        connected
    } else {
        stop_core(old_core)?;
        finish(&path, backend, verified)?
    };
    let mailboxes = if let Some(catalog) = catalog {
        let mailboxes = catalog.mailboxes().map_err(|_| Problem::Cache)?;
        catalog
            .select(&connected.owner)
            .map_err(|_| Problem::Cache)?;
        mailboxes
    } else {
        vec![]
    };
    Ok((connected, mailboxes))
}

impl State {
    pub(crate) fn init_account(&mut self, path: PathBuf, handle: AppHandle<State>) {
        self.account.handle = Some(handle);
        self.account.backend = Some(Arc::new(Native));
        self.account.catalog = Some(Catalog::new(path));
        self.load_accounts();
    }

    fn load_accounts(&mut self) {
        let Some(catalog) = self.account.catalog.clone() else {
            return;
        };
        self.account.advance(Phase::Checking);
        self.account_task(
            "startup",
            move |backend| {
                let mailboxes = catalog.mailboxes().map_err(|_| Problem::Cache)?;
                let selected = catalog.selected(&mailboxes).map_err(|_| Problem::Cache);
                let mut preferred = match &selected {
                    Ok(Some(entry)) => existing(&entry.path, &entry.owner, backend),
                    Ok(None) => backend.configuration().map(|_| None),
                    Err(problem) => Err(*problem),
                };
                let selected = selected.ok().flatten();
                let mut others = open_additional(
                    &mailboxes,
                    selected.as_ref().map(|entry| entry.owner.as_str()),
                    backend,
                );
                if !matches!(preferred, Ok(Some(_))) && !others.is_empty() {
                    preferred = Ok(Some(others.remove(0)));
                }
                Ok((mailboxes, selected, preferred, others))
            },
            |s, result| {
                match result {
                    Ok((mailboxes, selected, connected, others)) => {
                        s.account.mailboxes = mailboxes;
                        if let Some(selected) = selected {
                            s.account.owner = Some(selected.owner);
                            s.db_path = Some(selected.path);
                        }
                        match connected {
                            Ok(Some(connected)) => {
                                s.unified.enabled = !others.is_empty();
                                s.attach_account(connected);
                                if s.unified.enabled {
                                    s.install_additional(others);
                                    s.reload_list();
                                }
                            }
                            Ok(None) => s.account_failure(None),
                            Err(problem) => s.account_failure(Some(problem)),
                        }
                    }
                    Err(problem) => s.account_failure(Some(problem)),
                }
                s.account
                    .pending_mailto
                    .take()
                    .map_or_else(Vec::new, |draft| s.compose_mailto(draft))
            },
        );
    }

    pub(crate) fn show_all_accounts(&mut self) -> Vec<Effect> {
        if !self.can_change_account() || self.unified.enabled {
            return vec![];
        }
        if self.db.is_none() {
            self.load_accounts();
            return vec![];
        }
        let mailboxes = self.account.mailboxes.clone();
        let owner = self.account.owner.clone();
        self.prepare_account_change(Phase::Switching);
        self.account_task(
            "all",
            move |backend| Ok(open_additional(&mailboxes, owner.as_deref(), backend)),
            |s, result| match result {
                Ok(others) => {
                    let pane = s.mailbox.clone();
                    s.unified.enabled = true;
                    s.install_additional(others);
                    s.restore_account_phase();
                    s.reset_mailbox_scope(pane)
                }
                Err(problem) => {
                    s.change_failed(Some(problem));
                    vec![]
                }
            },
        );
        vec![]
    }

    fn install_additional(&mut self, others: Vec<Connected>) {
        let Some(handle) = self.account.handle.clone() else {
            return;
        };
        self.unified.event_epoch = self.unified.event_epoch.wrapping_add(1);
        for connected in others {
            let epoch = self.unified.event_epoch;
            let owner = connected.owner.clone();
            let core = self
                .account
                .backend
                .as_ref()
                .and_then(|backend| backend.gmail(connected.client, connected.refresh))
                .map(|gmail| {
                    let core = Core::spawn_with(
                        connected.writer,
                        gmail,
                        self.settings.sync_options(),
                        crate::boot::secondary_event_sink(handle.clone(), epoch, owner.clone()),
                    );
                    core.set_send_delay(self.settings.send_delay());
                    core.set_focused(self.window_focused);
                    core.sync_now();
                    core
                });
            self.unified.sessions.insert(
                owner,
                crate::unified::Session {
                    path: connected.path,
                    store: connected.reader,
                    core,
                },
            );
        }
        self.load_snoozes();
        self.refresh_search_worker();
    }

    fn additional_cores(&self) -> Vec<CoreHandle> {
        self.unified
            .sessions
            .values()
            .filter_map(|session| session.core.clone())
            .collect()
    }

    pub(crate) fn switch_account(&mut self, email: &str) -> Vec<Effect> {
        if !self.can_change_account() {
            return vec![];
        }
        let Some(entry) = account_catalog::find(&self.account.mailboxes, email).cloned() else {
            return vec![];
        };
        let current = self.account.owner.as_deref() == Some(&entry.owner);
        if current && !self.unified.enabled {
            return self.begin_sign_in();
        }
        let Some(catalog) = self.account.catalog.clone() else {
            return vec![];
        };
        let core = self.core.clone();
        let target = self
            .unified
            .sessions
            .get(&entry.owner)
            .and_then(|session| session.core.clone());
        let others = self
            .unified
            .sessions
            .iter()
            .filter(|(owner, _)| **owner != entry.owner)
            .filter_map(|(_, session)| session.core.clone())
            .collect::<Vec<_>>();
        self.prepare_account_change(Phase::Switching);
        self.account_task(
            "switch",
            move |backend| {
                let _lock = catalog.lock().map_err(|_| Problem::Cache)?;
                if current {
                    for core in others {
                        stop_core(Some(core))?;
                    }
                    catalog.select(&entry.owner).map_err(|_| Problem::Cache)?;
                    return Ok((entry, None));
                }
                stop_core(target)?;
                let connected = existing(&entry.path, &entry.owner, backend);
                if let Err(problem @ (Problem::Cache | Problem::DifferentAccount)) = connected {
                    return Err(problem);
                }
                for core in others {
                    stop_core(Some(core))?;
                }
                stop_core(core)?;
                catalog.select(&entry.owner).map_err(|_| Problem::Cache)?;
                Ok((entry, Some(connected)))
            },
            |s, result| match result {
                Ok((entry, Some(connected))) => s.activate_mailbox(entry, connected),
                Ok((_, None)) => {
                    s.unified.enabled = false;
                    s.unified.sessions.clear();
                    s.restore_account_phase();
                    s.refresh_search_worker();
                    s.reset_mailbox_scope(s.mailbox.clone())
                }
                Err(problem) => {
                    s.change_failed(Some(problem));
                    vec![]
                }
            },
        );
        vec![]
    }

    fn activate_mailbox(
        &mut self,
        entry: Mailbox,
        connected: Result<Option<Connected>>,
    ) -> Vec<Effect> {
        let mut effects = self.hide_account();
        self.db_path = Some(entry.path);
        self.account.owner = Some(entry.owner);
        match connected {
            Ok(Some(connected)) => {
                self.attach_account(connected);
                if let Some(id) = &self.selected {
                    effects.push(Effect::ScrollList(id.clone()));
                }
            }
            Ok(None) => {}
            Err(problem) => self.account_failure(Some(problem)),
        }
        effects
    }

    fn can_change_account(&self) -> bool {
        self.account.can_choose() && self.writing.can_change_account()
    }

    fn prepare_account_change(&mut self, phase: Phase) {
        self.snoozes.dialog = None;
        self.search.saved = None;
        self.writing.reply_request = None;
        self.writing.forwarding = None;
        self.account.advance(phase);
        self.engine.reset();
        self.dirty = true;
    }

    fn restore_account_phase(&mut self) {
        self.account.advance(if self.account.expired {
            Phase::Expired
        } else {
            Phase::Connected
        });
    }

    fn change_failed(&mut self, problem: Option<Problem>) {
        if problem != Some(Problem::Stop)
            && self.account.visible
            && !self.account.expired
            && self.core.as_ref().is_some_and(|core| !core.is_stopped())
        {
            self.account.advance(Phase::Connected);
            self.account.problem = problem;
            self.notice = problem.map(|problem| problem.message().to_string());
            self.dirty = true;
        } else {
            self.account_failure(problem);
        }
    }

    fn account_task<T: Send + 'static>(
        &self,
        name: &str,
        work: impl FnOnce(&dyn Backend) -> Result<T> + Send + 'static,
        finish: impl FnOnce(&mut State, Result<T>) -> Vec<Effect> + Send + 'static,
    ) {
        let (Some(handle), Some(backend)) = (&self.account.handle, &self.account.backend) else {
            return;
        };
        let handle = handle.clone();
        let backend = backend.clone();
        let generation = self.account.generation;
        let failure = handle.clone();
        if std::thread::Builder::new()
            .name(format!("rune-mail-account-{name}"))
            .spawn(move || {
                let result = work(&*backend);
                handle.update_if(move |s, tx| {
                    if s.account.generation != generation {
                        return false;
                    }
                    let effects = finish(s, result);
                    crate::keys::apply(s, effects, tx);
                    true
                });
            })
            .is_err()
        {
            failure.update_if(move |s, _| {
                if s.account.generation != generation {
                    return false;
                }
                s.change_failed(Some(Problem::Cache));
                true
            });
        }
    }

    pub fn begin_sign_in(&mut self) -> Vec<Effect> {
        if !matches!(self.account.phase, Phase::SignedOut | Phase::Expired)
            || !self.writing.can_change_account()
            || self.account.backend.is_none()
        {
            return vec![];
        }
        self.start_sign_in(false)
    }

    pub(crate) fn add_account(&mut self) -> Vec<Effect> {
        if !self.can_change_account() {
            return vec![];
        }
        self.start_sign_in(true)
    }

    fn start_sign_in(&mut self, adding: bool) -> Vec<Effect> {
        self.account.adding = adding;
        self.prepare_account_change(Phase::Authorizing);
        let (cancel, cancelled) = oneshot::channel();
        self.account.cancel = Some(cancel);
        self.account_task(
            "authorize",
            move |backend| {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|_| Problem::Authorization)?;
                runtime.block_on(async {
                tokio::select! {
                    biased;
                    _ = cancelled => Err(Problem::Authorization),
                    result = async { backend.authorize(backend.configuration()?).with_subscriber(tracing::subscriber::NoSubscriber::default()).await } => result,
                }
            })
            },
            |s, result| {
                s.account.cancel = None;
                match result {
                    Ok(verified) => s.finish_sign_in(verified),
                    Err(problem) => s.change_failed(Some(problem)),
                }
                vec![]
            },
        );
        vec![]
    }

    fn finish_sign_in(&mut self, verified: Verified) {
        let Some(path) = self.db_path.clone() else {
            return;
        };
        self.account.advance(Phase::Finishing);
        let old_core = self.core.clone();
        let owner = self.account.owner.clone();
        let catalog = self.account.catalog.clone();
        let adding = self.account.adding;
        let unified = self.unified.enabled || self.account.mailboxes.len() < 2;
        let others = self.additional_cores();
        self.account_task(
            "connect",
            move |backend| {
                let (connected, mailboxes) = connect(
                    path,
                    catalog.as_ref(),
                    owner.as_deref(),
                    adding,
                    old_core,
                    backend,
                    verified,
                )?;
                for core in others {
                    stop_core(Some(core))?;
                }
                let additional = if unified {
                    open_additional(&mailboxes, Some(&connected.owner), backend)
                } else {
                    vec![]
                };
                Ok((connected, mailboxes, additional))
            },
            move |s, result| match result {
                Ok((connected, mailboxes, additional)) => {
                    s.account.mailboxes = mailboxes;
                    let entry = Mailbox {
                        owner: connected.owner.clone(),
                        path: connected.path.clone(),
                    };
                    let fx = s.activate_mailbox(entry, Ok(Some(connected)));
                    if unified && !additional.is_empty() {
                        s.unified.enabled = true;
                        s.install_additional(additional);
                        return s.reset_mailbox_scope(MailboxView::Inbox);
                    }
                    fx
                }
                Err(problem) => {
                    s.change_failed(Some(problem));
                    vec![]
                }
            },
        );
    }

    fn attach_account(&mut self, connected: Connected) {
        self.account.advance(Phase::Connected);
        self.account.visible = true;
        self.account.expired = false;
        self.account.sign_out_failed = false;
        self.account.owner = Some(connected.owner);
        self.account.core_epoch = self.account.core_epoch.wrapping_add(1);
        self.db_path = Some(connected.path.clone());
        self.db = Some(connected.reader);
        self.sync = Sync::Starting;
        self.notice = None;
        if !self.unified.enabled {
            self.load_snoozes();
            self.reload_list();
        }
        self.reload_outbox();
        let Some(handle) = self.account.handle.clone() else {
            return;
        };
        self.refresh_search_worker();
        if crate::web::initialized() {
            crate::boot::start_document_worker(
                connected.path.clone(),
                !crate::boot::offline_mode(),
                handle.clone(),
                Some(self.account.core_epoch),
            );
        }
        self.core = self
            .account
            .backend
            .as_ref()
            .and_then(|backend| backend.gmail(connected.client, connected.refresh))
            .map(|gmail| {
                let core = Core::spawn_with(
                    connected.writer,
                    gmail,
                    self.settings.sync_options(),
                    crate::boot::event_sink(handle.clone(), Some(self.account.core_epoch)),
                );
                core.set_send_delay(self.settings.send_delay());
                if self.window_focused {
                    core.set_focused(true);
                } else {
                    core.sync_now();
                }
                core
            });
        if !self.uses_mailbox_index() && self.unread_ids.is_none() {
            self.unread_stale = false;
            self.start_mailbox_load();
        }
        if let Some(path) = self.db_path.clone() {
            crate::boot::load_correspondents_in_background(
                path,
                handle,
                Some(self.account.core_epoch),
            );
        }
    }

    fn account_failure(&mut self, problem: Option<Problem>) {
        self.account.cancel = None;
        self.account.advance(self.account.signed_out_phase());
        self.account.problem = problem;
        self.account.expired = self.account.visible;
        self.sync = Sync::SignedOut;
        self.dirty = true;
    }

    pub fn cancel_account_action(&mut self) -> Vec<Effect> {
        match self.account.phase {
            Phase::Authorizing => {
                self.account.cancel = None;
                self.change_failed(None);
            }
            Phase::ConfirmSignOut => {
                self.account.advance(if self.account.expired {
                    Phase::Expired
                } else {
                    Phase::Connected
                });
            }
            _ => {}
        }
        vec![]
    }

    pub fn request_sign_out(&mut self) -> Vec<Effect> {
        if matches!(self.account.phase, Phase::Connected | Phase::Expired)
            && self.writing.can_change_account()
        {
            self.prepare_account_change(Phase::ConfirmSignOut);
        }
        vec![]
    }

    pub fn confirm_sign_out(&mut self) -> Vec<Effect> {
        if self.account.phase != Phase::ConfirmSignOut {
            return vec![];
        }
        let Some(path) = self.db_path.clone() else {
            return vec![];
        };
        let Some(owner) = self.account.owner.clone() else {
            return vec![];
        };
        self.account.advance(Phase::SigningOut);
        self.account.sign_out_failed = false;
        let core = self.core.clone();
        let others = self.additional_cores();
        let unified = self.unified.enabled;
        self.account_task(
            "disconnect",
            move |backend| {
                for core in others {
                    stop_core(Some(core))?;
                }
                stop_core(core)?;
                disconnect(&path, backend, &owner)
            },
            move |s, result| match result {
                Ok(()) => {
                    let owner = s.account.owner.clone();
                    let effects = s.hide_account();
                    s.account.owner = owner;
                    if unified {
                        s.load_accounts();
                    }
                    effects
                }
                Err(problem) => {
                    s.account_failure(Some(problem));
                    s.account.sign_out_failed = true;
                    vec![]
                }
            },
        );
        vec![]
    }

    fn hide_account(&mut self) -> Vec<Effect> {
        self.snoozes = Default::default();
        let mut effects = self.leave_search(false);
        effects.extend(self.web_close());
        self.account.core_epoch = self.account.core_epoch.wrapping_add(1);
        self.account.visible = false;
        for core in self.additional_cores() {
            core.shutdown();
        }
        self.unified.enabled = false;
        self.unified.event_epoch = self.unified.event_epoch.wrapping_add(1);
        self.unified.sessions.clear();
        self.search.worker = None;
        crate::web::set_worker(None);
        self.web.reset_mailbox();
        self.scroll_gen.set(self.scroll_gen.get().wrapping_add(1));
        self.scroll_inflight.set(false);
        self.scroll_pending.set(0.0);
        self.scroll_pending_key.borrow_mut().clear();
        self.scroll_settle.set(0);
        self.scroll_retries.set(0);
        self.visible_rows = 0..0;
        self.reveal_selection = false;
        self.help_origin = None;
        self.command_labels.clear();
        self.completion_choice = None;
        self.cmdline = rune::TextEdit::new("");
        self.unread_failed = false;
        self.unread_stale = false;
        self.account.sign_out_failed = false;
        self.account.owner = None;
        self.account_failure(None);
        self.unread_epoch = self.unread_epoch.wrapping_add(1);
        self.listing_epoch = self.listing_epoch.wrapping_add(1);
        self.rows_rev += 1;
        self.core = None;
        self.db = None;
        self.reader = None;
        self.pane = Pane::List;
        self.mailbox = MailboxView::Inbox;
        self.win = Default::default();
        self.total = 0;
        self.selected = None;
        self.sel_hint = 0;
        self.marked.clear();
        self.visual = None;
        self.picker = None;
        self.palette = None;
        self.snoozes.dialog = None;
        self.search.saved = None;
        self.attachments = None;
        self.help = false;
        self.unread_ids = None;
        self.unread_touched.clear();
        self.mailbox_index.clear();
        self.mailbox_index_pending = false;
        self.bodies.clear();
        self.writing = Default::default();
        self.undo_history.clear();
        self.undo_groups.clear();
        self.ops_pending = 0;
        self.toast = None;
        self.notice = None;
        self.mode = keymap::Mode::Normal;
        self.engine.reset();
        effects.extend([Effect::ClearWeb, Effect::Blur]);
        effects
    }

    pub(crate) fn account_expired(&mut self) {
        self.account.expired = self.account.visible;
        if self.account.phase == Phase::Connected {
            self.account.advance(Phase::Expired);
        }
    }

    pub(crate) fn quit_account(&mut self) {
        self.account.generation = self.account.generation.wrapping_add(1);
        self.account.cancel = None;
    }
}

fn open_additional(
    mailboxes: &[Mailbox],
    exclude: Option<&str>,
    backend: &dyn Backend,
) -> Vec<Connected> {
    mailboxes
        .iter()
        .filter(|entry| Some(entry.owner.as_str()) != exclude)
        .filter_map(|entry| existing(&entry.path, &entry.owner, backend).ok().flatten())
        .collect()
}

fn stop_core(core: Option<CoreHandle>) -> Result<()> {
    match core {
        Some(core) if !core.shutdown_wait(Duration::from_secs(8)) => Err(Problem::Stop),
        _ => Ok(()),
    }
}

fn disconnect(path: &Path, backend: &dyn Backend, owner: &str) -> Result<()> {
    let writer = Store::open(path).map_err(|_| Problem::Cache)?;
    if writer.account().map_err(|_| Problem::Cache)?.as_deref() != Some(owner) {
        return Err(Problem::DifferentAccount);
    }
    backend.remove(owner)
}

// The tooling scene always uses this fake, even when the process has credentials.
#[cfg(any(debug_assertions, feature = "tooling"))]
#[derive(Default)]
struct Preview {
    attempts: std::sync::atomic::AtomicUsize,
    credentials: std::sync::Mutex<std::collections::BTreeMap<String, String>>,
}

#[cfg(any(debug_assertions, feature = "tooling"))]
impl Backend for Preview {
    fn configuration(&self) -> Result<ClientSecret> {
        Ok(ClientSecret {
            client_id: "fixture".into(),
            client_secret: "fixture".into(),
            auth_uri: String::new(),
            token_uri: String::new(),
        })
    }

    fn authorize(&self, client: ClientSecret) -> Authorization<'_> {
        let attempt = self
            .attempts
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Box::pin(async move {
            match attempt {
                0 => std::future::pending().await,
                1 => Err(Problem::Authorization),
                _ => Ok(Verified {
                    client,
                    email: "fixture@example.invalid".into(),
                    refresh: "fixture".into(),
                }),
            }
        })
    }

    fn load(&self, email: &str) -> Result<Option<String>> {
        Ok(self.credentials.lock().unwrap().get(email).cloned())
    }

    fn save(&self, email: &str, refresh: &str) -> Result<()> {
        self.credentials
            .lock()
            .unwrap()
            .insert(email.into(), refresh.into());
        Ok(())
    }

    fn remove(&self, email: &str) -> Result<()> {
        self.credentials.lock().unwrap().remove(email);
        Ok(())
    }
}

#[cfg(any(debug_assertions, feature = "tooling"))]
pub(crate) fn preview(s: &mut State) {
    install_preview(s, false);
}

#[cfg(any(debug_assertions, feature = "tooling"))]
pub(crate) fn preview_accounts(s: &mut State) {
    install_preview(s, true);
}

#[cfg(any(debug_assertions, feature = "tooling"))]
pub(crate) fn preview_unified(s: &mut State) {
    if s.sync == Sync::Local {
        install_preview(s, true);
        s.load_accounts();
    }
}

#[cfg(any(debug_assertions, feature = "tooling"))]
fn install_preview(s: &mut State, with_catalog: bool) {
    if s.sync != Sync::Local {
        return;
    }
    if let Some(writer) = s.local_drafts.take() {
        writer.shutdown();
    }
    s.hide_account();
    let preview = Preview::default();
    if with_catalog && let Some(path) = s.db_path.clone() {
        let catalog = Catalog::new(path);
        s.account.mailboxes = catalog.mailboxes().unwrap_or_default();
        for entry in &s.account.mailboxes {
            let _ = preview.save(&entry.owner, "fixture");
        }
        s.account.catalog = Some(catalog);
    }
    s.account.handle = s.unread_handle.clone();
    s.account.backend = Some(Arc::new(preview));
}

#[cfg(all(test, any(debug_assertions, feature = "tooling")))]
mod unified_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Fake {
        credentials: Mutex<BTreeMap<String, String>>,
        fail_save: bool,
        fail_remove: bool,
    }

    fn client() -> ClientSecret {
        ClientSecret {
            client_id: "fixture".into(),
            client_secret: "fixture".into(),
            auth_uri: String::new(),
            token_uri: String::new(),
        }
    }

    impl Backend for Fake {
        fn configuration(&self) -> Result<ClientSecret> {
            Ok(client())
        }
        fn authorize(&self, _: ClientSecret) -> Authorization<'_> {
            Box::pin(async { Err(Problem::Authorization) })
        }
        fn load(&self, email: &str) -> Result<Option<String>> {
            Ok(self.credentials.lock().unwrap().get(email).cloned())
        }
        fn save(&self, email: &str, refresh: &str) -> Result<()> {
            if self.fail_save {
                return Err(Problem::Credentials);
            }
            self.credentials
                .lock()
                .unwrap()
                .insert(email.into(), refresh.into());
            Ok(())
        }
        fn remove(&self, email: &str) -> Result<()> {
            if self.fail_remove {
                return Err(Problem::Credentials);
            }
            self.credentials.lock().unwrap().remove(email);
            Ok(())
        }
    }

    fn verified(email: &str, refresh: &str) -> Verified {
        Verified {
            client: client(),
            email: email.into(),
            refresh: refresh.into(),
        }
    }

    #[test]
    fn first_credential_failure_does_not_claim_cache_and_bad_profiles_never_write() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("mail.db");
        let failure = Fake {
            fail_save: true,
            ..Fake::default()
        };
        assert_eq!(
            finish(&db, &failure, verified("first@example.invalid", "token")).err(),
            Some(Problem::Credentials)
        );
        assert_eq!(Store::open(&db).unwrap().account().unwrap(), None);
        let fake = Fake::default();
        for (email, refresh, reason) in [
            (" ", "token", Problem::Profile),
            ("first@example.invalid", " ", Problem::Authorization),
        ] {
            assert_eq!(
                finish(&db, &fake, verified(email, refresh)).err(),
                Some(reason)
            );
        }
        assert!(fake.credentials.lock().unwrap().is_empty());
        assert_eq!(
            finish(&db, &fake, verified("second@example.invalid", "token"))
                .unwrap()
                .owner,
            "second@example.invalid"
        );
    }

    #[test]
    fn ownerless_cache_and_mismatched_profile_preserve_data_and_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("mail.db");
        let store = Store::open(&db).unwrap();
        store.set_history_id("123").unwrap();
        drop(store);
        let fake = Fake::default();
        let owner = "owner@example.invalid";
        let other = "other@example.invalid";
        assert_eq!(
            finish(&db, &fake, verified(owner, "token")).err(),
            Some(Problem::UnownedCache)
        );
        let store = Store::open(&db).unwrap();
        assert_eq!(store.history_id().unwrap().as_deref(), Some("123"));
        store.set_account(owner).unwrap();
        drop(store);
        fake.save(owner, "existing").unwrap();
        assert_eq!(
            finish(&db, &fake, verified(other, "token")).err(),
            Some(Problem::DifferentAccount)
        );
        assert_eq!(fake.load(owner).unwrap().as_deref(), Some("existing"));
        assert_eq!(fake.load(other).unwrap(), None);
    }

    #[test]
    fn disconnect_verifies_owner_and_keeps_cache_for_reconnect() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("mail.db");
        let owner = "owner@example.invalid";
        let other = "other@example.invalid";
        let fake = Fake::default();
        fake.save(other, "other-token").unwrap();
        let connected = finish(&db, &fake, verified(owner, "owner-token")).unwrap();
        connected.writer.set_history_id("123").unwrap();
        drop(connected);
        assert_eq!(
            disconnect(&db, &fake, other),
            Err(Problem::DifferentAccount)
        );
        assert_eq!(fake.load(other).unwrap().as_deref(), Some("other-token"));
        let failure = Fake {
            fail_remove: true,
            ..Fake::default()
        };
        assert_eq!(disconnect(&db, &failure, owner), Err(Problem::Credentials));
        disconnect(&db, &fake, owner).unwrap();
        assert!(existing(&db, owner, &fake).unwrap().is_none());
        let connected = finish(&db, &fake, verified(owner, "replacement")).unwrap();
        assert_eq!(
            connected.writer.history_id().unwrap().as_deref(),
            Some("123")
        );
        assert_eq!(fake.load(other).unwrap().as_deref(), Some("other-token"));
    }

    #[test]
    fn adds_and_switches_without_combining_mail_drafts_or_pending_ops() {
        use mail_core::actor::LocalDraftWriter;
        use mail_core::compose::Draft;
        use mail_core::ops::Op;
        use mail_core::store::NewMessage;

        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("mail.db");
        let catalog = Catalog::new(db.clone());
        let fake = Fake::default();
        let first = "first@example.invalid";
        let second = "second@example.invalid";
        let mut original = finish(&db, &fake, verified(first, "one")).unwrap();
        let seed = |store: &mut Store, subject: &str| {
            store
                .upsert_thread(
                    "shared",
                    None,
                    &[NewMessage {
                        id: "shared-message".into(),
                        thread_id: "shared".into(),
                        internal_date: 1,
                        snippet: subject.into(),
                        subject: subject.into(),
                        from: "sender@example.invalid".into(),
                        to: String::new(),
                        cc: String::new(),
                        date_header: String::new(),
                        labels: vec!["INBOX".into()],
                    }],
                )
                .unwrap();
        };
        seed(&mut original.writer, "Original");
        original
            .writer
            .apply_ops(
                1,
                &[Op::Star {
                    thread: "shared".into(),
                }],
            )
            .unwrap();
        let writer = LocalDraftWriter::spawn(original.writer, |_| {});
        let mut draft = Draft::new();
        draft.subject = "Original draft".into();
        writer.save_draft(draft);
        writer.shutdown();
        let legacy = catalog.mailboxes().unwrap();
        assert_eq!(catalog.selected(&legacy).unwrap().unwrap().path, db);

        let (mut added, mailboxes) = connect(
            db.clone(),
            Some(&catalog),
            Some(first),
            true,
            None,
            &fake,
            verified(second, "two"),
        )
        .unwrap();
        assert_ne!(added.path, db);
        assert!(added.reader.get_thread("shared").unwrap().is_none());
        assert_eq!(added.reader.pending_count().unwrap(), 0);
        assert!(added.reader.list_drafts().unwrap().is_empty());
        seed(&mut added.writer, "Second");
        assert_eq!(
            connect(
                db.clone(),
                Some(&catalog),
                Some(first),
                true,
                None,
                &fake,
                verified("FIRST@example.invalid", "new"),
            )
            .err(),
            Some(Problem::AlreadyAdded),
        );
        assert_eq!(fake.load(first).unwrap().as_deref(), Some("one"));

        let mut state = State::new(None, None, Sync::Starting, crate::state::Keys::defaults());
        state.account.catalog = Some(catalog.clone());
        state.account.mailboxes = mailboxes;
        state.attach_account(added);
        assert_eq!(state.account.owner(), Some(second));
        assert_eq!(
            state
                .db
                .as_ref()
                .unwrap()
                .get_thread("shared")
                .unwrap()
                .unwrap()
                .summary
                .subject,
            "Second"
        );
        state.web.slots[0].thread = Some("shared".into());
        state.web.slots[0].rev = 7;
        state.web.slots[0].phase = crate::webstate::Phase::Building;
        let old_epoch = state.account.core_epoch;
        let entry = account_catalog::find(&state.account.mailboxes, first)
            .unwrap()
            .clone();
        let connected = existing(&entry.path, &entry.owner, &fake);
        state.activate_mailbox(entry, connected);
        assert_eq!(state.account.owner(), Some(first));
        assert_ne!(old_epoch, state.account.core_epoch);
        assert!(!state.web_built(crate::webstate::Built {
            slot: 0,
            rev: 7,
            id: "shared".into(),
            msgs: vec![],
            links: vec![],
        }));
        let original = state.db.as_ref().unwrap();
        assert_eq!(
            original
                .get_thread("shared")
                .unwrap()
                .unwrap()
                .summary
                .subject,
            "Original"
        );
        assert_eq!(original.pending_count().unwrap(), 1);
        assert_eq!(original.list_drafts().unwrap()[0].subject, "Original draft");

        let reopened = Catalog::new(db);
        let selected = reopened
            .selected(&reopened.mailboxes().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(selected.owner, second);
        disconnect(&selected.path, &fake, second).unwrap();
        assert!(existing(&selected.path, second, &fake).unwrap().is_none());
        assert_eq!(fake.load(first).unwrap().as_deref(), Some("one"));
        assert_ne!(
            reopened.additional(second),
            Catalog::new(dir.path().join("other.db")).additional(second)
        );
    }

    #[test]
    fn signed_out_accounts_picker_is_keyboard_accessible() {
        use keymap::{Code, Key, Mods};
        let dir = tempfile::tempdir().unwrap();
        let mut state = State::new(None, None, Sync::SignedOut, crate::state::Keys::defaults());
        state.account.phase = Phase::SignedOut;
        state.account.catalog = Some(Catalog::new(dir.path().join("mail.db")));
        state.account.mailboxes.push(Mailbox {
            owner: "other@example.invalid".into(),
            path: dir.path().join("other.db"),
        });
        let (used, effects) = state.handle_key(
            Key::new(
                Code::Char('k'),
                Mods {
                    cmd: true,
                    ..Default::default()
                },
            ),
            0,
            false,
        );
        assert!(used);
        assert_eq!(effects, vec![Effect::FocusPalette]);
        state.palette.as_mut().unwrap().edit.text = "other".into();
        assert!(matches!(
            state.completion_target(),
            Some(crate::palette::Target::SwitchAccount(email)) if email == "other@example.invalid"
        ));
        state.handle_key(Key::plain(Code::Esc), 0, false);
        assert!(state.palette.is_none());
        assert!(state.account.hides_mail());
    }

    #[test]
    fn reducer_cancels_stale_attempts_and_keeps_expiry_through_sign_out_cancel() {
        use keymap::{Action, Code, Key};
        use mail_core::actor::{Event, SyncState};
        let mut state = State::new(None, None, Sync::Starting, crate::state::Keys::defaults());
        state.account.visible = true;
        state.account.phase = Phase::Connected;
        state.request_sign_out();
        assert_eq!(state.account.phase, Phase::ConfirmSignOut);
        assert!(state.handle_key(Key::char('c'), 0, false).0);
        state.apply_action(Action::Compose, 1, false);
        assert!(state.writing.editor.is_none());
        state.apply_events(vec![Event::AuthRequired, Event::SyncState(SyncState::Idle)]);
        state.handle_key(Key::plain(Code::Esc), 0, false);
        assert_eq!(state.account.phase, Phase::Expired);
        let generation = state.account.advance(Phase::Authorizing);
        state.cancel_account_action();
        assert_ne!(state.account.generation, generation);
        state.account_failure(Some(Problem::Credentials));
        state.apply_action(Action::Compose, 1, false);
        assert!(state.writing.editor.is_none());
        assert!(!state.account.hides_mail());
    }
}
