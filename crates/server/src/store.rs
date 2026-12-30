//! The server's copies of the documents, each saved to its own file before any change to it is sent anywhere.
//!
//! A file is the document's saved state followed by the changes made since, each appended and synced to disk as it's made.
//! A crash can leave the last append torn; loading drops it, and rewrites the file whole so later appends follow a clean end.
//! Since no change leaves the server before it's on disk, a change a crash loses was never seen by a client, so nothing a client holds can bring it back later.
//!
//! A deleted session's document is removed, file and all, and the store refuses to load or create it again, so neither a client's copy nor anything on the server brings it back; the index's tombstones are what tell the server which those are each time it starts.
//!
//! The documents' directory also holds the state's id, made up the first time the server finds none there, so wiping the documents gives the state a new one and clients don't merge their copies of the old documents into it.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::Context;
use automerge::sync::{self, SyncDoc};
use automerge::transaction::Transaction;
use automerge::{Automerge, ChangeHash, LoadOptions, OnPartialLoad};
use fools_bar_protocol::schema::new_doc;
use fools_bar_protocol::{DocId, ServerId};
use tokio::sync::watch;

/// How many changes are appended to a file before it's rewritten whole.
const APPENDS_BEFORE_COMPACTION: usize = 256;

/// The file in the documents' directory holding the state's id.
const ID_FILE: &str = "id";

pub struct Store {
    dir: PathBuf,
    id: ServerId,
    docs: Mutex<Docs>,
}

#[derive(Default)]
struct Docs {
    loaded: HashMap<DocId, Arc<Entry>>,
    /// The documents removed, which are never loaded or created again.
    gone: HashSet<DocId>,
}

/// The error for a document that has been [removed](Store::remove).
#[derive(Debug)]
pub struct Gone(pub DocId);

impl std::fmt::Display for Gone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} has been deleted", self.0)
    }
}

impl std::error::Error for Gone {}

impl Store {
    pub fn new(dir: &Path) -> anyhow::Result<Self> {
        let dir = dir.join("docs");
        fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        let id = load_id(&dir)?;
        Ok(Self {
            dir,
            id,
            docs: Mutex::default(),
        })
    }

    /// The state's id, which clients check their copies came from.
    pub fn id(&self) -> &ServerId {
        &self.id
    }

    /// The document, loaded from disk the first time it's asked for, or created empty if it has never been saved.
    ///
    /// Fails with [`Gone`] for one that has been removed.
    pub fn get(&self, id: &DocId) -> anyhow::Result<Arc<Entry>> {
        let mut docs = self.docs.lock().expect("store lock poisoned");
        if docs.gone.contains(id) {
            return Err(Gone(id.clone()).into());
        }
        if let Some(entry) = docs.loaded.get(id) {
            return Ok(entry.clone());
        }
        let entry = Arc::new(Entry::load(&self.dir, id)?);
        docs.loaded.insert(id.clone(), entry.clone());
        Ok(entry)
    }

    /// Whether the document has been removed.
    pub fn is_gone(&self, id: &DocId) -> bool {
        self.docs
            .lock()
            .expect("store lock poisoned")
            .gone
            .contains(id)
    }

    /// Removes a document for good: its file is deleted, anything still holding it can no longer change it, and it's never loaded or created again while the server runs.
    ///
    /// Those subscribed to it are notified, and find it [gone](Store::is_gone).
    /// Removing one already removed, or never saved, does nothing more than mark it gone.
    pub fn remove(&self, id: &DocId) -> anyhow::Result<()> {
        let entry = {
            let mut docs = self.docs.lock().expect("store lock poisoned");
            docs.gone.insert(id.clone());
            docs.loaded.remove(id)
        };
        let path = self.dir.join(format!("{}.automerge", id.file_stem()));
        match &entry {
            Some(entry) => {
                entry.lock().gone = true;
                // Told before the file is removed, so they're told even if it can't be.
                entry.changed.send_replace(());
                remove_file(&path)
            }
            None => remove_file(&path),
        }
    }
}

/// Removes a document's file, and any copy a compaction cut off left beside it, if they're there.
fn remove_file(path: &Path) -> anyhow::Result<()> {
    let mut removed = false;
    for path in [path.to_owned(), path.with_extension("automerge.tmp")] {
        match fs::remove_file(&path) {
            Ok(()) => removed = true,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("removing {}", path.display())),
        }
    }
    if removed {
        sync_dir(path)?;
    }
    Ok(())
}

/// One document, shared by everything on the server that reads or changes it.
pub struct Entry {
    state: Mutex<State>,
    changed: watch::Sender<()>,
}

struct State {
    id: DocId,
    doc: Automerge,
    path: PathBuf,
    /// The heads as of the last write, so the next one appends only what came after.
    saved: Vec<ChangeHash>,
    appends: usize,
    /// Whether the document has been removed, after which it's never changed or saved again.
    gone: bool,
}

