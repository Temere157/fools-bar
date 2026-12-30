//! Sessions' repositories: mirrored from where they're hosted, cloned into sandboxes, and their branches pulled back out as patches, or exported for other sessions to import.
//!
//! The server keeps a bare mirror of each repository it's asked for, one for each URL, shared by every session that lists it, and fetches into it with git run on the host.
//! That git only ever runs in a mirror, with a configuration of its own: no system or user configuration, no hooks, no credentials, and every object checked as it's fetched.
//! Its upstream's branches are kept under `refs/upstream/heads`, and each session's under `refs/sessions/<session>/<repository>`, where the commit it was cloned at is kept as `base`, the branches pulled out of it under `heads`, and each export's base and tip under `exports/<id>`.
//!
//! Commits cross into and out of a sandbox only as git bundles on a sandboxed command's standard input and output, so nothing of the mirror but the commits a session wants goes in, and nothing the sandbox wrote but objects and refs, which git checks, comes out.
//! A repository's directory in the workspace is never read from the host, since its configuration can name programs to run and its files can be links to anywhere.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, bail, ensure};
use fools_bar_protocol::schema::{self, Export, Repository, RepositoryState, Session};
use fools_bar_protocol::{DocId, SessionId};
use fools_bar_tools::details::Commit;
use tokio::process::Command as Process;

use crate::sandbox::{self, Ending, Sandboxes};
use crate::store::Store;

/// How long cloning a repository into a sandbox, or bundling a branch to pull it out, may take.
const SANDBOX_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// The largest bundle a sandbox may hand out, beyond which a pull is refused.
const PULL_LIMIT: usize = 64 * 1024 * 1024;

/// Variables of the server's environment passed on to its git, so fetches find the system's certificates and any proxy.
const PASSED_ENV: &[&str] = &[
    "SSL_CERT_FILE",
    "NIX_SSL_CERT_FILE",
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "NO_PROXY",
    "no_proxy",
];

/// The part of the server that tells a session's agents about its repositories.
pub const NOTICE_SOURCE: &str = "repositories";

/// What a session's agents are told of `repository` as it stands: where it's from, and where in the workspace it is or will be.
///
/// Each notice says everything about the repository, so an agent needn't piece it together from earlier ones, which a repository cloned before its addition was noticed never had.
pub fn notice(repository: &Repository) -> String {
    let dir = format!("{}/{}", sandbox::WORKSPACE, repository.name);
    let from = match &repository.branch {
        Some(branch) => format!("{}, branch {branch}", repository.url),
        None => format!("{}, its default branch", repository.url),
    };
    match repository.current_state() {
        RepositoryState::Added => format!(
            "The repository {} was added to this session, from {from}. It will be cloned into {dir} before the next command runs.",
            repository.name
        ),
        RepositoryState::Cloned => format!(
            "The repository {}, from {from}, was cloned into {dir} at commit {}.",
            repository.name,
            repository.base.as_deref().unwrap_or_default()
        ),
        RepositoryState::Failed => format!(
            "The repository {}, from {from}, couldn't be cloned into {dir}: {}. It won't be tried again unless the user adds it again.",
            repository.name,
            repository.error.as_deref().unwrap_or_default()
        ),
    }
}

/// Every repository's mirror, under one directory of the server's state.
pub struct Repositories {
    root: PathBuf,
    git: Option<PathBuf>,
    /// One lock for each mirror and each session, so two fetches into a mirror, or two clones into a session, don't run at once.
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl Repositories {
    /// Mirrors kept under `root`, fetched with the `git` program, or none at all if there's no git, so that cloning fails saying so.
    pub fn new(root: PathBuf, git: Option<PathBuf>) -> Self {
        Self {
            root,
            git,
            locks: Mutex::default(),
        }
    }

    fn lock(&self, key: String) -> Arc<tokio::sync::Mutex<()>> {
        self.locks
            .lock()
            .expect("locks poisoned")
            .entry(key)
            .or_default()
            .clone()
    }

    /// Holds each of `sessions` against anything else pulling out of its sandbox or cloning into it, for as long as what's returned is kept, as their sandboxes and refs are removed once they've been deleted.
    pub async fn hold(&self, sessions: &[SessionId]) -> Vec<tokio::sync::OwnedMutexGuard<()>> {
        let mut guards = Vec::with_capacity(sessions.len());
        for session in sessions {
            guards.push(self.lock(format!("session {session}")).lock_owned().await);
        }
        guards
    }

    fn git(&self) -> anyhow::Result<Git<'_>> {
        let program = self
            .git
            .as_deref()
            .context("this server has no git to clone repositories with")?;
        Ok(Git { program })
    }

