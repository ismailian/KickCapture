//! The stored YouTube sign-in: a long-lived refresh token plus the current
//! short-lived access token.

use std::{
    fmt,
    path::{Path, PathBuf},
};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{Error, Result, secure_fs::write_private};

pub const TOKEN_FILE: &str = "youtube_token.json";

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredToken {
    /// The OAuth client the token was issued to; a token never works with
    /// another client.
    pub client_id: String,
    pub refresh_token: String,
    #[serde(default)]
    pub access_token: Option<String>,
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub scope: String,
    pub created_at: DateTime<Utc>,
}

impl StoredToken {
    /// The access token if it stays valid for at least another minute.
    pub fn fresh_access_token(&self) -> Option<&str> {
        let exp = self.expires_at?;
        (exp - Utc::now() > chrono::Duration::seconds(60)).then_some(self.access_token.as_deref()?)
    }
}

impl fmt::Debug for StoredToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredToken")
            .field("client_id", &self.client_id)
            .field("refresh_token", &"<redacted>")
            .field("access_token", &self.access_token.as_ref().map(|_| "<redacted>"))
            .field("expires_at", &self.expires_at)
            .field("scope", &self.scope)
            .finish()
    }
}

/// `youtube_token.json` next to the configuration file.
#[derive(Debug, Clone)]
pub struct TokenStore {
    path: PathBuf,
}

impl TokenStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// The token file in `config_dir`.
    pub fn in_dir(config_dir: &Path) -> Self {
        Self::new(config_dir.join(TOKEN_FILE))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> Result<Option<StoredToken>> {
        let bytes = match std::fs::read(&self.path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(Error::io(format!("reading {}", self.path.display()), e)),
        };
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|_| Error::ReauthRequired(format!("{} is damaged", self.path.display())))
    }

    pub fn save(&self, token: &StoredToken) -> Result<()> {
        let json = serde_json::to_vec_pretty(token).map_err(|e| Error::Config(e.to_string()))?;
        write_private(&self.path, &json)
    }

    /// Removes the token file. `Ok(false)` if there was none.
    pub fn delete(&self) -> Result<bool> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(Error::io(format!("deleting {}", self.path.display()), e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token() -> StoredToken {
        StoredToken {
            client_id: "cid".into(),
            refresh_token: "1//refresh-secret".into(),
            access_token: Some("ya29.access-secret".into()),
            expires_at: Some(Utc::now() + chrono::Duration::minutes(30)),
            scope: crate::UPLOAD_SCOPE.into(),
            created_at: Utc::now(),
        }
    }

    #[test]
    fn round_trips_and_deletes() {
        let dir = tempfile::tempdir().unwrap();
        let store = TokenStore::in_dir(dir.path());
        assert!(store.load().unwrap().is_none());
        let t = token();
        store.save(&t).unwrap();
        assert_eq!(store.load().unwrap().unwrap(), t);
        assert!(store.delete().unwrap());
        assert!(!store.delete().unwrap());
    }

    #[test]
    fn debug_output_hides_secrets() {
        let shown = format!("{:?}", token());
        assert!(!shown.contains("secret"), "{shown}");
    }

    #[test]
    fn access_token_freshness() {
        let mut t = token();
        assert!(t.fresh_access_token().is_some());
        t.expires_at = Some(Utc::now() + chrono::Duration::seconds(30));
        assert!(t.fresh_access_token().is_none());
        t.expires_at = None;
        assert!(t.fresh_access_token().is_none());
    }

    #[test]
    fn damaged_file_asks_for_login() {
        let dir = tempfile::tempdir().unwrap();
        let store = TokenStore::in_dir(dir.path());
        std::fs::write(store.path(), b"{not json").unwrap();
        assert!(matches!(store.load(), Err(Error::ReauthRequired(_))));
    }
}
