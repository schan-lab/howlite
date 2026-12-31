//! Two-way sync between a vault and a branch. Knows nothing about HTTP.
//!
//! For every note we remember the version both sides last agreed on (its "base").
//! Comparing base, disk and GitHub tells an edit from a deletion and gives merges
//! their common ancestor. A round has two phases:
//!
//! 1. Bring GitHub's changes to disk, moving each note's base to GitHub's version.
//! 2. Push whatever on disk still differs from its base, as one fast-forward commit.
//!
//! A base is only ever recorded after the fact it describes is true, so stopping at
//! any point leaves a state the next round can continue from.

use crate::vault::{Vault, VaultError, WriteOutcome, hash, is_storable};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use unicode_normalization::UnicodeNormalization;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum SyncError {
    /// No answer from GitHub. Expected now and then; try again later.
    Offline { message: String },
    /// The login is missing, expired or revoked.
    Auth,
    /// GitHub answered with something we cannot act on.
    Remote { message: String },
    Local { message: String },
    /// The vault is also a git working copy.
    GitCheckout,
    /// Suspiciously many deletions; the user has to agree first.
    ConfirmDeletions { on_disk: usize, on_github: usize },
}

impl From<VaultError> for SyncError {
    fn from(e: VaultError) -> Self {
        SyncError::Local { message: format!("{e:?}") }
    }
}

pub type Result<T> = std::result::Result<T, SyncError>;

/// What survives between rounds.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    /// Newest commit seen, to recognise stale answers and rewritten history.
    pub head: Option<String>,
    /// Note path -> blob ID both sides last agreed on.
    pub base: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct RemoteNote {
    pub sha: String,
    pub mode: String,
}

#[derive(Debug, Clone, Default)]
pub struct RemoteTree {
    pub notes: BTreeMap<String, RemoteNote>,
    pub folders: BTreeSet<String>,
    /// Images, symlinks and anything else we never touch.
    pub others: BTreeSet<String>,
}

impl RemoteTree {
    fn sha(&self, path: &str) -> Option<&String> {
        self.notes.get(path).map(|n| &n.sha)
    }

    /// Putting a note here would destroy something that is not a note.
    fn is_blocked(&self, path: &str) -> bool {
        self.folders.contains(path)
            || self.others.contains(path)
            || path
                .match_indices('/')
                .map(|(i, _)| &path[..i])
                .any(|dir| self.others.contains(dir) || self.notes.contains_key(dir))
    }
}

#[derive(Debug, Clone)]
pub enum Change {
    Put { path: String, content: Vec<u8>, sha: String, mode: String },
    Delete { path: String },
}

#[derive(Debug, PartialEq)]
pub enum Relation {
    Ahead,
    Behind,
    Diverged,
}

// Only ever used with concrete types inside this crate, so auto-trait bounds are inferred.
#[allow(async_fn_in_trait)]
pub trait Remote {
    /// The branch's newest commit, or `None` if the repository has no commits at all.
    async fn head(&self) -> Result<Option<String>>;
    /// Makes the first commit of an empty repository.
    async fn init(&self) -> Result<String>;
    /// How `new` relates to `old`.
    async fn relation(&self, old: &str, new: &str) -> Result<Relation>;
    /// The complete tree. Must fail rather than return part of it.
    async fn tree(&self, commit: &str) -> Result<RemoteTree>;
    async fn blobs(&self, shas: &[String]) -> Result<HashMap<String, Vec<u8>>>;
    /// Commits on top of `head`. `None` if the branch has moved on since.
    async fn push(&self, head: &str, changes: &[Change], message: &str) -> Result<Option<String>>;
}

pub trait Host {
    fn save(&self, state: &State) -> Result<()>;
    /// Called before each change to the disk. Tests simulate crashes here.
    fn checkpoint(&self) -> Result<()> {
        Ok(())
    }
}

