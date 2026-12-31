//! What can be done with notes, shared by the command line and MCP.

use crate::vault::{Note, Vault, VaultError, WriteOutcome};
use serde::Serialize;
use std::fmt;
use std::path::PathBuf;

const MAX_MATCHES: usize = 100;
const MAX_LINE: usize = 300;

#[derive(Debug)]
pub enum Failure {
    Vault(VaultError),
    Changed,
    Other(String),
}

impl From<VaultError> for Failure {
    fn from(e: VaultError) -> Self {
        Failure::Vault(e)
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        use VaultError::*;
        match self {
            Failure::Vault(NoVault) => {
                write!(f, "no vault: open a folder in Howlite, or set --vault or $HOWLITE_VAULT")
            }
            Failure::Vault(InvalidPath(p)) => write!(f, "not a usable note path: {p}"),
            Failure::Vault(NotFound(p)) => write!(f, "no such note: {p}"),
            Failure::Vault(AlreadyExists(p)) => write!(f, "already exists: {p}"),
            Failure::Vault(NotUtf8(p)) => write!(f, "not UTF-8: {p}"),
            Failure::Vault(Io(e)) => write!(f, "{e}"),
            Failure::Changed => write!(f, "the note has changed or is gone; read it again"),
            Failure::Other(e) => write!(f, "{e}"),
        }
    }
}

type Result<T> = std::result::Result<T, Failure>;

#[derive(Debug, Serialize)]
pub struct Match {
    pub path: String,
    /// Missing if only the name matches.
    pub line: Option<usize>,
    pub text: String,
}

#[derive(Debug, Serialize)]
pub struct Found {
    pub matches: Vec<Match>,
    /// There were more matches than are listed.
    pub truncated: bool,
    /// Notes that could not be searched.
    pub unreadable: Vec<String>,
}

impl fmt::Display for Found {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        for m in &self.matches {
            match m.line {
                Some(line) => writeln!(f, "{}:{line}: {}", m.path, m.text)?,
                None => writeln!(f, "{}", m.path)?,
            }
        }
        if self.truncated {
            writeln!(f, "(more than {MAX_MATCHES} matches; the rest are left out)")?;
        }
        for path in &self.unreadable {
            writeln!(f, "(could not be searched: {path})")?;
        }
        Ok(())
    }
}

pub struct Notes(Vault);

/// The folder the app has open.
fn app_vault() -> Option<PathBuf> {
    let file = dirs::config_dir()?.join("io.github.schanlab.howlite").join("settings.json");
    let settings: serde_json::Value = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
    settings["vault"].as_str().map(PathBuf::from)
}

fn with_extension(path: &str) -> String {
    if path.to_ascii_lowercase().ends_with(".md") { path.into() } else { format!("{path}.md") }
}

/// Gives new text the line endings of the note it goes into.
fn match_line_endings(text: &str, note: &str) -> String {
    let crlf = note.matches("\r\n").count();
    if crlf > 0 && crlf == note.matches('\n').count() {
        text.replace("\r\n", "\n").replace('\n', "\r\n")
    } else {
        text.into()
    }
}

impl Notes {
    pub fn open(vault: Option<PathBuf>) -> Result<Self> {
        let root = vault
            .or_else(|| std::env::var_os("HOWLITE_VAULT").filter(|v| !v.is_empty()).map(PathBuf::from))
            .or_else(app_vault)
            .ok_or(VaultError::NoVault)?;
        let vault = Vault::open(&root)
            .map_err(|e| Failure::Other(format!("cannot open the vault {}: {}", root.display(), Failure::Vault(e))))?;
        Ok(Notes(vault))
    }

    pub fn list(&self) -> Result<Vec<String>> {
        Ok(self.0.list()?)
    }

    pub fn read(&self, path: &str) -> Result<Note> {
        Ok(self.0.read(&with_extension(path))?)
    }

    pub fn search(&self, text: &str) -> Result<Found> {
        let wanted = text.trim().to_lowercase();
        if wanted.is_empty() {
            return Err(Failure::Other("nothing to search for".into()));
        }
        let mut found = Found { matches: Vec::new(), truncated: false, unreadable: Vec::new() };
        for path in self.0.list()? {
            let content = match self.0.read(&path) {
                Ok(note) => note.content,
                Err(VaultError::NotFound(_)) => continue, // deleted meanwhile
                Err(_) => {
                    found.unreadable.push(path);
                    continue;
                }
            };
            let mut hits: Vec<Match> = content
                .lines()
                .enumerate()
                .filter(|(_, line)| line.to_lowercase().contains(&wanted))
                .map(|(i, line)| Match {
                    path: path.clone(),
                    line: Some(i + 1),
                    text: line.trim().chars().take(MAX_LINE).collect(),
                })
                .collect();
            if hits.is_empty() && path.to_lowercase().contains(&wanted) {
                hits.push(Match { path, line: None, text: String::new() });
            }
            found.matches.append(&mut hits);
            if found.matches.len() > MAX_MATCHES {
                found.matches.truncate(MAX_MATCHES);
                found.truncated = true;
                break;
            }
        }
        Ok(found)
    }