    /// Clones each of the session's repositories that hasn't been yet into its sandbox, recording in the session the commit each was cloned at, or why it couldn't be.
    ///
    /// Every tool that runs a command in a sandbox calls it first, so repositories are cloned into a sandbox when it's created, by its first command, and a repository added later is cloned in by the command after.
    /// A repository that couldn't be cloned is left until it's added again, rather than tried before every command.
    pub async fn prepare(
        &self,
        store: &Store,
        sandboxes: &Sandboxes,
        session: &SessionId,
    ) -> anyhow::Result<()> {
        let lock = self.lock(format!("session {session}"));
        let _guard = lock.lock().await;
        let entry = store.get(&DocId::Session(session.clone()))?;
        let repositories = entry.read(Session::read)?.repositories;
        for repository in repositories {
            if repository.base.is_some() || repository.error.is_some() {
                continue;
            }
            let outcome = self.clone_in(sandboxes, session, &repository).await;
            if let Err(e) = &outcome {
                tracing::warn!(
                    "couldn't clone {} into session {session}: {e:#}",
                    repository.url
                );
            }
            let outcome = outcome.map_err(|e| format!("{e:#}"));
            entry.change(|tx| {
                schema::set_repository_cloned(
                    tx,
                    &repository.name,
                    outcome.as_deref().map_err(String::as_str),
                )
            })?;
        }
        Ok(())
    }

    /// Fetches the repository into its mirror and clones it into the session's sandbox, returning the commit it was cloned at.
    async fn clone_in(
        &self,
        sandboxes: &Sandboxes,
        session: &SessionId,
        repository: &Repository,
    ) -> anyhow::Result<String> {
        check_url(&repository.url)?;
        self.check_local(&repository.url)?;
        check_name(&repository.name)?;
        let git = self.git()?;
        let mirror = self.mirror(&repository.url);
        let (branch, base, bundle) = {
            let lock = self.lock(format!("mirror {}", mirror.display()));
            let _guard = lock.lock().await;
            let default = git.fetch(&mirror, &repository.url).await?;
            let branch = match &repository.branch {
                Some(branch) => git.check_branch(branch).await?,
                None => {
                    let default = default.context("the repository has no default branch")?;
                    git.check_branch(&default).await?
                }
            };
            let upstream = format!("refs/upstream/heads/{branch}");
            let base = git
                .run(
                    &mirror,
                    &[
                        "rev-parse",
                        "--verify",
                        "--quiet",
                        &format!("{upstream}^{{commit}}"),
                    ],
                )
                .await
                .ok()
                .with_context(|| format!("the repository has no branch {branch}"))?;
            let base = String::from_utf8(base)?.trim().to_owned();
            // The session's own ref keeps its base in the mirror even if the upstream branch moves on or goes.
            let base_ref = format!("{}/base", session_refs(session, &repository.name));
            git.run(&mirror, &["update-ref", &base_ref, &base]).await?;
            let bundle = git
                .run(&mirror, &["bundle", "create", "-q", "-", &upstream])
                .await?;
            (branch, base, bundle)
        };

        let finished = sandboxes
            .run(
                session,
                sandbox::Command {
                    args: [
                        "sh",
                        "-c",
                        CLONE_SCRIPT,
                        "clone",
                        &repository.name,
                        &repository.url,
                        &branch,
                    ]
                    .map(str::to_owned)
                    .to_vec(),
                    dir: String::new(),
                    env: Vec::new(),
                    stdin: bundle,
                    timeout: SANDBOX_TIMEOUT,
                    combine_output: true,
                    limit: 16 * 1024,
                },
            )
            .await?;
        ensure!(
            finished.ending == Ending::Exited(0),
            "cloning into the sandbox failed: {}",
            finished.stdout.lossy().trim()
        );
        Ok(base)
    }

    /// Pulls a branch of a session's repository out of its sandbox into the mirror, returning the commits on it after the session's base as `git format-patch` writes them.
    ///
    /// Without a branch, it's the one checked out in the sandbox.
    /// A branch with no commits after the base gives an empty patch.
    pub async fn patch(
        &self,
        store: &Store,
        sandboxes: &Sandboxes,
        session: &SessionId,
        name: &str,
        branch: Option<&str>,
    ) -> anyhow::Result<Vec<u8>> {
        let pulled = self.pull(store, sandboxes, session, name, branch).await?;
        self.git()?
            .format_patch(&pulled.mirror, &pulled.base, &pulled.tip)
            .await
    }

