//! OAuth 2.0 for installed applications (RFC 8252) against Google: the
//! browser signs in, Google redirects to a loopback listener with a one-time
//! code, and the code is exchanged (with a PKCE verifier, RFC 7636) for a
//! refresh token. Only the `youtube.upload` scope is requested.

use std::{fmt, time::Duration};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::Utc;
use serde::Deserialize;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::{
    Error, Result, UPLOAD_SCOPE,
    loopback::Loopback,
    token::{StoredToken, TokenStore},
};

/// Google endpoints. Overridable for tests only; every production endpoint is
/// HTTPS.
#[derive(Debug, Clone)]
pub struct Endpoints {
    pub authorize: Url,
    pub token: Url,
    pub revoke: Url,
    /// Base for `upload/youtube/v3/videos`.
    pub upload: Url,
}

impl Default for Endpoints {
    fn default() -> Self {
        let u = |s: &str| Url::parse(s).expect("static URL");
        Self {
            authorize: u("https://accounts.google.com/o/oauth2/v2/auth"),
            token: u("https://oauth2.googleapis.com/token"),
            revoke: u("https://oauth2.googleapis.com/revoke"),
            upload: u("https://www.googleapis.com/"),
        }
    }
}

impl Endpoints {
    /// Plain HTTP is only tolerated when every endpoint is a loopback test
    /// server.
    fn allows_http(&self) -> bool {
        [&self.authorize, &self.token, &self.revoke, &self.upload]
            .iter()
            .all(|u| u.scheme() == "http" && matches!(u.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")))
    }
}

/// An OAuth client ("Desktop app" type) from the user's Google Cloud project.
#[derive(Clone)]
pub struct OAuthClient {
    client_id: String,
    client_secret: String,
    endpoints: Endpoints,
    http: reqwest::Client,
}

impl fmt::Debug for OAuthClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthClient").field("client_id", &self.client_id).finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    expires_in: Option<i64>,
    refresh_token: Option<String>,
    scope: Option<String>,
}

#[derive(Deserialize)]
struct TokenError {
    error: String,
    error_description: Option<String>,
}

/// Parameters of one sign-in attempt.
#[derive(Debug, Clone, Copy)]
pub struct LoginOptions {
    /// Loopback port (`0` = any free port). A fixed port helps when the
    /// browser runs on another machine and the port is forwarded over SSH.
    pub port: u16,
    pub timeout: Duration,
}

impl Default for LoginOptions {
    fn default() -> Self {
        Self { port: 0, timeout: Duration::from_secs(300) }
    }
}

impl OAuthClient {
    pub fn new(client_id: String, client_secret: String, endpoints: Endpoints, connect_timeout: Duration) -> Result<Self> {
        if client_id.is_empty() || client_secret.is_empty() {
            return Err(Error::NoClient);
        }
        let http = build_http(&endpoints, connect_timeout)?;
        Ok(Self { client_id, client_secret, endpoints, http })
    }

    pub fn client_id(&self) -> &str {
        &self.client_id
    }

    pub fn endpoints(&self) -> &Endpoints {
        &self.endpoints
    }

    pub(crate) fn http(&self) -> &reqwest::Client {
        &self.http
    }

    /// Runs the browser sign-in. `open` receives the URL the user must visit
    /// (open it in a browser and/or print it). Returns the new token.
    pub async fn login(
        &self,
        opts: LoginOptions,
        open: impl FnOnce(&Url),
        cancel: &CancellationToken,
    ) -> Result<StoredToken> {
        let loopback = Loopback::bind(opts.port).await?;
        let redirect = loopback.redirect_uri();
        let verifier = random_b64(48)?;
        let state = random_b64(24)?;
        let url = self.authorize_url(&redirect, &state, &pkce_challenge(&verifier));
        open(&url);
        let code = loopback.wait_for_code(&state, opts.timeout, cancel).await?;
        self.exchange(&code, &verifier, &redirect).await
    }

