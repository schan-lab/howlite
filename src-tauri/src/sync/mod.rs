//! Connects a vault to a GitHub repository and exposes that to the UI.

mod auth;
mod engine;
mod github;
#[cfg(test)]
mod simulation;

use crate::vault::{Vault, hash};
use auth::{Account, DeviceCode, store};
pub use engine::{Report, SyncError};
use engine::{Host, Result, State};
use github::{Api, GitHub, Repo};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Manager};

fn local(e: impl std::fmt::Display) -> SyncError {
    SyncError::Local { message: e.to_string() }
}

fn write_atomically(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().ok_or_else(|| local("no parent folder"))?;
    std::fs::create_dir_all(dir).map_err(local)?;
    // Readable by the owner only, which is what tempfile does by default.
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(local)?;
    tmp.write_all(bytes).map_err(local)?;
    tmp.as_file().sync_all().map_err(local)?;
    tmp.persist(path).map_err(local)?;
    Ok(())
}

/// Which repository a vault belongs to, and how far they have been synced.
#[derive(Serialize, Deserialize)]
struct Link {
    repo: Repo,
    state: State,
}

struct LinkFile(PathBuf);

impl LinkFile {
    /// Kept outside the vault, so copying a vault never copies a wrong sync state.
    fn of(data: &Path, vault: &Vault) -> Self {
        let id = hash(vault.root().as_os_str().as_encoded_bytes());
        LinkFile(data.join("sync").join(format!("{id}.json")))
    }

    /// A damaged file counts as "not connected": connecting again deletes nothing.
    fn load(&self) -> Option<Link> {
        serde_json::from_slice(&std::fs::read(&self.0).ok()?).ok()
    }

    fn save(&self, link: &Link) -> Result<()> {
        write_atomically(&self.0, &serde_json::to_vec(link).map_err(local)?)
    }

    fn remove(&self) -> Result<()> {
        match std::fs::remove_file(&self.0) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(local(e)),
            _ => Ok(()),
        }
    }
}

struct Saver<'a> {
    file: &'a LinkFile,
    repo: &'a Repo,
}

impl Host for Saver<'_> {
    fn save(&self, state: &State) -> Result<()> {
        self.file.save(&Link { repo: self.repo.clone(), state: state.clone() })
    }
}

#[derive(Default)]
enum Login {
    #[default]
    NotLoaded,
    Out,
    In(Account),
}

#[derive(Default)]
pub struct Service {
    /// Locked while renewing, because a refresh token works only once.
    login: tokio::sync::Mutex<Login>,
    /// One round, connect or disconnect at a time.
    round: tokio::sync::Mutex<()>,
    code: Mutex<Option<DeviceCode>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Info {
    /// False until the app is registered with GitHub.
    available: bool,
    login: Option<String>,
    repo: Option<String>,
}

fn data_dir(app: &AppHandle) -> Result<PathBuf> {
    app.path().app_data_dir().map_err(local)
}

/// Keychains may block, for example while asking the user to unlock them.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tauri::async_runtime::spawn_blocking(f).await.map_err(local)?
}

