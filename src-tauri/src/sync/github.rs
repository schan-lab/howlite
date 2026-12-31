//! The `Remote` implementation on top of GitHub's REST API.

use super::engine::{Change, Relation, Remote, RemoteNote, RemoteTree, Result, SyncError};
use crate::vault::{hash, is_note_path};
use base64::Engine;
use reqwest::{Client, Method, Response, StatusCode, header};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;
use tokio::task::JoinSet;

pub const API: &str = "https://api.github.com";

pub fn http() -> Client {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            // Fails only if a provider is already installed, which is fine. Deprecated for
            // lacking post-quantum key exchange; it is the one that builds for all targets.
            #[allow(deprecated)]
            let _ = rustls::crypto::ring::default_provider().install_default();
            let roots = webpki_root_certs::TLS_SERVER_ROOT_CERTS
                .iter()
                .filter_map(|der| reqwest::Certificate::from_der(der).ok());
            let mut client = Client::builder();
            if cfg!(test) {
                // Every test has its own runtime, and a kept connection dies with the one it
                // was opened in. The next test to pick it up would fail.
                client = client.pool_max_idle_per_host(0);
            }
            client
                .user_agent("howlite")
                .tls_certs_only(roots)
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(60))
                .build()
                .expect("static HTTP configuration")
        })
        .clone()
}

pub fn offline(e: reqwest::Error) -> SyncError {
    SyncError::Offline { message: e.without_url().to_string() }
}

fn unexpected(what: &str) -> SyncError {
    SyncError::Remote { message: format!("unexpected answer: {what}") }
}

#[derive(Clone)]
pub struct Api {
    base: String,
    token: String,
}

impl Api {
    pub fn new(base: &str, token: &str) -> Self {
        Api { base: base.into(), token: token.into() }
    }

    async fn send(&self, method: Method, path: &str, body: Option<&Value>, raw: bool) -> Result<Response> {
        let accept = if raw { "application/vnd.github.raw+json" } else { "application/vnd.github+json" };
        let mut request = http()
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(&self.token)
            .header(header::ACCEPT, accept)
            .header("X-GitHub-Api-Version", "2022-11-28");
        if let Some(body) = body {
            request = request.json(body);
        }
        request.send().await.map_err(offline)
    }

    async fn call(&self, method: Method, path: &str, body: Option<&Value>) -> Result<Value> {
        json_body(check(self.send(method, path, body, false).await?).await?).await
    }

    async fn get(&self, path: &str) -> Result<Value> {
        self.call(Method::GET, path, None).await
    }

    pub async fn user(&self) -> Result<User> {
        serde_json::from_value(self.get("/user").await?).map_err(|_| unexpected("user"))
    }

    /// Private repositories the app may use. Public ones are left out so that notes
    /// cannot be published by picking the wrong entry.
    pub async fn repos(&self) -> Result<Vec<Repo>> {
        let mut repos = Vec::new();
        let installations = self.pages("/user/installations", "installations").await?;
        for id in installations.iter().filter_map(|i| i["id"].as_u64()) {
            let path = format!("/user/installations/{id}/repositories");
            for repo in self.pages(&path, "repositories").await? {
                if repo["private"] == true {
                    repos.push(serde_json::from_value(repo).map_err(|_| unexpected("repository"))?);
                }
            }
        }
        repos.sort_by(|a: &Repo, b| a.full_name.cmp(&b.full_name));
        Ok(repos)
    }

    async fn pages(&self, path: &str, key: &str) -> Result<Vec<Value>> {
        let mut all = Vec::new();
        for page in 1..=20 {
            let mut answer = self.get(&format!("{path}?per_page=100&page={page}")).await?;
            let Value::Array(items) = answer[key].take() else { return Err(unexpected(key)) };
            let last = items.len() < 100;
            all.extend(items);
            if last {
                break;
            }
        }
        Ok(all)
    }
}

async fn json_body(response: Response) -> Result<Value> {
    response.json().await.map_err(offline)
}