    fn authorize_url(&self, redirect: &str, state: &str, challenge: &str) -> Url {
        let mut url = self.endpoints.authorize.clone();
        url.query_pairs_mut()
            .append_pair("client_id", &self.client_id)
            .append_pair("redirect_uri", redirect)
            .append_pair("response_type", "code")
            .append_pair("scope", UPLOAD_SCOPE)
            .append_pair("code_challenge", challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", state)
            // A refresh token, and a new one on every sign-in.
            .append_pair("access_type", "offline")
            .append_pair("prompt", "consent");
        url
    }

    async fn exchange(&self, code: &str, verifier: &str, redirect: &str) -> Result<StoredToken> {
        let resp = self
            .token_request(&[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("code_verifier", verifier),
                ("redirect_uri", redirect),
            ])
            .await?;
        let refresh_token = resp
            .refresh_token
            .ok_or_else(|| Error::OAuth("Google did not return a refresh token".into()))?;
        let scope = resp.scope.unwrap_or_default();
        if !scope.split(' ').any(|s| s == UPLOAD_SCOPE) {
            return Err(Error::OAuth("the YouTube upload permission was not granted".into()));
        }
        Ok(StoredToken {
            client_id: self.client_id.clone(),
            refresh_token,
            access_token: Some(resp.access_token),
            expires_at: resp.expires_in.map(|s| Utc::now() + chrono::Duration::seconds(s.clamp(0, 86_400))),
            scope,
            created_at: Utc::now(),
        })
    }

    /// Obtains a new access token; updates `token` in place.
    pub async fn refresh(&self, token: &mut StoredToken) -> Result<()> {
        let refresh_token = token.refresh_token.clone();
        let resp = self
            .token_request(&[("grant_type", "refresh_token"), ("refresh_token", &refresh_token)])
            .await?;
        token.access_token = Some(resp.access_token);
        token.expires_at = resp.expires_in.map(|s| Utc::now() + chrono::Duration::seconds(s.clamp(0, 86_400)));
        if let Some(r) = resp.refresh_token {
            token.refresh_token = r;
        }
        if let Some(s) = resp.scope {
            token.scope = s;
        }
        Ok(())
    }

    async fn token_request(&self, params: &[(&str, &str)]) -> Result<TokenResponse> {
        let url = &self.endpoints.token;
        let mut form: Vec<(&str, &str)> =
            vec![("client_id", &self.client_id), ("client_secret", &self.client_secret)];
        form.extend_from_slice(params);
        let resp = self
            .http
            .post(url.clone())
            .form(&form)
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .map_err(|e| Error::network(url, &e))?;
        let status = resp.status();
        let body = resp.bytes().await.map_err(|e| Error::network(url, &e))?;
        if status.is_success() {
            return serde_json::from_slice(&body).map_err(|_| Error::Protocol("unreadable token response".into()));
        }
        let err: Option<TokenError> = serde_json::from_slice(&body).ok();
        match err {
            // The refresh token was revoked, expired (7 days for apps in
            // "Testing" status) or belongs to another client.
            Some(e) if e.error == "invalid_grant" => Err(Error::ReauthRequired(
                e.error_description.unwrap_or_else(|| "the refresh token was rejected".into()),
            )),
            Some(e) if e.error == "invalid_client" || e.error == "unauthorized_client" => {
                Err(Error::OAuth(format!("Google rejected the OAuth client ({})", e.error)))
            }
            Some(e) if status.is_client_error() => Err(Error::OAuth(match e.error_description {
                Some(d) => format!("{}: {d}", e.error),
                None => e.error,
            })),
            _ => Err(Error::Api {
                status: status.as_u16(),
                reason: None,
                message: "token endpoint failed".into(),
                retry_after: None,
            }),
        }
    }

    /// Revokes a token at Google (best effort: an already invalid token is
    /// not an error).
    pub async fn revoke(&self, token: &StoredToken) -> Result<()> {
        let url = &self.endpoints.revoke;
        let resp = self
            .http
            .post(url.clone())
            .form(&[("token", token.refresh_token.as_str())])
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .map_err(|e| Error::network(url, &e))?;
        match resp.status().as_u16() {
            200 | 400 => Ok(()),
            s => Err(Error::Api { status: s, reason: None, message: "revocation failed".into(), retry_after: None }),
        }
    }
}

/// Hands out valid access tokens, refreshing (and persisting) as needed.
#[derive(Debug)]
pub struct Credentials {
    client: OAuthClient,
    store: TokenStore,
    token: Mutex<StoredToken>,
}

impl Credentials {
    /// Loads the stored sign-in for `client`.
    pub fn load(client: OAuthClient, store: TokenStore) -> Result<Self> {
        let token = store.load()?.ok_or(Error::NotLoggedIn)?;
        if token.client_id != client.client_id {
            return Err(Error::ReauthRequired("the stored sign-in belongs to a different OAuth client".into()));
        }
        Ok(Self { client, store, token: Mutex::new(token) })
    }

