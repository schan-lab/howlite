//! Several devices, a fake GitHub, random edits, crashes and stale answers.

use super::engine::*;
use crate::vault::{Vault, hash};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use tempfile::TempDir;

struct Rng(Cell<u64>);
impl Rng {
    fn new(seed: u64) -> Self {
        Rng(Cell::new(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1))
    }
    fn below(&self, n: usize) -> usize {
        let mut x = self.0.get();
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0.set(x);
        (x >> 33) as usize % n
    }
    fn chance(&self, percent: usize) -> bool {
        self.below(100) < percent
    }
}

type Files = BTreeMap<String, String>;

#[derive(Default)]
struct Hub {
    /// Parent index and files (path -> blob ID).
    commits: RefCell<Vec<(Option<usize>, Files)>>,
    tip: Cell<Option<usize>>,
    blobs: RefCell<HashMap<String, Vec<u8>>>,
}

impl Hub {
    fn commit(&self, files: Files) -> usize {
        let mut commits = self.commits.borrow_mut();
        commits.push((self.tip.get(), files));
        self.tip.set(Some(commits.len() - 1));
        commits.len() - 1
    }
    fn files(&self) -> Files {
        self.tip.get().map(|t| self.commits.borrow()[t].1.clone()).unwrap_or_default()
    }
    fn is_ancestor(&self, old: usize, new: usize) -> bool {
        let commits = self.commits.borrow();
        std::iter::successors(Some(new), |c| commits[*c].0).any(|c| c == old)
    }
    fn put(&self, path: &str, text: &str) {
        let sha = hash(text.as_bytes());
        self.blobs.borrow_mut().insert(sha.clone(), text.into());
        let mut files = self.files();
        files.insert(path.into(), sha);
        self.commit(files);
    }
    fn text(&self, path: &str) -> Option<String> {
        let sha = self.files().get(path)?.clone();
        Some(String::from_utf8(self.blobs.borrow()[&sha].clone()).unwrap())
    }
}

struct Device {
    vault: Vault,
    dir: TempDir,
    saved: RefCell<State>,
}

impl Device {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        Device { vault: Vault::open(dir.path()).unwrap(), dir, saved: RefCell::default() }
    }
    fn write(&self, path: &str, text: &str) {
        let full = self.dir.path().join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
    }
    fn text(&self, path: &str) -> Option<String> {
        std::fs::read_to_string(self.dir.path().join(path)).ok()
    }
    fn remove(&self, path: &str) {
        std::fs::remove_file(self.dir.path().join(path)).unwrap();
    }
}

/// What every user has typed, and what they removed themselves.
#[derive(Default)]
struct Ledger {
    next: Cell<usize>,
    removed: RefCell<HashSet<String>>,
}

impl Ledger {
    fn token(&self) -> String {
        self.next.set(self.next.get() + 1);
        format!("t{}.", self.next.get())
    }
    fn remove(&self, text: &str) {
        self.removed.borrow_mut().extend(text.split_whitespace().map(String::from));
    }
    fn edit(&self, rng: &Rng, text: &str) -> String {
        let mut lines: Vec<String> = text.lines().map(String::from).collect();
        let at = rng.below(lines.len() + 1);
        if at < lines.len() && rng.chance(40) {
            self.remove(&lines[at]);
            lines[at] = self.token();
        } else {
            lines.insert(at, self.token());
        }
        lines.join("\n") + "\n"
    }
}

const NAMES: [&str; 6] = ["a.md", "b.md", "日記/今日.md", "日記/c.md", "x/y/d.md", "A.md"];

fn user_action(rng: &Rng, ledger: &Ledger, device: &Device) {
    let path = NAMES[rng.below(NAMES.len())];
    match (device.text(path), rng.below(10)) {
        (Some(text), 0) => {
            ledger.remove(&text);
            device.remove(path);
        }
        (Some(text), 1) => {
            let to = NAMES[rng.below(NAMES.len())];
            if device.text(to).is_none() {
                device.remove(path);
                device.write(to, &text);
            }
        }
        (Some(text), _) => device.write(path, &ledger.edit(rng, &text)),
        (None, _) => device.write(path, &ledger.edit(rng, "")),
    }
}