    /// Pulls a branch of a session's repository out of its sandbox into the mirror, and keeps its commits after the session's base there as the export `id`, however the branch changes after.
    ///
    /// Without a branch, it's the one checked out in the sandbox.
    /// A branch with no commits after the base can't be exported.
    pub async fn export(
        &self,
        store: &Store,
        sandboxes: &Sandboxes,
        session: &SessionId,
        name: &str,
        branch: Option<&str>,
        id: &str,
    ) -> anyhow::Result<Exported> {
        check_export_id(id)?;
        let git = self.git()?;
        let pulled = self.pull(store, sandboxes, session, name, branch).await?;
        ensure!(
            pulled.tip != pulled.base,
            "{} has no commits after the session's base, {}, to export",
            pulled.branch,
            pulled.base
        );
        let refs = export_refs(session, name, id);
        let lock = self.lock(format!("mirror {}", pulled.mirror.display()));
        let _guard = lock.lock().await;
        // An export never moves once made: one run again after a crash, or under an id a provider gave twice, keeps what it first held.
        let (base, tip) = match git.commit(&pulled.mirror, &format!("{refs}/tip")).await? {
            Some(tip) => {
                let base = git
                    .commit(&pulled.mirror, &format!("{refs}/base"))
                    .await?
                    .with_context(|| format!("the export {id} has a tip but no base"))?;
                (base, tip)
            }
            None => {
                // The base first, so an export with a tip always has its base.
                git.run(
                    &pulled.mirror,
                    &["update-ref", &format!("{refs}/base"), &pulled.base],
                )
                .await?;
                // An empty old value creates the ref only if it isn't there.
                git.run(
                    &pulled.mirror,
                    &["update-ref", &format!("{refs}/tip"), &pulled.tip, ""],
                )
                .await?;
                (pulled.base, pulled.tip)
            }
        };
        let commits = git.commits(&pulled.mirror, &base, &tip).await?;
        Ok(Exported {
            url: pulled.url,
            branch: pulled.branch,
            base,
            tip,
            commits,
        })
    }

    /// The commits of `export`, made in `session`, as `git format-patch` writes them.
    ///
    /// They're read from the export's refs in the mirror, which only the server writes, so the patch is the same however often it's asked for.
    pub async fn export_patch(
        &self,
        session: &SessionId,
        export: &Export,
    ) -> anyhow::Result<Vec<u8>> {
        let git = self.git()?;
        let mirror = self.mirror(&export.url);
        let (base, tip) = self.export_commits(&git, &mirror, session, export).await?;
        git.format_patch(&mirror, &base, &tip).await
    }

    /// Deletes the refs of every one of `sessions` in every mirror, its base, the branches pulled out of it and its exports, for sessions that have been deleted.
    ///
    /// Every mirror is looked through, rather than those of the repositories a session listed, so it works from the session's id alone after its document is gone.
    /// Their commits stay in the mirror until git collects them, as other sessions may have the same ones.
    pub async fn remove_sessions(&self, sessions: &[SessionId]) -> anyhow::Result<()> {
        if sessions.is_empty() {
            return Ok(());
        }
        // A server without git never made any refs.
        let Ok(git) = self.git() else {
            return Ok(());
        };
        let mut entries = match tokio::fs::read_dir(&self.root).await {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => {
                return Err(e).with_context(|| format!("listing {}", self.root.display()));
            }
        };
        while let Some(entry) = entries.next_entry().await? {
            let mirror = entry.path();
            if !mirror.join("HEAD").exists() {
                continue;
            }
            let lock = self.lock(format!("mirror {}", mirror.display()));
            let _guard = lock.lock().await;
            let listed = git
                .run(
                    &mirror,
                    &["for-each-ref", "--format=%(refname)", "refs/sessions/"],
                )
                .await?;
            for reference in String::from_utf8_lossy(&listed).lines() {
                let session = reference
                    .strip_prefix("refs/sessions/")
                    .and_then(|r| r.split('/').next());
                if sessions.iter().any(|s| Some(s.as_str()) == session) {
                    git.run(&mirror, &["update-ref", "-d", reference]).await?;
                }
            }
        }
        Ok(())
    }

