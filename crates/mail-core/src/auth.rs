//! OAuth 2 installed-app flow (PKCE, loopback redirect) and token refresh.
//! Tokens are never logged or printed; none of the types here derive `Debug`
//! over a secret.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

use crate::error::{Error, Result};

pub const SCOPE: &str = "https://www.googleapis.com/auth/gmail.modify";
pub const KEYRING_SERVICE: &str = "rune-mail";

/// Source of access tokens. Tests use [`StaticToken`].
#[async_trait]
pub trait TokenProvider: Send + Sync {
    async fn access_token(&self) -> Result<String>;
    /// Called after Gmail answers 401 for `rejected`. Implementations drop
    /// the cached token only if it is still that one, so concurrent workers
    /// do not discard a token another worker has just refreshed.
    async fn invalidate(&self, _rejected: &str) {}
}

pub struct StaticToken(pub String);

#[async_trait]
impl TokenProvider for StaticToken {
    async fn access_token(&self) -> Result<String> {
        Ok(self.0.clone())
    }
}

#[derive(Clone)]
pub struct ClientSecret {
    pub client_id: String,
    pub client_secret: String,
    pub auth_uri: String,
    pub token_uri: String,
}

#[derive(Deserialize)]
struct SecretInner {
    client_id: String,
    client_secret: String,
    #[serde(default = "default_auth_uri")]
    auth_uri: String,
    #[serde(default = "default_token_uri")]
    token_uri: String,
}

fn default_auth_uri() -> String {
    "https://accounts.google.com/o/oauth2/v2/auth".into()
}
fn default_token_uri() -> String {
    "https://oauth2.googleapis.com/token".into()
}

impl ClientSecret {
    pub fn default_path() -> PathBuf {
        if let Ok(p) = std::env::var("RUNE_MAIL_CLIENT_SECRET") {
            return PathBuf::from(p);
        }
        dirs::home_dir()
            .unwrap_or_default()
            .join(".config/rune-mail/client_secret.json")
    }

    pub fn load(path: &Path) -> Result<Self> {
        let data = std::fs::read(path).map_err(|e| {
            Error::Auth(format!(
                "cannot read client secret at {}: {e} (see crates/mail-core/README.md)",
                path.display()
            ))
        })?;
        Self::parse(&data)
    }

    pub fn parse(data: &[u8]) -> Result<Self> {
        let mut v: serde_json::Value = serde_json::from_slice(data)?;
        let Some(installed) = v.get_mut("installed").map(serde_json::Value::take) else {
            return Err(Error::Auth(if v.get("web").is_some() {
                "this is a \"Web application\" OAuth client; create a \"Desktop app\" client instead"
                    .into()
            } else {
                "client secret JSON has no \"installed\" key (expected a Desktop app client)".into()
            }));
        };
        let i: SecretInner = serde_json::from_value(installed)?;
        Ok(Self {
            client_id: i.client_id,
            client_secret: i.client_secret,
            auth_uri: i.auth_uri,
            token_uri: i.token_uri,
        })
    }
}

/// HTTP client for the token endpoint (bounded so a stall cannot hang a sync).
pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .expect("reqwest client")
}

pub struct LoginResult {
    pub access_token: String,
    pub refresh_token: String,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    expires_in: Option<u64>,
    #[serde(default)]
    refresh_token: Option<String>,
}

#[derive(Deserialize)]
struct TokenError {
    error: Option<String>,
    error_description: Option<String>,
}

async fn token_request(
    http: &reqwest::Client,
    client: &ClientSecret,
    params: &[(&str, &str)],
) -> Result<TokenResponse> {
    let resp = http.post(&client.token_uri).form(params).send().await?;
    let status = resp.status();
    if status.is_success() {
        return Ok(resp.json().await?);
    }
    let body = resp.text().await.unwrap_or_default();
    let err: Option<TokenError> = serde_json::from_str(&body).ok();
    let (code, desc) = err
        .map(|e| {
            (
                e.error.unwrap_or_default(),
                e.error_description.unwrap_or_default(),
            )
        })
        .unwrap_or_default();
    if code == "invalid_grant" {
        return Err(Error::Auth(
            "refresh token rejected (expired or revoked); run `rmail login` again".into(),
        ));
    }
    Err(Error::Auth(format!(
        "token endpoint {status}: {code} {desc}"
    )))
}

pub fn pkce_pair() -> (String, String) {
    let verifier = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    (verifier, challenge)
}