    pub fn create(&self, path: &str, content: &str) -> Result<String> {
        Ok(self.0.create(&with_extension(path), content.as_bytes())?)
    }

    pub fn write(&self, path: &str, content: &str, expected: &str) -> Result<String> {
        let note = self.read(path)?;
        self.replace(path, &match_line_endings(content, &note.content), expected)
    }

    pub fn append(&self, path: &str, text: &str) -> Result<String> {
        let note = self.read(path)?;
        let gap = if note.content.is_empty() || note.content.ends_with('\n') { "" } else { "\n" };
        let added = match_line_endings(&format!("{gap}{text}"), &note.content);
        self.replace(path, &(note.content + &added), &note.hash)
    }

    pub fn edit(&self, path: &str, old: &str, new: &str) -> Result<String> {
        let note = self.read(path)?;
        let old = match_line_endings(old, &note.content);
        let new = match_line_endings(new, &note.content);
        let count = if old.is_empty() { 0 } else { note.content.matches(&old).count() };
        if count != 1 {
            return Err(Failure::Other(format!(
                "the text to replace must occur exactly once, but occurs {count} times"
            )));
        }
        self.replace(path, &note.content.replacen(&old, &new, 1), &note.hash)
    }

    fn replace(&self, path: &str, content: &str, expected: &str) -> Result<String> {
        match self.0.write(&with_extension(path), content.as_bytes(), expected)? {
            WriteOutcome::Saved { hash } => Ok(hash),
            WriteOutcome::Conflict => Err(Failure::Changed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notes() -> (tempfile::TempDir, Notes) {
        let dir = tempfile::tempdir().unwrap();
        let notes = Notes::open(Some(dir.path().into())).unwrap();
        (dir, notes)
    }

    #[test]
    fn edits_only_an_unambiguous_passage() {
        let (_dir, notes) = notes();
        notes.create("a", "one two two").unwrap();
        for old in ["two", "three", ""] {
            assert!(matches!(notes.edit("a", old, "x"), Err(Failure::Other(_))), "{old}");
        }
        notes.edit("a", "one", "1").unwrap();
        assert_eq!(notes.read("a.md").unwrap().content, "1 two two");
    }

    #[test]
    fn a_stale_hash_changes_nothing() {
        let (dir, notes) = notes();
        let old = notes.create("a", "old").unwrap();
        std::fs::write(dir.path().join("a.md"), "typed in the app").unwrap();
        assert!(matches!(notes.write("a", "mine", &old), Err(Failure::Changed)));
        assert_eq!(notes.read("a").unwrap().content, "typed in the app");
    }

    #[test]
    fn keeps_the_line_endings_of_the_note() {
        let (_dir, notes) = notes();
        notes.create("w", "a\r\nb").unwrap();
        notes.append("w", "c\nd\n").unwrap();
        notes.edit("w", "a\nb", "A\nB").unwrap();
        let note = notes.read("w").unwrap();
        assert_eq!(note.content, "A\r\nB\r\nc\r\nd\r\n");
        notes.write("w", "x\ny\n", &note.hash).unwrap();
        assert_eq!(notes.read("w").unwrap().content, "x\r\ny\r\n");
        // Mixed endings are left exactly as given.
        notes.create("m", "a\r\nb\n").unwrap();
        notes.append("m", "c\n").unwrap();
        assert_eq!(notes.read("m").unwrap().content, "a\r\nb\nc\n");
    }

    #[test]
    fn searches_names_and_lines_and_reports_what_it_skipped() {
        let (dir, notes) = notes();
        notes.create("日記/今日", "晴れ\nHowlite を直した\n").unwrap();
        notes.create("howlite", "なにもない").unwrap();
        std::fs::write(dir.path().join("bad.md"), b"\xff").unwrap();
        let found = notes.search("HOWLITE").unwrap();
        let hits: Vec<_> = found.matches.iter().map(|m| (m.path.as_str(), m.line)).collect();
        assert_eq!(hits, [("howlite.md", None), ("日記/今日.md", Some(2))]);
        assert_eq!(found.unreadable, ["bad.md"]);
        assert!(!found.truncated);
        notes.create("many", &"x\n".repeat(200)).unwrap();
        let found = notes.search("x").unwrap();
        assert!(found.truncated && found.matches.len() == MAX_MATCHES);
    }

    #[test]
    fn stays_inside_the_vault() {
        let (_dir, notes) = notes();
        for path in ["../out", "/etc/x", ".hidden", "a/../../b"] {
            assert!(notes.create(path, "x").is_err(), "{path}");
            assert!(notes.read(path).is_err(), "{path}");
        }
    }
}