    /// Brings the commits of `export`, made in the session `from`, into the clone of the same repository in the session `into`, as the ref `refs/imports/<from>/<id>`.
    ///
    /// Commits are sent as a bundle from the mirror holding everything the export's tip needs that isn't in the clone's base, so the clone needn't have the export's base, and the commits keep their ids.
    pub async fn import(
        &self,
        store: &Store,
        sandboxes: &Sandboxes,
        from: &SessionId,
        export: &Export,
        into: &SessionId,
    ) -> anyhow::Result<Imported> {
        let git = self.git()?;
        let repositories = store
            .get(&DocId::Session(into.clone()))?
            .read(Session::read)?
            .repositories;
        let repository = repositories
            .iter()
            .filter(|r| r.url == export.url)
            .find(|r| r.base.is_some())
            .with_context(|| match repositories.iter().find(|r| r.url == export.url) {
                Some(r) => format!(
                    "this session's repository {}, from {}, hasn't been cloned into the sandbox",
                    r.name, r.url
                ),
                None => format!(
                    "this session has no repository from {}, which the export was made from",
                    export.url
                ),
            })?;
        let mirror = self.mirror(&export.url);
        let (base, tip, bundle, commits) = {
            let lock = self.lock(format!("mirror {}", mirror.display()));
            let _guard = lock.lock().await;
            let (base, tip) = self.export_commits(&git, &mirror, from, export).await?;
            let clone_base = git
                .commit(
                    &mirror,
                    &format!("{}/base", session_refs(into, &repository.name)),
                )
                .await?
                .with_context(|| {
                    format!("{} hasn't been cloned into the sandbox", repository.name)
                })?;
            let tip_ref = format!("{}/tip", export_refs(from, &export.repository, &export.id));
            // A tip the clone already has needs nothing sent, and git refuses to make an empty bundle.
            let has = git
                .run(&mirror, &["merge-base", "--is-ancestor", &tip, &clone_base])
                .await
                .is_ok();
            let bundle = if has {
                Vec::new()
            } else {
                git.run(
                    &mirror,
                    &[
                        "bundle",
                        "create",
                        "-q",
                        "-",
                        &tip_ref,
                        &format!("^{clone_base}"),
                    ],
                )
                .await?
            };
            let commits = git.commits(&mirror, &base, &tip).await?;
            (base, tip, bundle, commits)
        };
        // Named for the session too, so exports with the same id from different sessions don't overwrite each other.
        let reference = format!("imports/{from}/{}", export.id);
        let tip_ref = format!("{}/tip", export_refs(from, &export.repository, &export.id));
        let finished = sandboxes
            .run(
                into,
                sandbox::Command {
                    stdin: bundle,
                    combine_output: true,
                    ..in_repository(
                        &repository.name,
                        &[
                            "sh",
                            "-c",
                            IMPORT_SCRIPT,
                            "import",
                            &tip_ref,
                            &format!("refs/{reference}"),
                            &tip,
                        ],
                    )
                },
            )
            .await?;
        ensure!(
            finished.ending == Ending::Exited(0),
            "fetching the export into the sandbox failed: {}",
            shorten(finished.stdout.lossy().trim())
        );
        Ok(Imported {
            repository: repository.name.clone(),
            reference,
            base,
            tip,
            commits,
        })
    }

    /// The base and tip of `export`, from its refs in the mirror.
    async fn export_commits(
        &self,
        git: &Git<'_>,
        mirror: &Path,
        session: &SessionId,
        export: &Export,
    ) -> anyhow::Result<(String, String)> {
        check_export_id(&export.id)?;
        check_name(&export.repository)?;
        let gone = || {
            NotFound(format!(
                "the export {} has no commits in the mirror",
                export.id
            ))
        };
        if !mirror.join("HEAD").exists() {
            return Err(gone().into());
        }
        let refs = export_refs(session, &export.repository, &export.id);
        let base = git
            .commit(mirror, &format!("{refs}/base"))
            .await?
            .ok_or_else(gone)?;
        let tip = git
            .commit(mirror, &format!("{refs}/tip"))
            .await?
            .ok_or_else(gone)?;
        Ok((base, tip))
    }