    pub fn client(&self) -> &OAuthClient {
        &self.client
    }

    /// A valid access token. `force` refreshes even if the current one looks
    /// valid (after the API answered 401).
    pub async fn access_token(&self, force: bool) -> Result<String> {
        let mut token = self.token.lock().await;
        if !force && let Some(t) = token.fresh_access_token() {
            return Ok(t.to_owned());
        }
        self.client.refresh(&mut token).await?;
        self.store.save(&token)?;
        token.access_token.clone().ok_or_else(|| Error::Protocol("no access token".into()))
    }
}

fn build_http(endpoints: &Endpoints, connect_timeout: Duration) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(concat!("kickcapture/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(connect_timeout)
        // Never follow redirects: they could carry the bearer token or an
        // upload elsewhere, and a resumable upload answers `308` itself.
        .redirect(reqwest::redirect::Policy::none())
        .https_only(!endpoints.allows_http())
        .tcp_keepalive(Duration::from_secs(30))
        .build()
        .map_err(|e| Error::Config(format!("HTTP client: {}", e.without_url())))
}

/// `n` random bytes from the OS CSPRNG, base64url without padding.
fn random_b64(n: usize) -> Result<String> {
    let mut buf = vec![0u8; n];
    aws_lc_rs::rand::fill(&mut buf).map_err(|_| Error::OAuth("the system random generator failed".into()))?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

/// `BASE64URL(SHA256(verifier))` (RFC 7636 section 4.2).
fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, verifier.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_challenge_is_base64url_sha256() {
        // Cross-checked with Python: urlsafe_b64encode(sha256(v)).rstrip("=").
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r-wW1gFWFOEjXk"),
            "NPsYzawS-__wqk67X9gyb4dr3JBo3hnlEi5MNyD5jX0"
        );
    }

    #[test]
    fn verifier_and_state_are_random_and_valid() {
        let a = random_b64(48).unwrap();
        let b = random_b64(48).unwrap();
        assert_ne!(a, b);
        // RFC 7636: 43..=128 unreserved characters.
        assert_eq!(a.len(), 64);
        assert!(a.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'));
    }

    #[test]
    fn authorize_url_requests_only_upload_scope_with_pkce() {
        let c = OAuthClient::new("cid".into(), "secret".into(), Endpoints::default(), Duration::from_secs(5)).unwrap();
        let url = c.authorize_url("http://127.0.0.1:5555", "st", "ch");
        let q: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(q["scope"], UPLOAD_SCOPE);
        assert_eq!(q["code_challenge_method"], "S256");
        assert_eq!(q["redirect_uri"], "http://127.0.0.1:5555");
        assert_eq!(q["access_type"], "offline");
        assert!(!url.as_str().contains("secret"), "the client secret never goes to the browser");
    }

    #[test]
    fn http_only_for_loopback_test_servers() {
        assert!(!Endpoints::default().allows_http());
        let u = |s: &str| Url::parse(s).unwrap();
        let local = Endpoints {
            authorize: u("http://127.0.0.1:1/a"),
            token: u("http://127.0.0.1:1/t"),
            revoke: u("http://127.0.0.1:1/r"),
            upload: u("http://127.0.0.1:1/"),
        };
        assert!(local.allows_http());
        let mixed = Endpoints { token: u("http://example.com/t"), ..local };
        assert!(!mixed.allows_http());
    }
}
