//! Vault file access. Deliberately free of Tauri types so it can be unit tested.
//!
//! Every path crossing this boundary is vault-relative and `/`-separated.

use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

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
}

fn hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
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
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// All notes, sorted. Hidden entries and symlinks are skipped.
    pub fn list(&self) -> Result<Vec<String>> {
        let mut notes = Vec::new();
        let mut pending = vec![(self.root.clone(), String::new())];
        while let Some((dir, prefix)) = pending.pop() {
            let entries = match fs::read_dir(&dir) {
                Ok(entries) => entries,
                // One unreadable subfolder must not hide the rest of the vault.
                Err(_) if dir != self.root => continue,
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
        let bytes = self.read_bytes(rel, &self.resolve(rel)?)?;
        let hash = hash(&bytes);
        // Never decode lossily: saving the result would destroy the original.
        let content = String::from_utf8(bytes).map_err(|_| VaultError::NotUtf8(rel.into()))?;
        Ok(Note { content, hash })
    }

    /// Replaces a note only if it still has the content identified by `expected`.
    pub fn write(&self, rel: &str, content: &str, expected: &str) -> Result<WriteOutcome> {
        let path = self.resolve(rel)?;
        let new_hash = hash(content.as_bytes());
        let current = match self.read_bytes(rel, &path) {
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

        // Temp file + rename, so a crash leaves either the old or the new note.
        let dir = path.parent().unwrap_or(&self.root);
        let mut tmp = tempfile::Builder::new().prefix(".howlite-").tempfile_in(dir)?;
        tmp.write_all(content.as_bytes())?;
        tmp.as_file().set_permissions(fs::metadata(&path)?.permissions())?;
        tmp.as_file().sync_all()?;
        tmp.persist(&path).map_err(|e| e.error)?;
        Ok(WriteOutcome::Saved { hash: new_hash })
    }

    /// Creates a new note, never overwriting an existing one.
    pub fn create(&self, rel: &str, content: &str) -> Result<String> {
        let path = self.resolve(rel)?;
        if !rel.split('/').all(is_portable_name) {
            return Err(VaultError::InvalidPath(rel.into()));
        }
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut file = OpenOptions::new().write(true).create_new(true).open(&path).map_err(
            |e| match e.kind() {
                io::ErrorKind::AlreadyExists => VaultError::AlreadyExists(rel.into()),
                _ => e.into(),
            },
        )?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        Ok(hash(content.as_bytes()))
    }

    fn read_bytes(&self, rel: &str, path: &Path) -> Result<Vec<u8>> {
        fs::read(path).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => VaultError::NotFound(rel.into()),
            _ => e.into(),
        })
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
        assert!(matches!(v.write("a.md", &edited, &note.hash).unwrap(), WriteOutcome::Saved { .. }));
        assert_eq!(fs::read(dir.path().join("a.md")).unwrap(), edited.as_bytes());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1, "temp file left behind");
    }

    #[test]
    fn external_edit_is_a_conflict_and_survives() {
        let (dir, v) = vault();
        let base = v.create("a.md", "base").unwrap();
        fs::write(dir.path().join("a.md"), "from vim").unwrap();
        assert_eq!(v.write("a.md", "mine", &base).unwrap(), WriteOutcome::Conflict);
        assert_eq!(v.read("a.md").unwrap().content, "from vim");
    }

    #[test]
    fn external_delete_is_a_conflict() {
        let (dir, v) = vault();
        let base = v.create("a.md", "base").unwrap();
        fs::remove_file(dir.path().join("a.md")).unwrap();
        assert_eq!(v.write("a.md", "mine", &base).unwrap(), WriteOutcome::Conflict);
        assert!(!dir.path().join("a.md").exists());
    }

    #[test]
    fn same_content_on_disk_is_not_a_conflict() {
        let (dir, v) = vault();
        let base = v.create("a.md", "base").unwrap();
        fs::write(dir.path().join("a.md"), "same").unwrap();
        assert!(matches!(v.write("a.md", "same", &base).unwrap(), WriteOutcome::Saved { .. }));
    }

    #[test]
    fn create_never_overwrites() {
        let (_dir, v) = vault();
        v.create("x/a.md", "first").unwrap();
        assert!(matches!(v.create("x/a.md", "second"), Err(VaultError::AlreadyExists(_))));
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
            assert!(matches!(v.create(p, ""), Err(VaultError::InvalidPath(_))), "{p:?}");
        }
    }

    #[test]
    fn refuses_names_other_systems_cannot_store() {
        let (_dir, v) = vault();
        for p in ["a:b.md", "what?.md", "CON.md", "com1.md", "dir./a.md", "a\\b.md"] {
            assert!(matches!(v.create(p, ""), Err(VaultError::InvalidPath(_))), "{p:?}");
        }
        v.create("コンソール CONTACT.md", "").unwrap();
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
        assert!(v.create("link/new.md", "").is_err());
        assert!(v.list().unwrap().is_empty());

        let base = v.create("p.md", "a").unwrap();
        let p = dir.path().join("p.md");
        fs::set_permissions(&p, fs::Permissions::from_mode(0o640)).unwrap();
        v.write("p.md", "b", &base).unwrap();
        assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o640);
    }
}