#[derive(Debug, Default, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub downloaded: usize,
    pub uploaded: usize,
    /// Notes created to keep text that could not be merged.
    pub conflict_copies: Vec<String>,
    /// Notes left alone this round; both sides are untouched.
    pub skipped: Vec<String>,
}

/// Names that some file systems treat as the same file.
fn fold(path: &str) -> String {
    path.nfc().collect::<String>().to_lowercase()
}

fn is_mass_deletion(count: usize, known: usize) -> bool {
    count >= 20 || (count >= 3 && count * 2 >= known)
}

enum Step {
    Fetch,
    Merge,
    Delete,
}

/// Runs one round. `today` labels conflict copies.
pub async fn sync(
    vault: &Vault,
    remote: &impl Remote,
    host: &impl Host,
    state: &mut State,
    allow_deletions: bool,
    today: &str,
) -> Result<Report> {
    let mut report = Report::default();
    for _ in 0..5 {
        let head = match remote.head().await? {
            Some(head) => head,
            None => remote.init().await?,
        };
        if let Some(seen) = state.head.as_deref().filter(|seen| *seen != head) {
            match remote.relation(seen, &head).await? {
                Relation::Ahead => {}
                // GitHub served an old answer. Acting on it would undo our own push.
                Relation::Behind => return Ok(report),
                // History was rewritten, so our bases mean nothing. Without them every
                // difference is kept and nothing is deleted.
                Relation::Diverged => state.base.clear(),
            }
        }
        let tree = remote.tree(&head).await?;
        let mut local = vault.scan()?;
        let mut skipped = BTreeSet::new();

        pull(
            vault, remote, host, state, &tree, &mut local, &mut skipped, &mut report,
            allow_deletions, today,
        )
        .await?;
        state.head = Some(head.clone());
        host.save(state)?;

        let changes = collect_changes(vault, state, &tree, &local, &mut skipped);
        report.skipped = skipped.into_iter().collect();
        if changes.is_empty() {
            return Ok(report);
        }
        if let Some(commit) = remote.push(&head, &changes, &describe(&changes)).await? {
            for change in &changes {
                match change {
                    Change::Put { path, sha, .. } => state.base.insert(path.clone(), sha.clone()),
                    Change::Delete { path } => state.base.remove(path),
                };
            }
            state.head = Some(commit);
            host.save(state)?;
            report.uploaded += changes.len();
            return Ok(report);
        }
        // Another device pushed first: look again and redo the comparison.
    }
    Err(SyncError::Remote { message: "the branch keeps changing".into() })
}

