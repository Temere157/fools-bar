//! The browser's local storage, where the page keeps its copies of the documents.

/// Local storage, under keys scoped to the page's path, so instances served under different paths of one origin keep apart.
pub struct LocalStorage {
    storage: web_sys::Storage,
    prefix: String,
}

impl LocalStorage {
    /// The page's local storage, if the browser lets it have one.
    pub fn new() -> Option<Self> {
        let window = web_sys::window()?;
        let storage = window.local_storage().ok()??;
        let path = window.location().pathname().ok()?;
        // The page's directory, so it's the same whether the page is reached as itself or as the directory's index.
        let dir = &path[..=path.rfind('/')?];
        Some(Self {
            storage,
            prefix: format!("fools-bar:{dir}:"),
        })
    }
}

/// Local storage only holds strings, so each byte is kept as the character with its value, which costs less than base64 as browsers count storage in UTF-16 code units.
impl crate::Storage for LocalStorage {
    fn get(&self, key: &str) -> Option<Vec<u8>> {
        let text = self
            .storage
            .get_item(&format!("{}{key}", self.prefix))
            .ok()??;
        text.chars().map(|c| u8::try_from(c).ok()).collect()
    }

    fn set(&self, key: &str, value: &[u8]) -> bool {
        let text: String = value.iter().map(|&b| char::from(b)).collect();
        // Most likely full when it fails; what was stored before, if anything, is kept.
        self.storage
            .set_item(&format!("{}{key}", self.prefix), &text)
            .is_ok()
    }

    fn remove(&self, key: &str) {
        let _ = self.storage.remove_item(&format!("{}{key}", self.prefix));
    }

    fn keys(&self) -> Vec<String> {
        let len = self.storage.length().unwrap_or(0);
        (0..len)
            .filter_map(|i| self.storage.key(i).ok().flatten())
            .filter_map(|k| k.strip_prefix(&self.prefix).map(str::to_owned))
            .collect()
    }
}

/// The local storage key remembering whether sessions' details were last left shown, which no document or server's copies are stored under.
const DETAILS_SHOWN: &str = "details-shown";

/// Whether sessions' details were last left shown beside them, if that was ever changed.
pub fn details_shown() -> Option<bool> {
    use crate::Storage;
    let value = LocalStorage::new()?.get(DETAILS_SHOWN)?;
    Some(value != b"0")
}

/// Remembers whether sessions' details were left shown.
pub fn set_details_shown(shown: bool) {
    use crate::Storage;
    if let Some(storage) = LocalStorage::new() {
        storage.set(DETAILS_SHOWN, if shown { b"1" } else { b"0" });
    }
}

/// The session storage key recording the server versions the page last reloaded for, so it reloads only once for them.
///
/// It's scoped to the page's directory, as local storage is, so instances under different paths of one origin don't share it.
fn reloaded_for_key(window: &web_sys::Window) -> Option<String> {
    let path = window.location().pathname().ok()?;
    let dir = &path[..=path.rfind('/')?];
    Some(format!("fools-bar:{dir}:reloaded-for"))
}

/// Reloads the page for the server's bundle, unless it already reloaded for the same server versions.
pub fn reload(incompatible: &fools_bar_protocol::wire::Incompatible) -> bool {
    let Some(window) = web_sys::window() else {
        return false;
    };
    let versions = format!("{}:{:?}", incompatible.protocol, incompatible.schema);
    // Without a way to remember having reloaded, reloading could go on forever.
    let (Some(session), Some(key)) = (
        window.session_storage().ok().flatten(),
        reloaded_for_key(&window),
    ) else {
        return false;
    };
    if session.get_item(&key).ok().flatten().as_deref() == Some(versions.as_str()) {
        return false;
    }
    session.set_item(&key, &versions).is_ok() && window.location().reload().is_ok()
}

/// Forgets having reloaded, once the page could talk to the server, so a later upgrade reloads again.
pub fn talked_to_server() {
    let Some(window) = web_sys::window() else {
        return;
    };
    if let (Some(session), Some(key)) = (
        window.session_storage().ok().flatten(),
        reloaded_for_key(&window),
    ) {
        let _ = session.remove_item(&key);
    }
}