/// One device's connection, with everything that can go wrong on it.
struct Link<'a> {
    hub: &'a Hub,
    device: &'a Device,
    rng: &'a Rng,
    ledger: &'a Ledger,
    chaos: bool,
    /// Steps left before the app dies.
    fuel: Cell<usize>,
}

impl Link<'_> {
    fn step(&self) -> Result<()> {
        if self.fuel.get() == 0 {
            return Err(SyncError::Offline { message: "crash".into() });
        }
        self.fuel.set(self.fuel.get() - 1);
        if self.chaos && self.rng.chance(10) {
            user_action(self.rng, self.ledger, self.device);
        }
        if self.chaos && self.rng.chance(4) {
            let path = NAMES[self.rng.below(NAMES.len())];
            let text = self.hub.text(path).unwrap_or_default();
            if self.hub.tip.get().is_some() {
                self.hub.put(path, &self.ledger.edit(self.rng, &text));
            }
        }
        Ok(())
    }
}

fn id(commit: usize) -> String {
    format!("c{commit}")
}
fn index(id: &str) -> usize {
    id[1..].parse().unwrap()
}

impl Remote for Link<'_> {
    async fn head(&self) -> Result<Option<String>> {
        self.step()?;
        let Some(tip) = self.hub.tip.get() else { return Ok(None) };
        let parent = self.hub.commits.borrow()[tip].0;
        let stale = self.chaos && self.rng.chance(10);
        Ok(Some(id(parent.filter(|_| stale).unwrap_or(tip))))
    }
    async fn init(&self) -> Result<String> {
        self.step()?;
        Ok(id(self.hub.tip.get().unwrap_or_else(|| self.hub.commit(Files::new()))))
    }
    async fn relation(&self, old: &str, new: &str) -> Result<Relation> {
        self.step()?;
        let (old, new) = (index(old), index(new));
        Ok(if self.hub.is_ancestor(old, new) {
            Relation::Ahead
        } else if self.hub.is_ancestor(new, old) {
            Relation::Behind
        } else {
            Relation::Diverged
        })
    }
    async fn tree(&self, commit: &str) -> Result<RemoteTree> {
        self.step()?;
        let note = |sha: &String| RemoteNote { sha: sha.clone(), mode: "100644".into() };
        let commits = self.hub.commits.borrow();
        let files = &commits[index(commit)].1;
        Ok(RemoteTree {
            notes: files.iter().map(|(p, sha)| (p.clone(), note(sha))).collect(),
            ..Default::default()
        })
    }
    async fn blobs(&self, shas: &[String]) -> Result<HashMap<String, Vec<u8>>> {
        self.step()?;
        Ok(shas.iter().map(|s| (s.clone(), self.hub.blobs.borrow()[s].clone())).collect())
    }
    async fn push(&self, head: &str, changes: &[Change], _: &str) -> Result<Option<String>> {
        self.step()?;
        if self.hub.tip.get() != Some(index(head)) {
            return Ok(None);
        }
        let mut files = self.hub.files();
        for change in changes {
            match change {
                Change::Put { path, content, sha, .. } => {
                    assert_eq!(*sha, hash(content));
                    self.hub.blobs.borrow_mut().insert(sha.clone(), content.clone());
                    files.insert(path.clone(), sha.clone());
                }
                Change::Delete { path } => assert!(files.remove(path).is_some()),
            }
        }
        let commit = self.hub.commit(files);
        self.step()?; // the answer can get lost after GitHub accepted the push
        Ok(Some(id(commit)))
    }
}

impl Host for Link<'_> {
    fn save(&self, state: &State) -> Result<()> {
        self.step()?;
        *self.device.saved.borrow_mut() = state.clone();
        Ok(())
    }
    fn checkpoint(&self) -> Result<()> {
        self.step()
    }
}

async fn run(link: &Link<'_>, allow_deletions: bool) -> Result<Report> {
    // Like a fresh start of the app: only what was saved is known.
    let mut state = link.device.saved.borrow().clone();
    sync(&link.device.vault, link, link, &mut state, allow_deletions, "2026-01-02").await
}

struct World {
    hub: Hub,
    rng: Rng,
    ledger: Ledger,
}

impl World {
    fn new(seed: u64) -> Self {
        World { hub: Hub::default(), rng: Rng::new(seed), ledger: Ledger::default() }
    }
    fn link<'a>(&'a self, device: &'a Device) -> Link<'a> {
        Link {
            hub: &self.hub,
            device,
            rng: &self.rng,
            ledger: &self.ledger,
            chaos: false,
            fuel: Cell::new(usize::MAX),
        }
    }
    async fn sync(&self, device: &Device) -> Result<Report> {
        run(&self.link(device), false).await
    }
}

