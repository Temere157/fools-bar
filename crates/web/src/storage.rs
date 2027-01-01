//! The browser's local storage, where the page keeps its copies of the documents.

/// Local storage, under keys scoped to the UI's root, so instances served under different paths of one origin keep apart.
pub struct LocalStorage {
    storage: web_sys::Storage,
    prefix: String,
}

impl LocalStorage {
    /// The page's local storage, if the browser lets it have one.
    pub fn new() -> Option<Self> {
        let window = web_sys::window()?;
        let storage = window.local_storage().ok()??;
        Some(Self {
            storage,
            prefix: format!("fools-bar:{}:", root_path()?),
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

/// The path of the UI's root, the same for the sessions and each session's page.
fn root_path() -> Option<String> {
    Some(crate::route::root()?.pathname())
}

/// The session storage key recording the server versions the page last reloaded for, so it reloads only once for them.
///
/// It's scoped to the UI's root, as local storage is, so instances under different paths of one origin don't share it.
fn reloaded_for_key() -> Option<String> {
    Some(format!("fools-bar:{}:reloaded-for", root_path()?))
}

/// Reloads the page for the server's bundle, unless it already reloaded for the same server versions.
pub fn reload(incompatible: &fools_bar_protocol::wire::Incompatible) -> bool {
    let Some(window) = web_sys::window() else {
        return false;
    };
    let versions = format!("{}:{:?}", incompatible.protocol, incompatible.schema);
    // Without a way to remember having reloaded, reloading could go on forever.
    let (Some(session), Some(key)) = (window.session_storage().ok().flatten(), reloaded_for_key())
    else {
        return false;
    };
    if session.get_item(&key).ok().flatten().as_deref() == Some(versions.as_str()) {
        return false;
    }
    session.set_item(&key, &versions).is_ok() && window.location().reload().is_ok()
}

/// The version of the web UI this page is, which the page's script records from the bundle it loaded.
pub fn web_version() -> Option<String> {
    let window = web_sys::window()?;
    js_sys::Reflect::get(&window, &"foolsBarWebVersion".into())
        .ok()?
        .as_string()
}

/// The session storage key recording the web UI version the page last reloaded for, so it reloads only once for it.
///
/// Unlike [`reloaded_for_key`], it's kept once the page talks to the server, since a page that reloaded and is still older, such as one a proxy cached, can talk to the server and would otherwise reload on every reconnect.
fn reloaded_for_web_key() -> Option<String> {
    Some(format!("fools-bar:{}:reloaded-for-web", root_path()?))
}

/// Reloads the page for the server's newer web UI, unless a field holds text the user hasn't sent, or it already reloaded for the same version.
pub fn reload_for_web(version: &str) -> bool {
    use wasm_bindgen::JsCast;
    let Some(window) = web_sys::window() else {
        return false;
    };
    let Some(document) = window.document() else {
        return false;
    };
    // Only fields of typed text, since others, such as a checkbox, always hold a value.
    let Ok(fields) = document
        .query_selector_all("textarea, input:not([type]), input[type=text], input[type=search]")
    else {
        return false;
    };
    let typed = (0..fields.length())
        .filter_map(|i| fields.item(i))
        .any(|field| {
            if let Some(input) = field.dyn_ref::<web_sys::HtmlInputElement>() {
                !input.value().is_empty()
            } else if let Some(area) = field.dyn_ref::<web_sys::HtmlTextAreaElement>() {
                !area.value().is_empty()
            } else {
                false
            }
        });
    if typed {
        return false;
    }
    let (Some(session), Some(key)) = (
        window.session_storage().ok().flatten(),
        reloaded_for_web_key(),
    ) else {
        return false;
    };
    if session.get_item(&key).ok().flatten().as_deref() == Some(version) {
        return false;
    }
    session.set_item(&key, version).is_ok() && window.location().reload().is_ok()
}

/// Reloads the page, as the user asked.
pub fn reload_now() {
    if let Some(window) = web_sys::window() {
        let _ = window.location().reload();
    }
}

/// Forgets having reloaded, once the page could talk to the server, so a later upgrade reloads again.
pub fn talked_to_server() {
    let Some(window) = web_sys::window() else {
        return;
    };
    if let (Some(session), Some(key)) =
        (window.session_storage().ok().flatten(), reloaded_for_key())
    {
        let _ = session.remove_item(&key);
    }
}
