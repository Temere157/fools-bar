//! Saved copies of the documents, in the browser's local storage.

use fools_bar_protocol::DocId;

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
    fn load(&self, id: &DocId) -> Option<Vec<u8>> {
        let text = self
            .storage
            .get_item(&format!("{}{id}", self.prefix))
            .ok()??;
        text.chars().map(|c| u8::try_from(c).ok()).collect()
    }

    fn store(&self, id: &DocId, saved: &[u8]) {
        let text: String = saved.iter().map(|&b| char::from(b)).collect();
        if let Err(e) = self
            .storage
            .set_item(&format!("{}{id}", self.prefix), &text)
        {
            // Most likely full; the copy stored before, if any, is kept.
            leptos::logging::warn!("can't store {id}: {e:?}");
        }
    }
}