#[test]
fn devices_converge_and_no_text_is_lost() {
    // HOWLITE_SEED=<n> starts elsewhere, to explore more or replay a failure.
    let first = std::env::var("HOWLITE_SEED").map_or(1, |s| s.parse().unwrap());
    let next = std::sync::atomic::AtomicU64::new(first);
    std::thread::scope(|threads| {
        for _ in 0..std::thread::available_parallelism().map_or(2, |n| n.get().min(8)) {
            threads.spawn(|| {
                let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
                loop {
                    let seed = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if seed >= first + 1500 {
                        break;
                    }
                    rt.block_on(scenario(seed));
                }
            });
        }
    });
}

async fn scenario(seed: u64) {
    let w = World::new(seed);
    let devices = [Device::new(), Device::new(), Device::new()];
    for _ in 0..40 {
        let device = &devices[w.rng.below(3)];
        if w.rng.chance(60) {
            user_action(&w.rng, &w.ledger, device);
            continue;
        }
        let mut link = w.link(device);
        link.chaos = true;
        if w.rng.chance(40) {
            link.fuel = Cell::new(w.rng.below(25));
        }
        let _ = run(&link, true).await;
    }

    // Things calm down: a few undisturbed rounds must settle everything.
    for _ in 0..4 {
        for device in &devices {
            run(&w.link(device), true).await.unwrap_or_else(|e| panic!("seed {seed}: {e:?}"));
        }
    }
    // Names differing only in case may live on one side only; the rest must match.
    let github = w.hub.files();
    let mut everything = String::new();
    for sha in github.values() {
        everything += std::str::from_utf8(&w.hub.blobs.borrow()[sha]).unwrap();
    }
    for (i, device) in devices.iter().enumerate() {
        for (path, sha) in device.vault.scan().unwrap() {
            assert_eq!(github.get(&path), Some(&sha), "seed {seed}: device {i}, {path}");
        }
        for path in github.keys().filter(|p| !p.to_lowercase().starts_with("a")) {
            assert!(device.text(path).is_some(), "seed {seed}: device {i} lacks {path}");
        }
    }
    let present: HashSet<&str> = everything.split_whitespace().collect();
    let removed = w.ledger.removed.borrow();
    for n in 1..=w.ledger.next.get() {
        let token = format!("t{n}.");
        assert!(
            present.contains(token.as_str()) || removed.contains(&token),
            "seed {seed}: lost {token}"
        );
    }
}

#[tokio::test]
async fn edits_in_different_places_merge() {
    let w = World::new(1);
    let (a, b) = (Device::new(), Device::new());
    a.write("n.md", "1\n2\n3\n4\n5\n");
    w.sync(&a).await.unwrap();
    w.sync(&b).await.unwrap();
    a.write("n.md", "one\n2\n3\n4\n5\n");
    b.write("n.md", "1\n2\n3\n4\nfive\n");
    w.sync(&a).await.unwrap();
    let report = w.sync(&b).await.unwrap();
    assert!(report.conflict_copies.is_empty());
    w.sync(&a).await.unwrap();
    assert_eq!(a.text("n.md").unwrap(), "one\n2\n3\n4\nfive\n");
    assert_eq!(b.text("n.md"), a.text("n.md"));
}

#[tokio::test]
async fn edits_in_the_same_place_keep_both() {
    let w = World::new(1);
    let (a, b) = (Device::new(), Device::new());
    a.write("n.md", "x\n");
    w.sync(&a).await.unwrap();
    w.sync(&b).await.unwrap();
    a.write("n.md", "from a\n");
    b.write("n.md", "from b\n");
    w.sync(&a).await.unwrap();
    let report = w.sync(&b).await.unwrap();
    assert_eq!(report.conflict_copies, ["n (conflict 2026-01-02).md"]);
    w.sync(&a).await.unwrap();
    for d in [&a, &b] {
        assert_eq!(d.text("n.md").unwrap(), "from a\n");
        assert_eq!(d.text("n (conflict 2026-01-02).md").unwrap(), "from b\n");
    }
}