pub fn authorization_url(
    client: &ClientSecret,
    redirect_uri: &str,
    challenge: &str,
    state: &str,
) -> Result<String> {
    let mut url = url::Url::parse(&client.auth_uri).map_err(|e| Error::Auth(e.to_string()))?;
    url.query_pairs_mut()
        .append_pair("client_id", &client.client_id)
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("scope", SCOPE)
        .append_pair("code_challenge", challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", state)
        // offline + consent make Google return a refresh token every time.
        .append_pair("access_type", "offline")
        .append_pair("prompt", "consent select_account");
    Ok(url.into())
}

/// Runs the browser flow. `open` receives the authorization URL (the CLI
/// passes macOS `open`).
pub async fn login(
    http: &reqwest::Client,
    client: &ClientSecret,
    open: impl FnOnce(&str) -> Result<()>,
) -> Result<LoginResult> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let redirect = format!("http://127.0.0.1:{port}");
    let (verifier, challenge) = pkce_pair();
    let state = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 16]>());
    open(&authorization_url(client, &redirect, &challenge, &state)?)?;

    let code = tokio::time::timeout(Duration::from_secs(300), wait_for_code(&listener, &state))
        .await
        .map_err(|_| Error::Auth("timed out waiting for the browser redirect".into()))??;

    let t = token_request(
        http,
        client,
        &[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("client_id", &client.client_id),
            ("client_secret", &client.client_secret),
            ("redirect_uri", &redirect),
            ("code_verifier", &verifier),
        ],
    )
    .await?;
    let refresh_token = t
        .refresh_token
        .ok_or_else(|| Error::Auth("Google returned no refresh token".into()))?;
    Ok(LoginResult {
        access_token: t.access_token,
        refresh_token,
    })
}

/// Accepts connections until one carries a redirect with our `state`. Each
/// connection has its own task so an idle preconnect cannot block the rest.
async fn wait_for_code(listener: &TcpListener, state: &str) -> Result<String> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (sock, _) = accepted?;
                let tx = tx.clone();
                let state = state.to_string();
                tokio::spawn(async move {
                    if let Some(r) = handle_connection(sock, &state).await {
                        let _ = tx.send(r);
                    }
                });
            }
            Some(r) = rx.recv() => return r,
        }
    }
}

enum Redirect {
    Code(String),
    Denied(String),
}

/// Returns `None` for anything that is not a redirect carrying our `state`.
fn parse_redirect(head: &str, state: &str) -> Option<Redirect> {
    let mut parts = head.lines().next()?.split_whitespace();
    if parts.next()? != "GET" {
        return None;
    }
    let url = url::Url::parse(&format!("http://127.0.0.1{}", parts.next()?)).ok()?;
    let q: std::collections::HashMap<_, _> = url.query_pairs().collect();
    if q.get("state").map(|s| s.as_ref()) != Some(state) {
        return None;
    }
    if let Some(err) = q.get("error") {
        // the value is attacker-controlled text; keep it inert
        let safe: String = err
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
            .take(40)
            .collect();
        return Some(Redirect::Denied(safe));
    }
    q.get("code").map(|c| Redirect::Code(c.to_string()))
}

async fn handle_connection(mut sock: tokio::net::TcpStream, state: &str) -> Option<Result<String>> {
    let read = async {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 2048];
        while !buf.windows(4).any(|w| w == b"\r\n\r\n") && buf.len() < 16 * 1024 {
            let n = sock.read(&mut chunk).await.ok()?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        Some(String::from_utf8_lossy(&buf).into_owned())
    };
    let head = tokio::time::timeout(Duration::from_secs(5), read)
        .await
        .ok()??;
    let redirect = parse_redirect(&head, state);
    let (status, msg) = match &redirect {
        Some(Redirect::Code(_)) => ("200 OK", "rune-mail is signed in. You can close this tab."),
        Some(Redirect::Denied(_)) => (
            "400 Bad Request",
            "Authorization failed. You can close this tab.",
        ),
        None => ("400 Bad Request", "Unexpected request."),
    };
    let body = format!("<!doctype html><title>rune-mail</title><p>{msg}</p>");
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = sock.write_all(resp.as_bytes()).await;
    let _ = sock.shutdown().await;
    redirect.map(|r| match r {
        Redirect::Code(c) => Ok(c),
        Redirect::Denied(e) => Err(Error::Auth(format!("authorization denied: {e}"))),
    })
}

pub fn store_refresh_token(account: &str, refresh_token: &str) -> Result<()> {
    keyring::Entry::new(KEYRING_SERVICE, account)
        .and_then(|e| e.set_password(refresh_token))
        .map_err(|e| Error::Keyring(e.to_string()))
}

pub fn load_refresh_token(account: &str) -> Result<String> {
    keyring::Entry::new(KEYRING_SERVICE, account)
        .and_then(|e| e.get_password())
        .map_err(keyring_error)
}

/// Removes only this account's locally stored refresh token.
pub fn remove_refresh_token(account: &str) -> Result<()> {
    match keyring::Entry::new(KEYRING_SERVICE, account).and_then(|entry| entry.delete_credential())
    {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(keyring_error(error)),
    }
}

fn keyring_error(e: keyring::Error) -> Error {
    match e {
        keyring::Error::NoEntry => Error::NoToken,
        e => Error::Keyring(format!("{e} (run `rmail login`)")),
    }
}