    /// Pulls a branch of a session's repository out of its sandbox into the session's refs in the mirror.
    ///
    /// Without a branch, it's the one checked out in the sandbox.
    /// A branch with no commits after the base is left where it was in the mirror, and its tip given as the base.
    async fn pull(
        &self,
        store: &Store,
        sandboxes: &Sandboxes,
        session: &SessionId,
        name: &str,
        branch: Option<&str>,
    ) -> anyhow::Result<Pulled> {
        let git = self.git()?;
        // Held so a session deleted meanwhile isn't removed as its branch is pulled, or pulled from once it's been removed, which the store refuses below.
        let lock = self.lock(format!("session {session}"));
        let _guard = lock.lock().await;
        let entry = store.get(&DocId::Session(session.clone()))?;
        let repository = entry
            .read(Session::read)?
            .repositories
            .into_iter()
            .find(|r| r.name == name)
            .ok_or_else(|| NotFound(format!("the session has no repository {name}")))?;
        let mirror = self.mirror(&repository.url);
        if repository.base.is_none() || !mirror.join("HEAD").exists() {
            return Err(NotFound(format!("{name} hasn't been cloned into the sandbox yet")).into());
        }
        // The base is read from the session's ref in the mirror, which only the server writes, rather than from the document.
        let base_ref = format!("{}/base", session_refs(session, name));
        let base = git
            .run(
                &mirror,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    "--end-of-options",
                    &format!("{base_ref}^{{commit}}"),
                ],
            )
            .await
            .ok()
            .ok_or_else(|| NotFound(format!("{name} hasn't been cloned into the sandbox yet")))?;
        let base = String::from_utf8(base)?.trim().to_owned();
        ensure!(
            base.len() >= 40 && base.bytes().all(|b| b.is_ascii_hexdigit()),
            "the mirror's base for {name} isn't a commit id: {base:?}"
        );
        let branch = match branch {
            Some(branch) => branch.to_owned(),
            None => {
                let finished = sandboxes
                    .run(
                        session,
                        in_repository(name, &["git", "symbolic-ref", "-q", "--short", "HEAD"]),
                    )
                    .await?;
                ensure!(
                    finished.ending == Ending::Exited(0),
                    "{name} has no branch checked out"
                );
                String::from_utf8_lossy(&finished.stdout.head)
                    .trim()
                    .to_owned()
            }
        };
        let branch = git.check_branch(&branch).await?;

        let finished = sandboxes
            .run(
                session,
                sandbox::Command {
                    combine_output: false,
                    limit: PULL_LIMIT + 1,
                    ..in_repository(name, &["sh", "-c", PULL_SCRIPT, "pull", &branch, &base])
                },
            )
            .await?;
        match finished.ending {
            Ending::Exited(0) => {}
            Ending::Exited(3) => {
                return Ok(Pulled {
                    mirror,
                    url: repository.url,
                    branch,
                    tip: base.clone(),
                    base,
                });
            }
            _ => bail!(
                "bundling {branch} in the sandbox failed: {}",
                shorten(finished.stderr.lossy().trim())
            ),
        }
        let bundle = finished.stdout;
        ensure!(
            bundle.dropped == 0 && bundle.head.len() <= PULL_LIMIT,
            "{branch} is more than {} MiB to pull out",
            PULL_LIMIT / 1024 / 1024
        );

        let lock = self.lock(format!("mirror {}", mirror.display()));
        let _guard = lock.lock().await;
        remove_stale_bundles(&mirror).await;
        let pulled = format!("{}/heads/{branch}", session_refs(session, name));
        let file = mirror.join(format!("pull-{}.bundle", unique()));
        tokio::fs::write(&file, &bundle.head).await?;
        let fetched = git
            .run(
                &mirror,
                &[
                    "fetch",
                    "--quiet",
                    "--no-tags",
                    "--no-write-fetch-head",
                    "--",
                    path_str(&file)?,
                    &format!("+refs/heads/{branch}:{pulled}"),
                ],
            )
            .await;
        let _ = tokio::fs::remove_file(&file).await;
        fetched.with_context(|| format!("fetching {branch} from the sandbox's bundle"))?;
        let tip = git
            .commit(&mirror, &pulled)
            .await?
            .with_context(|| format!("the bundle of {branch} held no {branch}"))?;
        Ok(Pulled {
            mirror,
            url: repository.url,
            branch,
            base,
            tip,
        })
    }

    /// Where the mirror of the repository at `url` is.
    fn mirror(&self, url: &str) -> PathBuf {
        self.root.join(format!("{}.git", mirror_name(url)))
    }

    /// Refuses a `file://` URL leading into the server's state, such as a sandbox's own clone, whose configuration the sandbox wrote.
    fn check_local(&self, url: &str) -> anyhow::Result<()> {
        let Some(path) = url.strip_prefix("file://") else {
            return Ok(());
        };
        let Some(state) = self.root.parent() else {
            return Ok(());
        };
        let state = std::fs::canonicalize(state).unwrap_or_else(|_| state.to_owned());
        // A path that doesn't exist fails to fetch anyway.
        if let Ok(path) = std::fs::canonicalize(path) {
            ensure!(
                !path.starts_with(&state),
                "{url:?} is in the server's own state, which can't be cloned"
            );
        }
        Ok(())
    }
}

