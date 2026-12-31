//! Signing in with GitHub's device flow, and keeping the tokens fresh and stored.

use super::engine::{Result, SyncError};
use super::github::{Api, User, http, offline};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Identifies the GitHub App. Not a secret: the device flow does not use one.
pub const CLIENT_ID: &str = "Iv23liRCwE25rmETwUYc";
pub const WEB: &str = "https://github.com";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Account {
    pub user: User,
    pub access_token: String,
    pub refresh_token: Option<String>,
    /// Unix seconds.
    pub expires_at: Option<u64>,
}

impl Account {
    fn is_expiring(&self) -> bool {
        self.expires_at.is_some_and(|t| t < now() + 300)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct DeviceCode {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval: u64,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

async fn post(web: &str, path: &str, form: &[(&str, &str)]) -> Result<Value> {
    http()
        .post(format!("{web}{path}"))
        .header("accept", "application/json")
        .form(form)
        .send()
        .await
        .map_err(offline)?
        .json()
        .await
        .map_err(offline)
}

fn failure(answer: &Value) -> SyncError {
    let code = answer["error"].as_str().unwrap_or("unexpected answer");
    SyncError::Remote { message: format!("login: {code}") }
}

pub async fn request_code(web: &str) -> Result<DeviceCode> {
    let answer = post(web, "/login/device/code", &[("client_id", CLIENT_ID)]).await?;
    serde_json::from_value(answer.clone()).map_err(|_| failure(&answer))
}

struct Tokens {
    access: String,
    refresh: Option<String>,
    expires_at: Option<u64>,
}

fn tokens(answer: &Value) -> Option<Tokens> {
    Some(Tokens {
        access: answer["access_token"].as_str()?.into(),
        refresh: answer["refresh_token"].as_str().map(String::from),
        expires_at: answer["expires_in"].as_u64().map(|s| now() + s),
    })
}

/// Waits until the user has entered the code on GitHub.
pub async fn wait_for_user(web: &str, api: &str, code: &DeviceCode) -> Result<Account> {
    let deadline = now() + code.expires_in;
    let mut interval = code.interval;
    while now() < deadline {
        tokio::time::sleep(Duration::from_secs(interval)).await;
        let form = [
            ("client_id", CLIENT_ID),
            ("device_code", &code.device_code),
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
        ];
        let answer = match post(web, "/login/oauth/access_token", &form).await {
            Ok(answer) => answer,
            // Phones drop connections while the browser is in front.
            Err(SyncError::Offline { .. }) => continue,
            Err(e) => return Err(e),
        };
        if let Some(t) = tokens(&answer) {
            let user = Api::new(api, &t.access).user().await?;
            return Ok(Account {
                user,
                access_token: t.access,
                refresh_token: t.refresh,
                expires_at: t.expires_at,
            });
        }
        match answer["error"].as_str() {
            Some("authorization_pending") => {}
            Some("slow_down") => interval = answer["interval"].as_u64().unwrap_or(interval + 5),
            _ => return Err(failure(&answer)),
        }
    }
    Err(SyncError::Remote { message: "login: expired_token".into() })
}

/// Returns a renewed account if the token is about to expire. The old refresh token stops
/// working at that moment, so the caller must store the result before using it, and must
/// not run this twice at once.
pub async fn renew(web: &str, account: &Account) -> Result<Option<Account>> {
    if !account.is_expiring() {
        return Ok(None);
    }
    let refresh = account.refresh_token.as_deref().ok_or(SyncError::Auth)?;
    let form =
        [("client_id", CLIENT_ID), ("grant_type", "refresh_token"), ("refresh_token", refresh)];
    let answer = post(web, "/login/oauth/access_token", &form).await?;
    match tokens(&answer) {
        Some(t) => Ok(Some(Account {
            user: account.user.clone(),
            access_token: t.access,
            refresh_token: t.refresh,
            expires_at: t.expires_at,
        })),
        None if answer["error"] == "bad_refresh_token" => Err(SyncError::Auth),
        None => Err(failure(&answer)),
    }
}

/// The system keychain, or app-private storage on Android, which other apps cannot read.
pub mod store {
    use super::*;
    use std::path::Path;

    fn local(e: impl std::fmt::Display) -> SyncError {
        SyncError::Local { message: format!("credential storage: {e}") }
    }

    #[cfg(not(target_os = "android"))]
    fn entry() -> Result<keyring::Entry> {
        keyring::Entry::new("io.github.schanlab.howlite", "github").map_err(local)
    }

    #[cfg(not(target_os = "android"))]
    pub fn load(_data: &Path) -> Result<Option<Account>> {
        match entry()?.get_password() {
            Ok(json) => Ok(serde_json::from_str(&json).ok()),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(local(e)),
        }
    }

    #[cfg(not(target_os = "android"))]
    pub fn save(_data: &Path, account: Option<&Account>) -> Result<()> {
        match account {
            Some(a) => entry()?
                .set_password(&serde_json::to_string(a).map_err(local)?)
                .map_err(local),
            None => match entry()?.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(e) => Err(local(e)),
            },
        }
    }

    #[cfg(target_os = "android")]
    pub fn load(data: &Path) -> Result<Option<Account>> {
        let Ok(json) = std::fs::read(data.join("account.json")) else { return Ok(None) };
        Ok(serde_json::from_slice(&json).ok())
    }

    #[cfg(target_os = "android")]
    pub fn save(data: &Path, account: Option<&Account>) -> Result<()> {
        let file = data.join("account.json");
        match account {
            Some(a) => {
                super::super::write_atomically(&file, &serde_json::to_vec(a).map_err(local)?)
            }
            None if file.exists() => std::fs::remove_file(file).map_err(local),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn account(expires_at: Option<u64>) -> Account {
        Account {
            user: User { login: "me".into(), id: 7 },
            access_token: "old".into(),
            refresh_token: Some("r1".into()),
            expires_at,
        }
    }

    async fn token_server(answers: Vec<Value>) -> MockServer {
        let server = MockServer::start().await;
        for answer in answers {
            Mock::given(method("POST"))
                .and(path("/login/oauth/access_token"))
                .respond_with(ResponseTemplate::new(200).set_body_json(answer))
                .up_to_n_times(1)
                .mount(&server)
                .await;
        }
        server
    }

    #[tokio::test]
    async fn waits_through_pending_answers() {
        let server = token_server(vec![
            json!({ "error": "authorization_pending" }),
            json!({ "access_token": "a", "refresh_token": "r", "expires_in": 28800 }),
        ])
        .await;
        Mock::given(method("GET"))
            .and(path("/user"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "login": "me", "id": 7 })))
            .mount(&server)
            .await;
        let code = DeviceCode {
            device_code: "d".into(),
            user_code: "U".into(),
            verification_uri: String::new(),
            expires_in: 60,
            interval: 0,
        };
        let account = wait_for_user(&server.uri(), &server.uri(), &code).await.unwrap();
        assert_eq!(account.user.login, "me");
        assert_eq!(account.refresh_token.as_deref(), Some("r"));
        assert!(!account.is_expiring());
    }

    #[tokio::test]
    async fn renews_only_expiring_tokens_and_takes_the_new_refresh_token() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(body_string_contains("refresh_token=r1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({ "access_token": "new", "refresh_token": "r2", "expires_in": 28800 }),
            ))
            .expect(1)
            .mount(&server)
            .await;
        for fresh in [None, Some(now() + 3600)] {
            assert!(renew(&server.uri(), &account(fresh)).await.unwrap().is_none());
        }
        let renewed = renew(&server.uri(), &account(Some(now()))).await.unwrap().unwrap();
        assert_eq!(renewed.access_token, "new");
        assert_eq!(renewed.refresh_token.as_deref(), Some("r2"));
    }

    #[tokio::test]
    async fn a_dead_refresh_token_asks_for_a_new_login() {
        let server = token_server(vec![json!({ "error": "bad_refresh_token" })]).await;
        assert_eq!(renew(&server.uri(), &account(Some(0))).await.unwrap_err(), SyncError::Auth);
    }
}
