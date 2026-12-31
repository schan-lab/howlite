mod sync;
mod vault;

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use sync::{Report, Service, SyncError};
use tauri::{AppHandle, Manager, State};
use vault::{Note, Result, Vault, VaultError, WriteOutcome};

#[derive(Default)]
struct Current(Mutex<Option<Arc<Vault>>>);

impl Current {
    fn lock(&self) -> MutexGuard<'_, Option<Arc<Vault>>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The open vault. Callers keep it even if the user switches to another one meanwhile.
    fn get(&self) -> Result<Arc<Vault>> {
        self.lock().clone().ok_or(VaultError::NoVault)
    }

    fn set(&self, vault: Vault) -> String {
        let root = vault.root().display().to_string();
        *self.lock() = Some(Arc::new(vault));
        root
    }
}

fn tauri_err(e: tauri::Error) -> VaultError {
    VaultError::Io(e.to_string())
}

#[cfg(desktop)]
mod location {
    use super::*;
    use serde::{Deserialize, Serialize};
    use std::fs;

    #[derive(Serialize, Deserialize)]
    struct Settings {
        vault: PathBuf,
    }

    fn settings_path(app: &AppHandle) -> Result<PathBuf> {
        Ok(app.path().app_config_dir().map_err(tauri_err)?.join("settings.json"))
    }

    pub fn load(app: &AppHandle) -> Result<Option<PathBuf>> {
        let Ok(raw) = fs::read(settings_path(app)?) else { return Ok(None) };
        Ok(serde_json::from_slice::<Settings>(&raw).ok().map(|s| s.vault))
    }

    pub fn save(app: &AppHandle, vault: PathBuf) -> Result<()> {
        let path = settings_path(app)?;
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let json = serde_json::to_vec(&Settings { vault }).map_err(|e| VaultError::Io(e.to_string()))?;
        Ok(fs::write(path, json)?)
    }
}

#[cfg(mobile)]
mod location {
    use super::*;

    /// Mobile has no plain folder paths to pick from, so notes live in app storage.
    pub fn load(app: &AppHandle) -> Result<Option<PathBuf>> {
        let dir = app.path().app_data_dir().map_err(tauri_err)?.join("vault");
        std::fs::create_dir_all(&dir)?;
        Ok(Some(dir))
    }
}

/// Reopens the last vault. `None` means the user has to pick one.
#[tauri::command(async)]
fn restore_vault(app: AppHandle, current: State<Current>) -> Result<Option<String>> {
    let Some(path) = location::load(&app)? else { return Ok(None) };
    // A moved or unmounted folder should lead to the picker, not a dead end.
    Ok(Vault::open(&path).ok().map(|v| current.set(v)))
}

/// Asks for a folder. `None` means the dialog was cancelled.
#[cfg(desktop)]
#[tauri::command(async)]
fn pick_vault(app: AppHandle, current: State<Current>) -> Result<Option<String>> {
    use tauri_plugin_dialog::DialogExt;
    let Some(picked) = app.dialog().file().blocking_pick_folder() else { return Ok(None) };
    let path = picked.into_path().map_err(|e| VaultError::Io(e.to_string()))?;
    let vault = Vault::open(&path)?;
    location::save(&app, vault.root().to_path_buf())?;
    Ok(Some(current.set(vault)))
}

#[cfg(mobile)]
#[tauri::command(async)]
fn pick_vault() -> Result<Option<String>> {
    Ok(None)
}

#[tauri::command(async)]
fn list_notes(current: State<Current>) -> Result<Vec<String>> {
    current.get()?.list()
}

#[tauri::command(async)]
fn read_note(current: State<Current>, path: String) -> Result<Note> {
    current.get()?.read(&path)
}

#[tauri::command(async)]
fn write_note(
    current: State<Current>,
    path: String,
    content: String,
    expected: String,
) -> Result<WriteOutcome> {
    current.get()?.write(&path, content.as_bytes(), &expected)
}

#[tauri::command(async)]
fn create_note(current: State<Current>, path: String, content: String) -> Result<String> {
    current.get()?.create(&path, content.as_bytes())
}

type SyncResult<T> = std::result::Result<T, SyncError>;

#[tauri::command]
async fn sync_info(
    app: AppHandle,
    current: State<'_, Current>,
    service: State<'_, Service>,
) -> SyncResult<sync::Info> {
    service.info(&app, current.get().ok()).await
}

#[tauri::command]
async fn start_login(service: State<'_, Service>) -> SyncResult<String> {
    service.start_login().await
}

#[tauri::command(async)]
fn open_login_page(app: AppHandle, service: State<Service>) -> SyncResult<()> {
    use tauri_plugin_opener::OpenerExt;
    let Some(url) = service.login_page() else { return Err(SyncError::Auth) };
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|e| SyncError::Local { message: e.to_string() })
}

#[tauri::command]
async fn finish_login(app: AppHandle, service: State<'_, Service>) -> SyncResult<()> {
    service.finish_login(&app).await
}

#[tauri::command]
async fn logout(app: AppHandle, service: State<'_, Service>) -> SyncResult<()> {
    service.logout(&app).await
}

#[tauri::command]
async fn list_repos(app: AppHandle, service: State<'_, Service>) -> SyncResult<Vec<String>> {
    service.repos(&app).await
}

#[tauri::command]
async fn connect_repo(
    app: AppHandle,
    current: State<'_, Current>,
    service: State<'_, Service>,
    name: String,
) -> SyncResult<()> {
    let vault = current.get()?;
    service.connect(&app, &vault, &name).await
}

#[tauri::command]
async fn disconnect_repo(
    app: AppHandle,
    current: State<'_, Current>,
    service: State<'_, Service>,
) -> SyncResult<()> {
    let vault = current.get()?;
    service.disconnect(&app, &vault).await
}

#[tauri::command]
async fn sync_now(
    app: AppHandle,
    current: State<'_, Current>,
    service: State<'_, Service>,
    allow_deletions: bool,
    today: String,
) -> SyncResult<Option<Report>> {
    let vault = current.get()?;
    service.run(&app, &vault, allow_deletions, &today).await
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default()
        .manage(Current::default())
        .manage(Service::default())
        .plugin(tauri_plugin_opener::init());
    #[cfg(desktop)]
    let builder = builder.plugin(tauri_plugin_dialog::init());
    builder
        .invoke_handler(tauri::generate_handler![
            restore_vault,
            pick_vault,
            list_notes,
            read_note,
            write_note,
            create_note,
            sync_info,
            start_login,
            open_login_page,
            finish_login,
            logout,
            list_repos,
            connect_repo,
            disconnect_repo,
            sync_now
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