#[tokio::test]
async fn an_edit_beats_a_deletion_on_either_side() {
    let w = World::new(1);
    let (a, b) = (Device::new(), Device::new());
    for n in ["1.md", "2.md", "3.md"] {
        a.write(n, "x\n");
    }
    w.sync(&a).await.unwrap();
    w.sync(&b).await.unwrap();
    a.remove("1.md");
    a.write("2.md", "edited\n");
    b.write("1.md", "edited\n");
    b.remove("2.md");
    w.sync(&a).await.unwrap();
    w.sync(&b).await.unwrap();
    w.sync(&a).await.unwrap();
    for d in [&a, &b] {
        assert_eq!(d.text("1.md").unwrap(), "edited\n");
        assert_eq!(d.text("2.md").unwrap(), "edited\n");
    }
}

#[tokio::test]
async fn connecting_two_filled_sides_deletes_nothing() {
    let w = World::new(1);
    let d = Device::new();
    w.hub.put("remote.md", "r\n");
    w.hub.put("both.md", "theirs\n");
    d.write("local.md", "l\n");
    d.write("both.md", "mine\n");
    w.sync(&d).await.unwrap();
    assert_eq!(d.vault.scan().unwrap(), w.hub.files());
    assert_eq!(w.hub.files().len(), 4);
}

#[tokio::test]
async fn mass_deletions_wait_for_the_user() {
    let w = World::new(1);
    let (a, b) = (Device::new(), Device::new());
    for n in 0..10 {
        a.write(&format!("{n}.md"), "x\n");
    }
    w.sync(&a).await.unwrap();
    w.sync(&b).await.unwrap();
    for n in 0..10 {
        a.remove(&format!("{n}.md"));
    }
    let ask = |on_disk, on_github| Err(SyncError::ConfirmDeletions { on_disk, on_github });
    assert_eq!(w.sync(&a).await, ask(0, 10));
    assert_eq!(w.hub.files().len(), 10);
    run(&w.link(&a), true).await.unwrap();
    assert!(w.hub.files().is_empty());
    assert_eq!(w.sync(&b).await, ask(10, 0));
    assert_eq!(b.vault.scan().unwrap().len(), 10);
}

#[tokio::test]
async fn rewritten_history_deletes_nothing() {
    let w = World::new(1);
    let d = Device::new();
    d.write("a.md", "a\n");
    d.write("b.md", "b\n");
    w.sync(&d).await.unwrap();
    w.hub.tip.set(None); // force push of an unrelated history
    w.hub.put("a.md", "other\n");
    w.sync(&d).await.unwrap();
    assert_eq!(d.text("b.md").unwrap(), "b\n");
    assert_eq!(d.text("a.md").unwrap(), "other\n");
    assert_eq!(w.hub.files().len(), 3);
}

#[test]
fn notes_never_replace_folders_or_other_files() {
    use std::collections::BTreeSet;
    let tree = RemoteTree {
        folders: BTreeSet::from(["dir.md".into()]),
        others: BTreeSet::from(["link.md".into()]),
        ..Default::default()
    };
    // Exercised through a remote that serves this tree and refuses any push.
    struct Fixed(RemoteTree);
    impl Remote for Fixed {
        async fn head(&self) -> Result<Option<String>> {
            Ok(Some("c".into()))
        }
        async fn init(&self) -> Result<String> {
            unreachable!()
        }
        async fn relation(&self, _: &str, _: &str) -> Result<Relation> {
            unreachable!()
        }
        async fn tree(&self, _: &str) -> Result<RemoteTree> {
            Ok(self.0.clone())
        }
        async fn blobs(&self, _: &[String]) -> Result<HashMap<String, Vec<u8>>> {
            unreachable!()
        }
        async fn push(&self, _: &str, changes: &[Change], _: &str) -> Result<Option<String>> {
            panic!("pushed {changes:?}")
        }
    }
    impl Host for Fixed {
        fn save(&self, _: &State) -> Result<()> {
            Ok(())
        }
    }
    let d = Device::new();
    d.write("dir.md", "x");
    d.write("link.md", "x");
    let remote = Fixed(tree);
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let mut state = State::default();
    let report =
        rt.block_on(sync(&d.vault, &remote, &remote, &mut state, false, "2026-01-02")).unwrap();
    assert_eq!(report.skipped, ["dir.md", "link.md"]);
}