impl Service {
    async fn stored(&self, data: PathBuf) -> Result<tokio::sync::MutexGuard<'_, Login>> {
        let mut login = self.login.lock().await;
        if matches!(*login, Login::NotLoaded) {
            *login = blocking(move || store::load(&data)).await?.map_or(Login::Out, Login::In);
        }
        Ok(login)
    }

    /// The account with a token that is valid for the next few minutes.
    async fn account(&self, data: PathBuf) -> Result<Account> {
        let mut login = self.stored(data.clone()).await?;
        let Login::In(account) = &*login else { return Err(SyncError::Auth) };
        if let Some(renewed) = auth::renew(auth::WEB, account).await? {
            *login = Login::In(renewed.clone());
            blocking(move || store::save(&data, Some(&renewed))).await?;
        }
        match &*login {
            Login::In(account) => Ok(account.clone()),
            _ => Err(SyncError::Auth),
        }
    }

    pub async fn info(&self, app: &AppHandle, vault: Option<Arc<Vault>>) -> Result<Info> {
        let data = data_dir(app)?;
        let link = vault.and_then(|v| LinkFile::of(&data, &v).load());
        let login = match &*self.stored(data).await? {
            Login::In(account) => Some(account.user.login.clone()),
            _ => None,
        };
        Ok(Info {
            available: !auth::CLIENT_ID.is_empty(),
            login,
            repo: link.map(|l| l.repo.full_name),
        })
    }

    /// Returns the code the user has to type on GitHub.
    pub async fn start_login(&self) -> Result<String> {
        let code = auth::request_code(auth::WEB).await?;
        let shown = code.user_code.clone();
        *self.code.lock().unwrap() = Some(code);
        Ok(shown)
    }

    pub fn login_page(&self) -> Option<String> {
        self.code.lock().unwrap().as_ref().map(|c| c.verification_uri.clone())
    }

    pub async fn finish_login(&self, app: &AppHandle) -> Result<()> {
        let code = self.code.lock().unwrap().clone().ok_or(SyncError::Auth)?;
        let account = auth::wait_for_user(auth::WEB, github::API, &code).await?;
        let data = data_dir(app)?;
        *self.login.lock().await = Login::In(account.clone());
        blocking(move || store::save(&data, Some(&account))).await
    }

    pub async fn logout(&self, app: &AppHandle) -> Result<()> {
        let data = data_dir(app)?;
        *self.login.lock().await = Login::Out;
        blocking(move || store::save(&data, None)).await
    }

    pub async fn repos(&self, app: &AppHandle) -> Result<Vec<String>> {
        let account = self.account(data_dir(app)?).await?;
        let repos = Api::new(github::API, &account.access_token).repos().await?;
        Ok(repos.into_iter().map(|r| r.full_name).collect())
    }

    pub async fn connect(&self, app: &AppHandle, vault: &Vault, name: &str) -> Result<()> {
        refuse_git_checkout(vault)?;
        let _round = self.round.lock().await;
        let data = data_dir(app)?;
        let account = self.account(data.clone()).await?;
        let repo = Api::new(github::API, &account.access_token)
            .repos()
            .await?
            .into_iter()
            .find(|r| r.full_name == name)
            .ok_or_else(|| SyncError::Remote { message: "repository not available".into() })?;
        LinkFile::of(&data, vault).save(&Link { repo, state: State::default() })
    }

    pub async fn disconnect(&self, app: &AppHandle, vault: &Vault) -> Result<()> {
        let _round = self.round.lock().await;
        LinkFile::of(&data_dir(app)?, vault).remove()
    }

    /// Runs one round. `None` if this vault is not connected.
    pub async fn run(
        &self,
        app: &AppHandle,
        vault: &Vault,
        allow_deletions: bool,
        today: &str,
    ) -> Result<Option<Report>> {
        if today.len() != 10 || !today.bytes().all(|b| b.is_ascii_digit() || b == b'-') {
            return Err(local("bad date"));
        }
        let _round = self.round.lock().await;
        let data = data_dir(app)?;
        let file = LinkFile::of(&data, vault);
        let Some(Link { repo, mut state }) = file.load() else { return Ok(None) };
        refuse_git_checkout(vault)?;
        let account = self.account(data).await?;
        let github = GitHub {
            api: Api::new(github::API, &account.access_token),
            repo: repo.clone(),
            user: account.user,
        };
        let saver = Saver { file: &file, repo: &repo };
        engine::sync(vault, &github, &saver, &mut state, allow_deletions, today).await.map(Some)
    }
}

/// We commit through the API, which a checkout's own index would not notice. Its next
/// commit would then undo changes from other devices.
fn refuse_git_checkout(vault: &Vault) -> Result<()> {
    if vault.root().join(".git").exists() {
        return Err(SyncError::GitCheckout);
    }
    Ok(())
}