/// Turns error answers into errors.
async fn check(response: Response) -> Result<Response> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let limited = response.headers().contains_key(header::RETRY_AFTER)
        || response.headers().get("x-ratelimit-remaining").is_some_and(|v| v == "0");
    let message = response
        .json::<Value>()
        .await
        .ok()
        .and_then(|v| v["message"].as_str().map(String::from))
        .unwrap_or_default();
    Err(match status {
        StatusCode::UNAUTHORIZED => SyncError::Auth,
        StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS if limited => {
            SyncError::Offline { message: "rate limited".into() }
        }
        s if s.is_server_error() => SyncError::Offline { message: format!("GitHub: {s}") },
        s => SyncError::Remote { message: format!("{s}: {message}") },
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct User {
    pub login: String,
    pub id: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Repo {
    pub full_name: String,
    pub default_branch: String,
}

pub struct GitHub {
    pub api: Api,
    pub repo: Repo,
    pub user: User,
}

fn text<'a>(value: &'a Value, what: &str) -> Result<&'a str> {
    value.as_str().ok_or_else(|| unexpected(what))
}

impl GitHub {
    fn path(&self, rest: &str) -> String {
        format!("/repos/{}/{rest}", self.repo.full_name)
    }

    fn author(&self) -> Value {
        let User { login, id } = &self.user;
        json!({ "name": login, "email": format!("{id}+{login}@users.noreply.github.com") })
    }

    /// Everything in a tree or commit, with folders expanded.
    async fn entries(&self, sha: &str) -> Result<Vec<Value>> {
        let mut answer = self.api.get(&self.path(&format!("git/trees/{sha}?recursive=1"))).await?;
        if answer["truncated"] != false {
            // Acting on part of a tree would look like deletions.
            return Err(SyncError::Remote { message: "the repository is too large".into() });
        }
        match answer["tree"].take() {
            Value::Array(entries) => Ok(entries),
            _ => Err(unexpected("tree")),
        }
    }

    async fn tree_entry(&self, change: &Change) -> Result<Value> {
        Ok(match change {
            Change::Delete { path } => {
                json!({ "path": path, "mode": "100644", "type": "blob", "sha": null })
            }
            Change::Put { path, content, mode, .. } => match std::str::from_utf8(content) {
                Ok(content) => {
                    json!({ "path": path, "mode": mode, "type": "blob", "content": content })
                }
                Err(_) => {
                    let content = base64::engine::general_purpose::STANDARD.encode(content);
                    let body = json!({ "content": content, "encoding": "base64" });
                    let blob =
                        self.api.call(Method::POST, &self.path("git/blobs"), Some(&body)).await?;
                    json!({ "path": path, "mode": mode, "type": "blob", "sha": blob["sha"] })
                }
            },
        })
    }

    /// Makes sure GitHub stored exactly what we sent, before any commit points at it.
    async fn verify(&self, tree: &str, changes: &[Change]) -> Result<()> {
        let entries = self.entries(tree).await?;
        let stored: HashMap<_, _> =
            entries.iter().map(|e| (e["path"].as_str(), e["sha"].as_str())).collect();
        for change in changes {
            let ok = match change {
                Change::Put { path, sha, .. } => {
                    stored.get(&Some(path.as_str())) == Some(&Some(sha.as_str()))
                }
                Change::Delete { path } => !stored.contains_key(&Some(path.as_str())),
            };
            if !ok {
                return Err(unexpected("tree content"));
            }
        }
        Ok(())
    }
}

impl Remote for GitHub {
    async fn head(&self) -> Result<Option<String>> {
        let path = self.path(&format!("git/ref/heads/{}", self.repo.default_branch));
        let response = self.api.send(Method::GET, &path, None, false).await?;
        // 409 means "no commits yet". A 404 is a missing branch or repository, and must
        // not be taken for an empty one.
        if response.status() == StatusCode::CONFLICT {
            return Ok(None);
        }
        let answer = json_body(check(response).await?).await?;
        Ok(Some(text(&answer["object"]["sha"], "ref")?.into()))
    }

    async fn init(&self) -> Result<String> {
        // Git's own endpoints refuse to work on an empty repository.
        let body = json!({
            "message": "Start notes", "content": "",
            "author": self.author(), "committer": self.author(),
        });
        let answer =
            self.api.call(Method::PUT, &self.path("contents/.gitkeep"), Some(&body)).await?;
        Ok(text(&answer["commit"]["sha"], "commit")?.into())
    }

    async fn relation(&self, old: &str, new: &str) -> Result<Relation> {
        let path = self.path(&format!("compare/{old}...{new}?per_page=1"));
        let response = self.api.send(Method::GET, &path, None, false).await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(Relation::Diverged); // the old commit is gone
        }
        let answer = json_body(check(response).await?).await?;
        match text(&answer["status"], "comparison")? {
            "ahead" | "identical" => Ok(Relation::Ahead),
            "behind" => Ok(Relation::Behind),
            "diverged" => Ok(Relation::Diverged),
            _ => Err(unexpected("comparison")),
        }
    }

    async fn tree(&self, commit: &str) -> Result<RemoteTree> {
        let mut tree = RemoteTree::default();
        for entry in self.entries(commit).await? {
            let path = text(&entry["path"], "tree path")?.to_string();
            let mode = text(&entry["mode"], "tree mode")?.to_string();
            match mode.as_str() {
                "040000" => {
                    tree.folders.insert(path);
                }
                "100644" | "100755" if is_note_path(&path) => {
                    let sha = text(&entry["sha"], "tree entry")?.into();
                    tree.notes.insert(path, RemoteNote { sha, mode });
                }
                _ => {
                    tree.others.insert(path);
                }
            }
        }
        Ok(tree)
    }

    async fn blobs(&self, shas: &[String]) -> Result<HashMap<String, Vec<u8>>> {
        let mut found = HashMap::new();
        // A few at a time: one by one is slow, many trip GitHub's abuse limits.
        for group in shas.chunks(6) {
            let mut requests = JoinSet::new();
            for sha in group.iter().cloned() {
                let (api, path) = (self.api.clone(), self.path(&format!("git/blobs/{sha}")));
                requests.spawn(async move {
                    let response = check(api.send(Method::GET, &path, None, true).await?).await?;
                    let bytes = response.bytes().await.map_err(offline)?.to_vec();
                    if hash(&bytes) != sha {
                        return Err(unexpected("blob content"));
                    }
                    Ok((sha, bytes))
                });
            }
            while let Some(result) = requests.join_next().await {
                let (sha, bytes) =
                    result.map_err(|e| SyncError::Local { message: e.to_string() })??;
                found.insert(sha, bytes);
            }
        }
        Ok(found)
    }

    async fn push(&self, head: &str, changes: &[Change], message: &str) -> Result<Option<String>> {
        let commit = self.api.get(&self.path(&format!("git/commits/{head}"))).await?;
        let mut tree = text(&commit["tree"]["sha"], "commit tree")?.to_string();

        // Build on the existing tree, in pieces small enough for one request each.
        let mut pending = changes.iter().peekable();
        while pending.peek().is_some() {
            let (mut entries, mut size) = (Vec::new(), 0);
            while let Some(change) = pending.peek() {
                let len = if let Change::Put { content, .. } = change { content.len() } else { 0 };
                if !entries.is_empty() && (entries.len() >= 100 || size + len > 4_000_000) {
                    break;
                }
                size += len;
                entries.push(self.tree_entry(change).await?);
                pending.next();
            }
            let body = json!({ "base_tree": tree, "tree": entries });
            let answer = self.api.call(Method::POST, &self.path("git/trees"), Some(&body)).await?;
            tree = text(&answer["sha"], "tree")?.into();
        }
        self.verify(&tree, changes).await?;

        let body = json!({
            "message": message, "tree": tree, "parents": [head],
            "author": self.author(), "committer": self.author(),
        });
        let commit = self.api.call(Method::POST, &self.path("git/commits"), Some(&body)).await?;
        let sha = text(&commit["sha"], "commit")?;

        let path = self.path(&format!("git/refs/heads/{}", self.repo.default_branch));
        let body = json!({ "sha": sha, "force": false });
        let response = self.api.send(Method::PATCH, &path, Some(&body), false).await?;
        match check(response).await {
            Ok(_) => Ok(Some(sha.into())),
            Err(SyncError::Remote { message })
                if message.contains("fast forward") || message.starts_with("409") =>
            {
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{body_partial_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn client(server: &MockServer) -> GitHub {
        GitHub {
            api: Api::new(&server.uri(), "tok"),
            repo: Repo { full_name: "me/notes".into(), default_branch: "main".into() },
            user: User { login: "me".into(), id: 7 },
        }
    }

    async fn on(server: &MockServer, verb: &str, at: &str, status: u16, body: Value) {
        Mock::given(method(verb))
            .and(path(format!("/repos/me/notes/{at}")))
            .and(header("authorization", "Bearer tok"))
            .respond_with(ResponseTemplate::new(status).set_body_json(body))
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn only_a_409_means_empty() {
        for (status, expected) in [
            (409, Ok(None)),
            (401, Err(SyncError::Auth)),
            (404, Err(SyncError::Remote { message: "404 Not Found: m".into() })),
        ] {
            let server = MockServer::start().await;
            on(&server, "GET", "git/ref/heads/main", status, json!({ "message": "m" })).await;
            assert_eq!(client(&server).head().await, expected);
        }
    }

    #[tokio::test]
    async fn a_truncated_tree_is_an_error() {
        let server = MockServer::start().await;
        on(&server, "GET", "git/trees/c", 200, json!({ "truncated": true, "tree": [] })).await;
        assert!(client(&server).tree("c").await.is_err());
    }

    #[tokio::test]
    async fn only_regular_visible_markdown_files_are_notes() {
        let server = MockServer::start().await;
        let entry = |path: &str, mode: &str| json!({ "path": path, "mode": mode, "sha": "s" });
        let tree = json!([
            entry("a.md", "100644"),
            entry("dir", "040000"),
            entry("dir/b.md", "100755"),
            entry("link.md", "120000"),
            entry(".obsidian/x.md", "100644"),
            entry("img.png", "100644")
        ]);
        on(&server, "GET", "git/trees/c", 200, json!({ "truncated": false, "tree": tree })).await;
        let tree = client(&server).tree("c").await.unwrap();
        assert_eq!(tree.notes.keys().collect::<Vec<_>>(), ["a.md", "dir/b.md"]);
        assert_eq!(tree.others.len(), 3);
    }

    async fn push(ref_status: u16, message: &str, stored_sha: &str) -> Result<Option<String>> {
        let server = MockServer::start().await;
        on(&server, "GET", "git/commits/h", 200, json!({ "tree": { "sha": "t0" } })).await;
        let listing = json!([{ "path": "a.md", "mode": "100644", "sha": stored_sha }]);
        on(&server, "GET", "git/trees/t1", 200, json!({ "truncated": false, "tree": listing })).await;
        Mock::given(method("POST"))
            .and(path("/repos/me/notes/git/trees"))
            .and(body_partial_json(json!({ "base_tree": "t0", "tree": [
                { "path": "a.md", "content": "hello\n" }, { "path": "b.md", "sha": null }
            ]})))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "sha": "t1" })))
            .mount(&server)
            .await;
        let me = json!({ "name": "me", "email": "7+me@users.noreply.github.com" });
        Mock::given(method("POST"))
            .and(path("/repos/me/notes/git/commits"))
            .and(body_partial_json(
                json!({ "tree": "t1", "parents": ["h"], "author": me, "committer": me }),
            ))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "sha": "new" })))
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/repos/me/notes/git/refs/heads/main"))
            .and(body_partial_json(json!({ "sha": "new", "force": false })))
            .respond_with(
                ResponseTemplate::new(ref_status).set_body_json(json!({ "message": message })),
            )
            .mount(&server)
            .await;
        let changes = [
            Change::Put {
                path: "a.md".into(),
                content: b"hello\n".into(),
                sha: hash(b"hello\n"),
                mode: "100644".into(),
            },
            Change::Delete { path: "b.md".into() },
        ];
        client(&server).push("h", &changes, "m").await
    }

    #[tokio::test]
    async fn push_is_fast_forward_only_and_verified() {
        let sha = hash(b"hello\n");
        assert_eq!(push(200, "", &sha).await, Ok(Some("new".into())));
        assert_eq!(push(422, "Update is not a fast forward", &sha).await, Ok(None));
        assert!(push(422, "Protected branch", &sha).await.is_err());
        assert!(push(200, "", "something else").await.is_err());
    }

    #[tokio::test]
    async fn damaged_blobs_are_refused() {
        let server = MockServer::start().await;
        let sha = hash(b"right");
        Mock::given(method("GET"))
            .and(path(format!("/repos/me/notes/git/blobs/{sha}")))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(b"wrong"))
            .mount(&server)
            .await;
        assert!(client(&server).blobs(&[sha]).await.is_err());
    }

    /// Real TLS against the real host, without credentials.
    #[tokio::test]
    #[ignore = "needs network"]
    async fn reaches_github() {
        assert_eq!(http().get(format!("{API}/zen")).send().await.unwrap().status(), 200);
    }
}