/// Clones the bundle on standard input into a directory of the workspace: `$1` is the directory, `$2` the URL its `origin` names, and `$3` the branch.
///
/// The clone is made beside its directory and moved into place once it's whole, so one cut off partway is started over rather than left half made.
const CLONE_SCRIPT: &str = r#"set -eu
name=$1 url=$2 branch=$3
tmp=".$name.cloning"
if [ -e "$name" ]; then echo "$name already exists in the workspace" >&2; exit 1; fi
rm -rf -- "$tmp"
cat > /tmp/clone.bundle
git init -q -b "$branch" -- "$tmp"
cd -- "$tmp"
git remote add origin "$url"
git fetch -q /tmp/clone.bundle "refs/upstream/heads/$branch:refs/remotes/origin/$branch"
git checkout -q -B "$branch" "refs/remotes/origin/$branch"
git branch -q --set-upstream-to="origin/$branch"
cd ..
mv -- "$tmp" "$name"
"#;

/// Writes a bundle of branch `$1`, holding the commits after `$2`, to standard output, or exits with 3 if there are none.
const PULL_SCRIPT: &str = r#"set -eu
ref="refs/heads/$1" base=$2
if ! git rev-parse -q --verify "$ref^{commit}" >/dev/null; then echo "there's no branch $1" >&2; exit 2; fi
if [ -z "$(git rev-list -n 1 "$base..$ref")" ]; then exit 3; fi
git bundle create -q - "$ref" "^$base"
"#;

/// Fetches the bundle on standard input into the ref `$2`, from its ref `$1`, checking it's the commit `$3`; with nothing on standard input, the sandbox already has the commit, and the ref is just set to it.
const IMPORT_SCRIPT: &str = r#"set -eu
src=$1 dest=$2 tip=$3
cat > /tmp/import.bundle
if [ -s /tmp/import.bundle ]; then
  git fetch -q --no-tags /tmp/import.bundle "+$src:$dest"
else
  git update-ref "$dest" "$tip"
fi
if [ "$(git rev-parse --verify -q "$dest^{commit}")" != "$tip" ]; then echo "$dest isn't $tip after fetching it" >&2; exit 1; fi
"#;

/// A branch pulled out of a session's sandbox into its refs in the mirror.
struct Pulled {
    mirror: PathBuf,
    /// The URL of the repository it was pulled from, whose mirror it's in.
    url: String,
    branch: String,
    /// The session's base for the repository.
    base: String,
    /// The branch's tip, the same as the base if it has no commits after it.
    tip: String,
}

/// What an export kept of a branch.
pub struct Exported {
    /// The URL of the repository it was taken from, whose mirror keeps it.
    pub url: String,
    pub branch: String,
    pub base: String,
    pub tip: String,
    /// Its commits after the base, oldest first.
    pub commits: Vec<Commit>,
}

/// What an import brought into a session's clone of a repository.
pub struct Imported {
    /// The name of the session's repository it was brought into.
    pub repository: String,
    /// The ref it was fetched to, short of `refs/`.
    pub reference: String,
    pub base: String,
    pub tip: String,
    /// Its commits after the base, oldest first.
    pub commits: Vec<Commit>,
}

/// Where in a mirror the export `id` of the session's repository `name` is kept: its base and tip, under `base` and `tip`.
fn export_refs(session: &SessionId, name: &str, id: &str) -> String {
    format!("{}/exports/{id}", session_refs(session, name))
}

/// Refuses an export's id that the server wouldn't have made, before it's used in a ref.
fn check_export_id(id: &str) -> anyhow::Result<()> {
    ensure!(
        !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric()),
        "{id:?} isn't an export's id"
    );
    Ok(())
}

/// A command run with its working directory in the repository `name`, its output kept apart.
fn in_repository(name: &str, args: &[&str]) -> sandbox::Command {
    sandbox::Command {
        args: args.iter().map(|&a| a.to_owned()).collect(),
        dir: name.to_owned(),
        env: Vec::new(),
        stdin: Vec::new(),
        timeout: SANDBOX_TIMEOUT,
        combine_output: false,
        limit: 16 * 1024,
    }
}

/// Where in a mirror the session's refs for its repository `name` are kept.
fn session_refs(session: &SessionId, name: &str) -> String {
    format!("refs/sessions/{session}/{name}")
}