#[allow(clippy::too_many_arguments)]
async fn pull(
    vault: &Vault,
    remote: &impl Remote,
    host: &impl Host,
    state: &mut State,
    tree: &RemoteTree,
    local: &mut BTreeMap<String, String>,
    skipped: &mut BTreeSet<String>,
    report: &mut Report,
    allow_deletions: bool,
    today: &str,
) -> Result<()> {
    let paths: BTreeSet<String> =
        state.base.keys().chain(local.keys()).chain(tree.notes.keys()).cloned().collect();
    let mut steps = Vec::new();
    let mut settled = Vec::new();
    let mut revived = Vec::new();
    let (mut deletes_on_disk, mut deletes_on_github) = (0, 0);

    // Spellings that will exist on disk after this round.
    let mut taken: HashMap<String, &String> = HashMap::new();
    for (path, sha) in local.iter() {
        let will_be_deleted = tree.sha(path).is_none() && state.base.get(path) == Some(sha);
        if !will_be_deleted {
            taken.insert(fold(path), path);
        }
    }

    for path in &paths {
        let (base, disk, github) = (state.base.get(path), local.get(path), tree.sha(path));
        if disk.is_none()
            && base.is_some()
            && !vault.is_gone(path)
            && !local.keys().any(|other| fold(other) == fold(path))
        {
            // Something is there that we cannot read as a note. Not a deletion.
            skipped.insert(path.clone());
            continue;
        }
        if github.is_none() && tree.is_blocked(path) {
            skipped.insert(path.clone());
            continue;
        }
        let step = match (base, disk, github) {
            (_, d, g) if d == g => {
                settled.push(path.clone());
                continue;
            }
            (b, d, Some(_)) if b != github && (d == b || d.is_none()) => Step::Fetch,
            (b, d, None) if b.is_some() && d == b => Step::Delete,
            (b, Some(_), Some(_)) if b != github => Step::Merge,
            (Some(_), Some(_), None) => {
                // Edited here, deleted there: the edit wins and goes up as a new note.
                revived.push(path.clone());
                continue;
            }
            // Only the disk changed, which is the push phase's job.
            (_, d, _) => {
                deletes_on_github += usize::from(d.is_none());
                continue;
            }
        };
        if disk.is_none() {
            let owner = *taken.entry(fold(path)).or_insert(path);
            if owner != path || !is_storable(path) {
                skipped.insert(path.clone());
                continue;
            }
        }
        deletes_on_disk += usize::from(matches!(step, Step::Delete));
        steps.push((path.clone(), step));
    }

    let known = state.base.len();
    if !allow_deletions
        && (is_mass_deletion(deletes_on_disk, known) || is_mass_deletion(deletes_on_github, known))
    {
        return Err(SyncError::ConfirmDeletions {
            on_disk: deletes_on_disk,
            on_github: deletes_on_github,
        });
    }
    for path in revived {
        state.base.remove(&path);
    }
    for path in settled {
        match local.get(&path) {
            Some(sha) => state.base.insert(path, sha.clone()),
            None => state.base.remove(&path),
        };
    }

    // Deletions first: a rename that only changes case needs the old name out of the way.
    steps.sort_by_key(|(_, step)| !matches!(step, Step::Delete));
    for chunk in steps.chunks(50) {
        let mut wanted = BTreeSet::new();
        for (path, step) in chunk {
            wanted.extend(tree.sha(path).cloned());
            if matches!(step, Step::Merge) {
                wanted.extend(state.base.get(path).cloned());
            }
        }
        let wanted: Vec<_> = wanted.into_iter().collect();
        let blobs = if wanted.is_empty() { HashMap::new() } else { remote.blobs(&wanted).await? };
        let blob = |sha: &String| {
            blobs.get(sha).ok_or_else(|| SyncError::Remote { message: format!("missing blob {sha}") })
        };

        for (path, step) in chunk {
            host.checkpoint()?;
            // A failure on one note (locked, too long a name) must not stop the others.
            let done = match step {
                Step::Delete => {
                    let done = vault.delete(path, &local[path]).unwrap_or(false);
                    if done {
                        state.base.remove(path);
                        local.remove(path);
                    }
                    done
                }
                Step::Fetch => {
                    let theirs = tree.sha(path).expect("fetch needs a remote note");
                    let content = blob(theirs)?;
                    let done = match local.get(path) {
                        Some(mine) => replace(vault, path, content, mine),
                        None => vault.create_from_sync(path, content).is_ok(),
                    };
                    if done {
                        state.base.insert(path.clone(), theirs.clone());
                        local.insert(path.clone(), theirs.clone());
                    }
                    done
                }
                Step::Merge => {
                    let theirs = tree.sha(path).expect("merge needs a remote note");
                    let ancestor = state.base.get(path).map(&blob).transpose()?;
                    let done = merge(
                        vault, host, path, ancestor, blob(theirs)?, theirs, local, report, today,
                    )?;
                    if done {
                        // What we now have was built on GitHub's version.
                        state.base.insert(path.clone(), theirs.clone());
                        host.save(state)?;
                    }
                    done
                }
            };
            if done {
                report.downloaded += 1;
            } else {
                skipped.insert(path.clone());
            }
        }
    }
    Ok(())
}

fn replace(vault: &Vault, path: &str, content: &[u8], expected: &str) -> bool {
    matches!(vault.write(path, content, expected), Ok(WriteOutcome::Saved { .. }))
}