/// Refreshes access tokens on demand and caches them until shortly before
/// expiry.
pub struct OAuthTokenProvider {
    http: reqwest::Client,
    client: ClientSecret,
    refresh_token: String,
    cache: Mutex<Option<(String, Instant)>>,
}

impl OAuthTokenProvider {
    pub fn new(client: ClientSecret, refresh_token: String) -> Self {
        Self {
            http: http_client(),
            client,
            refresh_token,
            cache: Mutex::new(None),
        }
    }

    pub fn from_keyring(client: ClientSecret, account: &str) -> Result<Self> {
        Ok(Self::new(client, load_refresh_token(account)?))
    }
}

#[async_trait]
impl TokenProvider for OAuthTokenProvider {
    async fn access_token(&self) -> Result<String> {
        let mut cache = self.cache.lock().await;
        if let Some((tok, exp)) = cache.as_ref()
            && Instant::now() + Duration::from_secs(60) < *exp
        {
            return Ok(tok.clone());
        }
        let t = token_request(
            &self.http,
            &self.client,
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", &self.refresh_token),
                ("client_id", &self.client.client_id),
                ("client_secret", &self.client.client_secret),
            ],
        )
        .await?;
        let exp = Instant::now() + Duration::from_secs(t.expires_in.unwrap_or(3600));
        *cache = Some((t.access_token.clone(), exp));
        Ok(t.access_token)
    }

    async fn invalidate(&self, rejected: &str) {
        let mut cache = self.cache.lock().await;
        if cache.as_ref().is_some_and(|(t, _)| t == rejected) {
            *cache = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_keychain_entry_is_a_typed_error() {
        assert!(matches!(
            keyring_error(keyring::Error::NoEntry),
            Error::NoToken
        ));
        assert!(matches!(
            keyring_error(keyring::Error::Invalid("x".into(), "y".into())),
            Error::Keyring(_)
        ));
    }

    #[test]
    fn parses_desktop_client_json() {
        let c = ClientSecret::parse(
            br#"{"installed":{"client_id":"id","client_secret":"s","auth_uri":"a","token_uri":"t"}}"#,
        )
        .unwrap();
        assert_eq!(c.client_id, "id");
        assert_eq!(c.token_uri, "t");
    }

    #[test]
    fn pkce_challenge_matches_verifier() {
        let (v, c) = pkce_pair();
        assert_eq!(c, URL_SAFE_NO_PAD.encode(Sha256::digest(v.as_bytes())));
        assert!(v.len() >= 43);
    }

    #[test]
    fn auth_url_has_pkce_and_scope() {
        let c = ClientSecret::parse(br#"{"installed":{"client_id":"id","client_secret":"s"}}"#)
            .unwrap();
        let u = authorization_url(&c, "http://127.0.0.1:1", "chal", "st").unwrap();
        assert!(u.contains("code_challenge=chal"));
        assert!(u.contains("code_challenge_method=S256"));
        assert!(u.contains("gmail.modify"));
    }

    #[test]
    fn rejects_web_clients() {
        let e = ClientSecret::parse(br#"{"web":{"client_id":"i","client_secret":"s"}}"#)
            .err()
            .unwrap();
        assert!(e.to_string().contains("Desktop app"));
    }

    #[test]
    fn redirect_parsing_is_strict_about_state() {
        let ok = parse_redirect("GET /?code=abc&state=S HTTP/1.1\r\n\r\n", "S");
        assert!(matches!(ok, Some(Redirect::Code(c)) if c == "abc"));
        assert!(parse_redirect("GET /?code=abc&state=X HTTP/1.1\r\n", "S").is_none());
        assert!(parse_redirect("GET /?error=access_denied&state=X HTTP/1.1\r\n", "S").is_none());
        assert!(parse_redirect("garbage", "S").is_none());
        assert!(parse_redirect("", "S").is_none());
        let e = parse_redirect("GET /?error=%3Cscript%3Ex_y&state=S HTTP/1.1\r\n", "S");
        assert!(matches!(e, Some(Redirect::Denied(v)) if v == "scriptx_y"));
    }

    async fn send(port: u16, req: &str) -> String {
        use tokio::io::AsyncReadExt;
        let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        s.write_all(req.as_bytes()).await.unwrap();
        let mut out = String::new();
        let _ = s.read_to_string(&mut out).await;
        out
    }

    #[tokio::test]
    async fn idle_socket_does_not_block_valid_redirect() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let waiter = tokio::spawn(async move { wait_for_code(&listener, "S").await });
        let _idle = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        // wrong state with error, and a malformed line, are ignored
        assert!(
            send(port, "GET /?error=boom&state=bad HTTP/1.1\r\n\r\n")
                .await
                .contains("400")
        );
        assert!(
            send(port, "\x01\x02 nonsense\r\n\r\n")
                .await
                .contains("400")
        );
        assert!(
            send(port, "GET /?code=thecode&state=S HTTP/1.1\r\n\r\n")
                .await
                .contains("200")
        );
        assert_eq!(waiter.await.unwrap().unwrap(), "thecode");
    }
}
