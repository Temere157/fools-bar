//! The page's copies of the documents, kept between visits under the server they came from.
//!
//! Every copy of a document merges with every other, so copies from one server's state are kept apart from another's, and only those of the server the page last reached are shown or synced.
//! Copies of other servers are kept rather than deleted, so messages posted to a server that turns out to be gone are still there if it comes back, but they're the first removed when a copy doesn't fit.

use fools_bar_protocol::{DocId, ServerId};

/// Somewhere to keep values between visits, as the browser's local storage does.
pub trait Storage {
    fn get(&self, key: &str) -> Option<Vec<u8>>;
    /// Returns whether the value fit.
    fn set(&self, key: &str, value: &[u8]) -> bool;
    fn remove(&self, key: &str);
    fn keys(&self) -> Vec<String>;
}

/// The key listing the servers whose copies are kept, one per line, the one reached longest ago first.
const SERVERS: &str = "servers";

pub struct Copies {
    storage: Box<dyn Storage>,
}

/// A set of copies that can be removed to make room.
enum Set {
    Server(ServerId),
    /// Copies from before the page reached any server, left over once it has.
    Unknown,
}

impl Copies {
    pub fn new(storage: Box<dyn Storage>) -> Self {
        Self { storage }
    }

    /// The servers with copies kept, the one reached longest ago first.
    fn servers(&self) -> Vec<ServerId> {
        let Some(list) = self.storage.get(SERVERS) else {
            return Vec::new();
        };
        String::from_utf8_lossy(&list)
            .lines()
            .filter_map(|l| ServerId::parse(l).ok())
            .collect()
    }

    fn set_servers(&self, servers: &[ServerId]) {
        let list: String = servers.iter().map(|s| format!("{s}\n")).collect();
        if !self.storage.set(SERVERS, list.as_bytes()) {
            leptos::logging::warn!("can't store the list of servers");
        }
    }

    /// The server the page last reached, whose copies it shows.
    pub fn server(&self) -> Option<ServerId> {
        self.servers().pop()
    }

    /// Records that the page reached `server`.
    ///
    /// Copies stored before servers had ids, or before the page first reached one, become the first server's, since that's what they would have merged into.
    pub fn reached(&self, server: &ServerId) {
        let mut servers = self.servers();
        let first = servers.is_empty();
        if servers.last() != Some(server) {
            servers.retain(|s| s != server);
            servers.push(server.clone());
            self.set_servers(&servers);
        }
        if first {
            for key in self.storage.keys() {
                let Some(id) = DocId::from_file_stem(&key) else {
                    continue;
                };
                let Some(saved) = self.storage.get(&key) else {
                    continue;
                };
                // Removed first, so the two never take up room together, and put back if the copy doesn't fit under its server.
                // There are no other servers' copies yet to make room by removing.
                self.storage.remove(&key);
                if !self.storage.set(&key_for(Some(server), &id), &saved) {
                    self.storage.set(&key, &saved);
                }
            }
        }
    }

    /// Removes a copy, such as one of a session that's been deleted.
    pub fn remove(&self, server: Option<&ServerId>, id: &DocId) {
        self.storage.remove(&key_for(server, id));
    }

    pub fn load(&self, server: Option<&ServerId>, id: &DocId) -> Option<Vec<u8>> {
        self.storage.get(&key_for(server, id))
    }

    /// Stores a copy, returning whether it fit.
    ///
    /// It makes room if it must by removing the copies of servers other than its own and the one last reached, those reached longest ago first.
    /// A copy that still doesn't fit is skipped, keeping the one stored before, if any.
    pub fn store(&self, server: Option<&ServerId>, id: &DocId, saved: &[u8]) -> bool {
        let key = key_for(server, id);
        if self.storage.set(&key, saved) {
            return true;
        }
        let current = self.server();
        let keep = |s: &ServerId| Some(s) == server || Some(s) == current.as_ref();
        let mut sets: Vec<Set> = self
            .servers()
            .into_iter()
            .filter(|s| !keep(s))
            .map(Set::Server)
            .collect();
        // Copies whose server never made it onto the list, which can happen when the list itself doesn't fit.
        let listed = self.servers();
        for key in self.storage.keys() {
            if let Some((prefix, _)) = key.split_once(':')
                && let Ok(s) = ServerId::parse(prefix)
                && !keep(&s)
                && !listed.contains(&s)
                && !sets
                    .iter()
                    .any(|set| matches!(set, Set::Server(o) if *o == s))
            {
                sets.push(Set::Server(s));
            }
        }
        if server.is_some() && current.is_some() {
            sets.push(Set::Unknown);
        }
        for set in sets {
            self.remove_set(&set);
            if self.storage.set(&key, saved) {
                return true;
            }
        }
        leptos::logging::warn!("can't store {id}: there's no room");
        false
    }

    fn remove_set(&self, set: &Set) {
        for key in self.storage.keys() {
            let in_set = match set {
                Set::Server(s) => key
                    .split_once(':')
                    .is_some_and(|(prefix, _)| prefix == s.as_str()),
                Set::Unknown => DocId::from_file_stem(&key).is_some(),
            };
            if in_set {
                self.storage.remove(&key);
            }
        }
        if let Set::Server(s) = set {
            let mut servers = self.servers();
            if servers.contains(s) {
                servers.retain(|o| o != s);
                self.set_servers(&servers);
            }
        }
    }
}

/// Copies of a server's documents are kept under its id, and those from before the page reached any server under the document's name alone.
fn key_for(server: Option<&ServerId>, id: &DocId) -> String {
    match server {
        Some(server) => format!("{server}:{id}"),
        None => id.to_string(),
    }
}