/// Refuses URLs the server won't fetch: only HTTPS, and local repositories by `file://` URL, which only clients can add, as tests and the user's own repositories need.
fn check_url(url: &str) -> anyhow::Result<()> {
    ensure!(
        url.starts_with("https://") || url.starts_with("file:///"),
        "only https:// and file:// repositories can be cloned, not {url:?}"
    );
    ensure!(
        !url.chars().any(char::is_control),
        "the URL {url:?} has control characters in it"
    );
    Ok(())
}

/// Refuses directory names a client shouldn't have chosen, as [`Repository::name_for`] never would.
fn check_name(name: &str) -> anyhow::Result<()> {
    ensure!(
        !name.is_empty()
            && !name.starts_with('.')
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')),
        "{name:?} can't be a repository's directory"
    );
    Ok(())
}

/// `url` as a file name: letters, digits, `-` and `.` as they are, and every other byte as `_` and its hex, so different URLs never share a mirror.
fn escape(url: &str) -> String {
    url.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b == b'-' || b == b'.' {
                (b as char).to_string()
            } else {
                format!("_{b:02x}")
            }
        })
        .collect()
}

/// The error for a repository, or a clone of it, that the session doesn't have, which the HTTP routes answer with 404.
#[derive(Debug)]
pub struct NotFound(String);

impl std::fmt::Display for NotFound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NotFound {}

/// `text` cut to a few kilobytes, for an error message.
fn shorten(text: &str) -> &str {
    let mut end = text.len().min(4096);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Removes bundles a pull cut off by a crash left in the mirror; the caller holds the mirror's lock, so none is in use.
async fn remove_stale_bundles(mirror: &Path) {
    let Ok(mut entries) = tokio::fs::read_dir(mirror).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("pull-") && name.ends_with(".bundle") {
            let _ = tokio::fs::remove_file(entry.path()).await;
        }
    }
}