/// Both sides changed the note. Returns false if it was edited again in the meantime.
#[allow(clippy::too_many_arguments)]
fn merge(
    vault: &Vault,
    host: &impl Host,
    path: &str,
    ancestor: Option<&Vec<u8>>,
    theirs: &[u8],
    theirs_sha: &str,
    local: &mut BTreeMap<String, String>,
    report: &mut Report,
    today: &str,
) -> Result<bool> {
    let mine_sha = local[path].clone();
    let Ok(mine) = vault.read_bytes(path) else { return Ok(false) };
    if hash(&mine) != mine_sha {
        return Ok(false);
    }
    if let Some(merged) = ancestor.and_then(|base| merge_text(base, &mine, theirs)) {
        let done = replace(vault, path, &merged, &mine_sha);
        if done {
            local.insert(path.into(), hash(&merged));
        }
        return Ok(done);
    }

    // Save our text under another name before letting GitHub's version take this one.
    let Some(copy) = save_copy(vault, path, &mine, &mine_sha, today) else { return Ok(false) };
    host.checkpoint()?;
    if !replace(vault, path, theirs, &mine_sha) {
        // Edited again just now: the note still holds everything the copy does.
        let _ = vault.delete(&copy, &mine_sha);
        return Ok(false);
    }
    local.insert(path.into(), theirs_sha.into());
    local.insert(copy.clone(), mine_sha);
    report.conflict_copies.push(copy);
    Ok(true)
}

/// Line-based three-way merge. `None` if both sides touched the same place.
fn merge_text(base: &[u8], mine: &[u8], theirs: &[u8]) -> Option<Vec<u8>> {
    let [base, mine, theirs] = [base, mine, theirs].map(|b| std::str::from_utf8(b).ok());
    diffy::merge(base?, mine?, theirs?).ok().map(String::into_bytes)
}

fn save_copy(vault: &Vault, path: &str, content: &[u8], sha: &str, today: &str) -> Option<String> {
    let stem = &path[..path.len() - ".md".len()];
    (1..100).find_map(|n| {
        let suffix = if n == 1 { String::new() } else { format!(" {n}") };
        let copy = format!("{stem} (conflict {today}{suffix}).md");
        match vault.create_from_sync(&copy, content) {
            Ok(_) => Some(copy),
            // Left over from an interrupted round.
            Err(VaultError::AlreadyExists(_)) => vault
                .read_bytes(&copy)
                .is_ok_and(|existing| hash(&existing) == sha)
                .then_some(copy),
            Err(_) => None,
        }
    })
}

fn collect_changes(
    vault: &Vault,
    state: &State,
    tree: &RemoteTree,
    local: &BTreeMap<String, String>,
    skipped: &mut BTreeSet<String>,
) -> Vec<Change> {
    let paths: BTreeSet<&String> = state.base.keys().chain(local.keys()).collect();
    let mut changes = Vec::new();
    for path in paths {
        let (base, disk) = (state.base.get(path), local.get(path));
        if disk == base || skipped.contains(path) {
            continue;
        }
        if tree.sha(path) != base || (disk.is_some() && tree.is_blocked(path)) {
            skipped.insert(path.clone());
            continue;
        }
        let Some(sha) = disk else {
            changes.push(Change::Delete { path: path.clone() });
            continue;
        };
        match vault.read_bytes(path) {
            Ok(content) if hash(&content) == *sha => changes.push(Change::Put {
                path: path.clone(),
                content,
                sha: sha.clone(),
                mode: tree.notes.get(path).map_or("100644", |n| &n.mode).to_string(),
            }),
            // Still being edited; the next round takes it.
            _ => {
                skipped.insert(path.clone());
            }
        }
    }
    changes
}

fn describe(changes: &[Change]) -> String {
    match changes {
        [Change::Put { path, .. }] => format!("Update {path}"),
        [Change::Delete { path }] => format!("Delete {path}"),
        _ => format!("Update {} notes", changes.len()),
    }
}
