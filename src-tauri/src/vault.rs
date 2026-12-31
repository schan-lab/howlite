//! Vault file access. Deliberately free of Tauri types so it can be unit tested.
//!
//! Every path crossing this boundary is vault-relative and `/`-separated.

use serde::Serialize;
use sha1::{Digest, Sha1};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

#[derive(Debug, Serialize)]
#[serde(tag = "kind", content = "message", rename_all = "camelCase")]
pub enum VaultError {
    NoVault,
    InvalidPath(String),
    NotFound(String),
    AlreadyExists(String),
    NotUtf8(String),
    Io(String),
}

impl From<io::Error> for VaultError {
    fn from(e: io::Error) -> Self {
        VaultError::Io(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, VaultError>;

#[derive(Debug, Serialize)]
pub struct Note {
    pub content: String,
    pub hash: String,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum WriteOutcome {
    Saved { hash: String },
    /// The file on disk is not the version the editor started from.
    Conflict,
}

pub struct Vault {
    root: PathBuf,
    /// Makes "check the hash, then replace" atomic between the editor and sync.
    writes: Mutex<()>,
}

/// Git's blob ID, so local notes compare directly with what GitHub reports.
pub fn hash(bytes: &[u8]) -> String {
    let mut sha = Sha1::new();
    sha.update(format!("blob {}\0", bytes.len()));
    sha.update(bytes);
    sha.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Whether a repository path is a note this app manages. Matches what `list` shows.
pub fn is_note_path(rel: &str) -> bool {
    rel.split('/').all(|part| !part.is_empty() && !part.starts_with('.'))
        && rel.split('/').next_back().is_some_and(is_markdown)
}

/// Whether this OS can store the path under exactly this name.
pub fn is_storable(rel: &str) -> bool {
    !cfg!(windows) || rel.split('/').all(is_portable_name)
}

fn is_markdown(name: &str) -> bool {
    name.len() > 3 && name.to_ascii_lowercase().ends_with(".md")
}

/// Names that cannot exist on every OS we target would break checkouts there.
fn is_portable_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.ends_with(|c: char| c.is_ascii_digit() && c != '0'));
    !reserved
        && !name.ends_with(['.', ' '])
        && !name.chars().any(|c| c.is_control() || r#"<>:"\|?*"#.contains(c))
}

impl Vault {
    pub fn open(root: &Path) -> Result<Self> {
        let root = root.canonicalize()?;
        if !root.is_dir() {
            return Err(VaultError::InvalidPath(root.display().to_string()));
        }
        Ok(Self { root, writes: Mutex::new(()) })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// All notes, sorted. Hidden entries and symlinks are skipped.
    pub fn list(&self) -> Result<Vec<String>> {
        // One unreadable subfolder must not hide the rest of the vault.
        self.walk(false)
    }

    /// Every note with its blob ID. Fails rather than leave anything out, because sync
    /// would take a missing note for a deleted one.
    pub fn scan(&self) -> Result<BTreeMap<String, String>> {
        let mut found = BTreeMap::new();
        for rel in self.walk(true)? {
            match self.read_bytes(&rel) {
                Ok(bytes) => found.insert(rel, hash(&bytes)),
                Err(VaultError::NotFound(_)) => None, // deleted while scanning
                Err(e) => return Err(e),
            };
        }
        Ok(found)
    }

    /// True only if the OS positively reports that nothing exists at this path.
    pub fn is_gone(&self, rel: &str) -> bool {
        self.root.is_dir()
            && fs::symlink_metadata(self.root.join(rel)).is_err_and(|e| {
                matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory)
            })
    }

    fn walk(&self, strict: bool) -> Result<Vec<String>> {
        let mut notes = Vec::new();
        let mut pending = vec![(self.root.clone(), String::new())];
        while let Some((dir, prefix)) = pending.pop() {
            let entries = match fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(_) if !strict && dir != self.root => continue,
                Err(e) => return Err(e.into()),
            };
            for entry in entries {
                let entry = entry?;
                let Ok(name) = entry.file_name().into_string() else { continue };
                if name.starts_with('.') {
                    continue;
                }
                let kind = entry.file_type()?;
                if kind.is_dir() {
                    pending.push((entry.path(), format!("{prefix}{name}/")));
                } else if kind.is_file() && is_markdown(&name) {
                    notes.push(format!("{prefix}{name}"));
                }
            }
        }
        notes.sort();
        Ok(notes)
    }

    pub fn read(&self, rel: &str) -> Result<Note> {
        let bytes = self.read_bytes(rel)?;
        let hash = hash(&bytes);
        // Never decode lossily: saving the result would destroy the original.
        let content = String::from_utf8(bytes).map_err(|_| VaultError::NotUtf8(rel.into()))?;
        Ok(Note { content, hash })
    }

    pub fn read_bytes(&self, rel: &str) -> Result<Vec<u8>> {
        fs::read(self.resolve(rel)?).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => VaultError::NotFound(rel.into()),
            _ => e.into(),
        })
    }

    /// Replaces a note only if it still has the content identified by `expected`.
    pub fn write(&self, rel: &str, content: &[u8], expected: &str) -> Result<WriteOutcome> {
        let _guard = self.lock();
        let path = self.resolve(rel)?;
        let new_hash = hash(content);
        let current = match self.read_bytes(rel) {
            Ok(bytes) => hash(&bytes),
            Err(VaultError::NotFound(_)) => return Ok(WriteOutcome::Conflict),
            Err(e) => return Err(e),
        };
        if current == new_hash {
            return Ok(WriteOutcome::Saved { hash: new_hash });
        }
        if current != expected {
            return Ok(WriteOutcome::Conflict);
        }
        let tmp = self.staged(&path, content, Some(fs::metadata(&path)?.permissions()))?;
        tmp.persist(&path).map_err(|e| e.error)?;
        Ok(WriteOutcome::Saved { hash: new_hash })
    }

    /// Creates a note the user named, never overwriting an existing one.
    pub fn create(&self, rel: &str, content: &[u8]) -> Result<String> {
        if !rel.split('/').all(is_portable_name) {
            return Err(VaultError::InvalidPath(rel.into()));
        }
        self.create_from_sync(rel, content)
    }

    /// Like `create`, but accepts any name this OS can store.
    pub fn create_from_sync(&self, rel: &str, content: &[u8]) -> Result<String> {
        let _guard = self.lock();
        let path = self.resolve(rel)?;
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = self.staged(&path, content, None)?;
        tmp.persist_noclobber(&path).map_err(|e| match e.error.kind() {
            io::ErrorKind::AlreadyExists => VaultError::AlreadyExists(rel.into()),
            _ => e.error.into(),
        })?;
        Ok(hash(content))
    }

    /// Deletes a note only if it still has the expected content. Returns false otherwise.
    pub fn delete(&self, rel: &str, expected: &str) -> Result<bool> {
        let _guard = self.lock();
        let path = self.resolve(rel)?;
        match self.read_bytes(rel) {
            Ok(bytes) if hash(&bytes) == expected => fs::remove_file(&path)?,
            Ok(_) => return Ok(false),
            Err(VaultError::NotFound(_)) => return Ok(true),
            Err(e) => return Err(e),
        }
        // Git has no empty folders, so drop the ones this leaves behind.
        for dir in path.ancestors().skip(1).take_while(|d| *d != self.root) {
            if fs::remove_dir(dir).is_err() {
                break;
            }
        }
        Ok(true)
    }

    fn lock(&self) -> MutexGuard<'_, ()> {
        self.writes.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Writes next to the target; renaming it into place then leaves the old note or the
    /// complete new one, never half of one, even after a crash.
    fn staged(
        &self,
        path: &Path,
        content: &[u8],
        permissions: Option<fs::Permissions>,
    ) -> Result<tempfile::NamedTempFile> {
        let dir = path.parent().unwrap_or(&self.root);
        let mut builder = tempfile::Builder::new();
        builder.prefix(".howlite-");
        #[cfg(unix)]
        let new_file = std::os::unix::fs::PermissionsExt::from_mode(0o666); // minus the umask
        #[cfg(unix)]
        builder.permissions(new_file);
        let mut tmp = builder.tempfile_in(dir)?;
        tmp.write_all(content)?;
        if let Some(permissions) = permissions {
            tmp.as_file().set_permissions(permissions)?;
        }
        tmp.as_file().sync_all()?;
        Ok(tmp)
    }

    /// Maps a relative note path into the vault, refusing anything that could leave it.
    fn resolve(&self, rel: &str) -> Result<PathBuf> {
        let invalid = || VaultError::InvalidPath(rel.into());
        let mut path = self.root.clone();
        let mut last = None;
        for component in Path::new(rel).components() {
            let Component::Normal(name) = component else { return Err(invalid()) };
            let name = name.to_str().ok_or_else(invalid)?;
            if name.starts_with('.') {
                return Err(invalid());
            }
            path.push(name);
            if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(invalid());
            }
            last = Some(name);
        }
        if !last.is_some_and(is_markdown) {
            return Err(invalid());
        }
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vault() -> (tempfile::TempDir, Vault) {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::open(dir.path()).unwrap();
        (dir, vault)
    }

    #[test]
    fn lists_only_visible_markdown() {
        let (dir, v) = vault();
        for p in ["b.md", "日記/今日.md", "a.MD", ".git/x.md", "img.png", ".hidden.md"] {
            let p = dir.path().join(p);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, "x").unwrap();
        }
        assert_eq!(v.list().unwrap(), ["a.MD", "b.md", "日記/今日.md"]);
    }