impl Entry {
    fn load(dir: &Path, id: &DocId) -> anyhow::Result<Self> {
        let path = dir.join(format!("{}.automerge", id.file_stem()));
        let mut state = match fs::read(&path) {
            Ok(bytes) => {
                let doc = Automerge::load_with_options(
                    &bytes,
                    LoadOptions::new().on_partial_load(OnPartialLoad::Ignore),
                )
                .with_context(|| format!("loading {}", path.display()))?;
                let mut state = State {
                    id: id.clone(),
                    saved: doc.get_heads(),
                    doc,
                    path,
                    appends: 0,
                    gone: false,
                };
                state.compact()?;
                state
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => State {
                id: id.clone(),
                doc: new_doc(id),
                path,
                saved: Vec::new(),
                appends: 0,
                gone: false,
            },
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        state.save()?;
        Ok(Self {
            state: Mutex::new(state),
            changed: watch::Sender::new(()),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("document lock poisoned")
    }

    pub fn read<R>(&self, f: impl FnOnce(&Automerge) -> R) -> R {
        f(&self.lock().doc)
    }

    /// Wakes those [subscribed](Self::subscribe) without changing the document, for a change elsewhere that decides what to do with it, such as the session being archived.
    pub fn poke(&self) {
        self.changed.send_replace(());
    }

    /// Edits the document in one transaction, saving the change before anyone hears of it.
    ///
    /// Fails with [`Gone`] once the document has been removed.
    pub fn change<R>(&self, f: impl FnOnce(&mut Transaction<'_>) -> R) -> anyhow::Result<R> {
        let mut state = self.lock();
        if state.gone {
            return Err(Gone(state.id.clone()).into());
        }
        let mut tx = state.doc.transaction();
        let result = f(&mut tx);
        let changed = tx.commit().0.is_some();
        if changed {
            state.save()?;
            drop(state);
            self.changed.send_replace(());
        }
        Ok(result)
    }

    /// Applies a sync message from a peer, saving what it brought before anyone hears of it.
    ///
    /// What a peer sends for a removed document is dropped, as it would only bring the document back.
    pub fn receive(&self, peer: &mut sync::State, message: sync::Message) -> anyhow::Result<()> {
        let mut state = self.lock();
        if state.gone {
            return Ok(());
        }
        let before = state.doc.get_heads();
        state.doc.receive_sync_message(peer, message)?;
        if state.doc.get_heads() != before {
            state.save()?;
            drop(state);
            self.changed.send_replace(());
        }
        Ok(())
    }

    /// The next sync message for a peer, if it's missing anything.
    pub fn sync_message(&self, peer: &mut sync::State) -> Option<sync::Message> {
        self.lock().doc.generate_sync_message(peer)
    }

    /// Notified after each change, once it's saved.
    pub fn subscribe(&self) -> watch::Receiver<()> {
        self.changed.subscribe()
    }
}

impl State {
    fn save(&mut self) -> anyhow::Result<()> {
        let bytes = self.doc.save_after(&self.saved);
        if bytes.is_empty() {
            return Ok(());
        }
        if self.appends >= APPENDS_BEFORE_COMPACTION {
            return self.compact();
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .with_context(|| format!("opening {}", self.path.display()))?;
        file.write_all(&bytes)
            .and_then(|()| file.sync_data())
            .with_context(|| format!("writing {}", self.path.display()))?;
        if self.appends == 0 && self.saved.is_empty() {
            // The file is new: its directory entry needs syncing too.
            sync_dir(&self.path)?;
        }
        self.saved = self.doc.get_heads();
        self.appends += 1;
        Ok(())
    }

    /// Replaces the file with the whole document, atomically.
    fn compact(&mut self) -> anyhow::Result<()> {
        let tmp = self.path.with_extension("automerge.tmp");
        let mut file = File::create(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
        file.write_all(&self.doc.save())
            .and_then(|()| file.sync_all())
            .with_context(|| format!("writing {}", tmp.display()))?;
        fs::rename(&tmp, &self.path)
            .with_context(|| format!("replacing {}", self.path.display()))?;
        sync_dir(&self.path)?;
        self.saved = self.doc.get_heads();
        self.appends = 0;
        Ok(())
    }
}

/// Reads the state's id, making one up and saving it if there's none yet.
fn load_id(dir: &Path) -> anyhow::Result<ServerId> {
    let path = dir.join(ID_FILE);
    match fs::read_to_string(&path) {
        Ok(text) => {
            return ServerId::parse(text.trim())
                .with_context(|| format!("reading {}", path.display()));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    }
    let id = ServerId::random();
    // Written whole and then renamed, so a crash leaves either no id or this one, never a torn one.
    let tmp = path.with_extension("tmp");
    let mut file = File::create(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
    file.write_all(format!("{id}\n").as_bytes())
        .and_then(|()| file.sync_all())
        .with_context(|| format!("writing {}", tmp.display()))?;
    fs::rename(&tmp, &path).with_context(|| format!("creating {}", path.display()))?;
    sync_dir(&path)?;
    tracing::info!("this state's id is {id}");
    Ok(id)
}

fn sync_dir(file: &Path) -> anyhow::Result<()> {
    let dir = file.parent().expect("document files are in a directory");
    File::open(dir)
        .and_then(|d| d.sync_all())
        .with_context(|| format!("syncing {}", dir.display()))
}
