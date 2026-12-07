//! The server's copies of the documents, each saved to its own file before any change to it is sent anywhere.
//!
//! A file is the document's saved state followed by the changes made since, each appended and synced to disk as it's made.
//! A crash can leave the last append torn; loading drops it, and rewrites the file whole so later appends follow a clean end.
//! Since no change leaves the server before it's on disk, a change a crash loses was never seen by a client, so nothing a client holds can bring it back later.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::Context;
use automerge::sync::{self, SyncDoc};
use automerge::transaction::Transaction;
use automerge::{Automerge, ChangeHash, LoadOptions, OnPartialLoad};
use fools_bar_protocol::DocId;
use fools_bar_protocol::schema::new_doc;
use tokio::sync::watch;

/// How many changes are appended to a file before it's rewritten whole.
const APPENDS_BEFORE_COMPACTION: usize = 256;

pub struct Store {
    dir: PathBuf,
    docs: Mutex<HashMap<DocId, Arc<Entry>>>,
}

impl Store {
    pub fn new(dir: &Path) -> anyhow::Result<Self> {
        let dir = dir.join("docs");
        fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        Ok(Self {
            dir,
            docs: Mutex::default(),
        })
    }

    /// The document, loaded from disk the first time it's asked for, or created empty if it has never been saved.
    pub fn get(&self, id: &DocId) -> anyhow::Result<Arc<Entry>> {
        let mut docs = self.docs.lock().expect("store lock poisoned");
        if let Some(entry) = docs.get(id) {
            return Ok(entry.clone());
        }
        let entry = Arc::new(Entry::load(&self.dir, id)?);
        docs.insert(id.clone(), entry.clone());
        Ok(entry)
    }
}

/// One document, shared by everything on the server that reads or changes it.
pub struct Entry {
    state: Mutex<State>,
    changed: watch::Sender<()>,
}

struct State {
    doc: Automerge,
    path: PathBuf,
    /// The heads as of the last write, so the next one appends only what came after.
    saved: Vec<ChangeHash>,
    appends: usize,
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
                    saved: doc.get_heads(),
                    doc,
                    path,
                    appends: 0,
                };
                state.compact()?;
                state
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => State {
                doc: new_doc(id),
                path,
                saved: Vec::new(),
                appends: 0,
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

    /// Edits the document in one transaction, saving the change before anyone hears of it.
    pub fn change<R>(&self, f: impl FnOnce(&mut Transaction<'_>) -> R) -> anyhow::Result<R> {
        let mut state = self.lock();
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
    pub fn receive(&self, peer: &mut sync::State, message: sync::Message) -> anyhow::Result<()> {
        let mut state = self.lock();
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

fn sync_dir(file: &Path) -> anyhow::Result<()> {
    let dir = file.parent().expect("document files are in a directory");
    File::open(dir)
        .and_then(|d| d.sync_all())
        .with_context(|| format!("syncing {}", dir.display()))
}