    #[test]
    fn round_trips_bytes_exactly() {
        let (dir, v) = vault();
        let text = "\u{feff}一行目\r\n二行目\n末尾改行なし";
        fs::write(dir.path().join("a.md"), text).unwrap();
        let note = v.read("a.md").unwrap();
        assert_eq!(note.content, text);
        let edited = format!("{}!", note.content);
        assert!(matches!(v.write("a.md", edited.as_bytes(), &note.hash).unwrap(), WriteOutcome::Saved { .. }));
        assert_eq!(fs::read(dir.path().join("a.md")).unwrap(), edited.as_bytes());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1, "temp file left behind");
    }

    #[test]
    fn external_edit_is_a_conflict_and_survives() {
        let (dir, v) = vault();
        let base = v.create("a.md", b"base").unwrap();
        fs::write(dir.path().join("a.md"), "from vim").unwrap();
        assert_eq!(v.write("a.md", b"mine", &base).unwrap(), WriteOutcome::Conflict);
        assert_eq!(v.read("a.md").unwrap().content, "from vim");
    }

    #[test]
    fn external_delete_is_a_conflict() {
        let (dir, v) = vault();
        let base = v.create("a.md", b"base").unwrap();
        fs::remove_file(dir.path().join("a.md")).unwrap();
        assert_eq!(v.write("a.md", b"mine", &base).unwrap(), WriteOutcome::Conflict);
        assert!(!dir.path().join("a.md").exists());
    }

    #[test]
    fn same_content_on_disk_is_not_a_conflict() {
        let (dir, v) = vault();
        let base = v.create("a.md", b"base").unwrap();
        fs::write(dir.path().join("a.md"), "same").unwrap();
        assert!(matches!(v.write("a.md", b"same", &base).unwrap(), WriteOutcome::Saved { .. }));
    }

    #[test]
    fn create_never_overwrites() {
        let (_dir, v) = vault();
        v.create("x/a.md", b"first").unwrap();
        assert!(matches!(v.create("x/a.md", b"second"), Err(VaultError::AlreadyExists(_))));
        assert_eq!(v.read("x/a.md").unwrap().content, "first");
    }

    #[test]
    fn refuses_non_utf8() {
        let (dir, v) = vault();
        fs::write(dir.path().join("sjis.md"), [0x93, 0xfa, 0x96, 0x7b]).unwrap();
        assert!(matches!(v.read("sjis.md"), Err(VaultError::NotUtf8(_))));
    }

    #[test]
    fn refuses_paths_outside_the_vault() {
        let (_dir, v) = vault();
        for p in ["../a.md", "x/../../a.md", "/etc/a.md", "", ".git/a.md", "a.txt", ".md"] {
            assert!(matches!(v.read(p), Err(VaultError::InvalidPath(_))), "{p:?}");
            assert!(matches!(v.create(p, b""), Err(VaultError::InvalidPath(_))), "{p:?}");
        }
    }

    #[test]
    fn refuses_names_other_systems_cannot_store() {
        let (_dir, v) = vault();
        for p in ["a:b.md", "what?.md", "CON.md", "com1.md", "dir./a.md", "a\\b.md"] {
            assert!(matches!(v.create(p, b""), Err(VaultError::InvalidPath(_))), "{p:?}");
        }
        v.create("コンソール CONTACT.md", b"").unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlinks_and_keeps_permissions() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let (dir, v) = vault();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("a.md"), "secret").unwrap();
        symlink(outside.path(), dir.path().join("link")).unwrap();
        symlink(outside.path().join("a.md"), dir.path().join("l.md")).unwrap();
        for p in ["link/a.md", "l.md"] {
            assert!(matches!(v.read(p), Err(VaultError::InvalidPath(_))), "{p:?}");
        }
        assert!(v.create("link/new.md", b"").is_err());
        assert!(v.list().unwrap().is_empty());

        let base = v.create("p.md", b"a").unwrap();
        let p = dir.path().join("p.md");
        fs::set_permissions(&p, fs::Permissions::from_mode(0o640)).unwrap();
        v.write("p.md", b"b", &base).unwrap();
        assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o640);
    }

    #[test]
    fn hash_is_the_git_blob_id() {
        assert_eq!(hash(b""), "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391");
        assert_eq!(hash(b"hello\n"), "ce013625030ba8dba906f756967f9e9ca394464a");
    }

    #[test]
    fn delete_checks_content_and_drops_empty_folders() {
        let (dir, v) = vault();
        let h = v.create("a/b/c.md", b"x").unwrap();
        assert!(!v.delete("a/b/c.md", "other").unwrap());
        assert!(!v.is_gone("a/b/c.md"));
        assert!(v.delete("a/b/c.md", &h).unwrap());
        assert!(v.is_gone("a/b/c.md"));
        assert!(!dir.path().join("a").exists());
        assert!(dir.path().exists());
    }

    #[cfg(unix)]
    #[test]
    fn scan_fails_when_a_folder_is_unreadable() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, v) = vault();
        v.create("top.md", b"x").unwrap();
        v.create("locked/a.md", b"x").unwrap();
        let locked = dir.path().join("locked");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o0)).unwrap();
        let (list, scan, gone) = (v.list(), v.scan(), v.is_gone("locked/a.md"));
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(list.unwrap(), ["top.md"]);
        assert!(scan.is_err());
        assert!(!gone);
    }

    #[test]
    fn a_missing_vault_folder_is_an_error_not_an_empty_vault() {
        let (dir, v) = vault();
        dir.close().unwrap();
        assert!(v.scan().is_err());
        assert!(!v.is_gone("a.md"));
    }
}