/// The name of the mirror of the repository at `url`: the URL [escaped](escape), or for one too long to be a file's name, the start of it and a hash of the whole.
fn mirror_name(url: &str) -> String {
    let escaped = escape(url);
    if escaped.len() <= 200 {
        return escaped;
    }
    // FNV-1a, written out so the name never changes with a library's hasher.
    let hash = url.bytes().fold(0xcbf2_9ce4_8422_2325u64, |hash, b| {
        (hash ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    let mut start = 150;
    while !escaped.is_char_boundary(start) {
        start -= 1;
    }
    format!("{}_{hash:016x}", &escaped[..start])
}

/// A name no other temporary file of this process has.
fn unique() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

fn path_str(path: &Path) -> anyhow::Result<&str> {
    path.to_str()
        .with_context(|| format!("{} isn't UTF-8", path.display()))
}

/// The server's git, run with none of the host's configuration.
struct Git<'a> {
    program: &'a Path,
}

impl Git<'_> {
    /// Runs git in the mirror `dir`, returning its standard output, or failing with its standard error.
    async fn run(&self, dir: &Path, args: &[&str]) -> anyhow::Result<Vec<u8>> {
        self.run_with(dir, args, &[]).await
    }

    async fn run_with(
        &self,
        dir: &Path,
        args: &[&str],
        env: &[(&str, &str)],
    ) -> anyhow::Result<Vec<u8>> {
        let mut process = Process::new(self.program);
        process
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "transfer.fsckObjects=true",
                "-c",
                "protocol.allow=never",
                "-c",
                "protocol.https.allow=always",
                "-c",
                "protocol.file.allow=always",
                "-c",
                "credential.helper=",
                "-c",
                "core.askPass=",
            ])
            .args(args)
            .env_clear()
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("HOME", dir)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        process.envs(env.iter().copied());
        for name in PASSED_ENV {
            if let Some(value) = std::env::var_os(name) {
                process.env(name, value);
            }
        }
        let output = process
            .output()
            .await
            .with_context(|| format!("starting {}", self.program.display()))?;
        ensure!(
            output.status.success(),
            "git {} failed: {}",
            args.first().copied().unwrap_or_default(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
        Ok(output.stdout)
    }

    /// Runs git outside any repository, so it reads none's configuration.
    async fn run_outside(&self, args: &[&str]) -> anyhow::Result<Vec<u8>> {
        self.run_with(Path::new("/"), args, &[("GIT_DIR", "/dev/null")])
            .await
    }

    /// Fetches the upstream's branches into the mirror `dir`, creating it if it's the first fetch, and returns the upstream's default branch, if it has one.
    async fn fetch(&self, dir: &Path, url: &str) -> anyhow::Result<Option<String>> {
        if !dir.join("HEAD").exists() {
            tokio::fs::create_dir_all(dir).await?;
            self.run(dir, &["init", "--quiet", "--bare"]).await?;
        }
        let heads = self
            .run(dir, &["ls-remote", "--symref", "--", url, "HEAD"])
            .await?;
        let default = String::from_utf8_lossy(&heads).lines().find_map(|line| {
            line.strip_prefix("ref: refs/heads/")?
                .strip_suffix("\tHEAD")
                .map(str::to_owned)
        });
        self.run(
            dir,
            &[
                "fetch",
                "--quiet",
                "--prune",
                "--no-tags",
                "--no-write-fetch-head",
                "--",
                url,
                "+refs/heads/*:refs/upstream/heads/*",
            ],
        )
        .await?;
        Ok(default)
    }

    /// The commit `rev` names in the mirror `dir`, or `None` if it names none.
    async fn commit(&self, dir: &Path, rev: &str) -> anyhow::Result<Option<String>> {
        let Ok(id) = self
            .run(
                dir,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    "--end-of-options",
                    &format!("{rev}^{{commit}}"),
                ],
            )
            .await
        else {
            return Ok(None);
        };
        let id = String::from_utf8(id)?.trim().to_owned();
        ensure!(
            id.len() >= 40 && id.bytes().all(|b| b.is_ascii_hexdigit()),
            "{rev} isn't a commit id: {id:?}"
        );
        Ok(Some(id))
    }

    /// The commits after `base` up to `tip` in the mirror `dir`, oldest first.
    async fn commits(&self, dir: &Path, base: &str, tip: &str) -> anyhow::Result<Vec<Commit>> {
        let log = self
            .run(
                dir,
                &[
                    "log",
                    "--reverse",
                    "--format=%H %s",
                    "--end-of-options",
                    &format!("{base}..{tip}"),
                ],
            )
            .await?;
        Ok(String::from_utf8_lossy(&log)
            .lines()
            .map(|line| {
                let (id, subject) = line.split_once(' ').unwrap_or((line, ""));
                Commit {
                    id: id.to_owned(),
                    subject: subject.to_owned(),
                }
            })
            .collect())
    }

    /// The commits after `base` up to `tip` in the mirror `dir`, as `git format-patch` writes them, with nothing a repository could configure, such as a diff driver, run.
    async fn format_patch(&self, dir: &Path, base: &str, tip: &str) -> anyhow::Result<Vec<u8>> {
        if base == tip {
            return Ok(Vec::new());
        }
        self.run(
            dir,
            &[
                "format-patch",
                "--stdout",
                "--no-ext-diff",
                "--no-textconv",
                "--end-of-options",
                &format!("{base}..{tip}"),
            ],
        )
        .await
    }

    /// `branch` if git accepts it as a branch's name.
    async fn check_branch(&self, branch: &str) -> anyhow::Result<String> {
        ensure!(
            !branch.starts_with('-') && !branch.starts_with('@'),
            "{branch:?} isn't a branch's name"
        );
        let checked = self
            .run_outside(&["check-ref-format", "--branch", branch])
            .await
            .ok()
            .with_context(|| format!("{branch:?} isn't a branch's name"))?;
        let checked = String::from_utf8(checked)?.trim().to_owned();
        ensure!(checked == branch, "{branch:?} isn't a branch's name");
        Ok(checked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gives_each_url_its_own_mirror() {
        assert_eq!(escape("https://h/a_b"), "https_3a_2f_2fh_2fa_5fb");
        assert_ne!(escape("https://h/a/b"), escape("https://h/a_b"));
        let long = format!("https://h/{}", "a/".repeat(100));
        let name = mirror_name(&long);
        assert!(name.len() < 200 && name.starts_with("https_3a"), "{name}");
        assert_ne!(name, mirror_name(&format!("{long}b")));
        assert_eq!(mirror_name("https://h/b"), escape("https://h/b"));
    }

    #[test]
    fn fetches_only_https_and_local_repositories() {
        assert!(check_url("https://github.com/a/b").is_ok());
        assert!(check_url("file:///srv/b").is_ok());
        for url in [
            "http://h/b",
            "ssh://h/b",
            "ext::sh -c x",
            "-u/b",
            "/srv/b",
            "file://h/b",
        ] {
            assert!(check_url(url).is_err(), "{url}");
        }
    }

    #[test]
    fn refuses_directories_out_of_the_workspace() {
        assert!(check_name("fools-bar.rs_2").is_ok());
        for name in ["", ".", "..", ".git", "a/b", "a b"] {
            assert!(check_name(name).is_err(), "{name:?}");
        }
    }
}
