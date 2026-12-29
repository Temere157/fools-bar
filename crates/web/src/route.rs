//! The page's URL: the sessions at the UI's root, and a session at `sessions/<id>` under it.
//!
//! Showing a session adds it to the browser's history, so going back and forward moves between what was shown, and a link to a session can be opened wherever a link can, such as in a new tab.
//! The server serves the page at every path but its files and its API, so opening a session's URL opens the page, which shows the session.
//! The page makes the UI's root the base of its relative URLs before referring to anything, so its files and the server's API are found from a session's page as from the root, whatever path a proxy serves the UI under.

use fools_bar_protocol::SessionId;
use leptos::prelude::*;

/// Where a session is shown, relative to the UI's root.
pub fn href(id: &SessionId) -> String {
    format!("sessions/{id}")
}

/// The session a path relative to the UI's root shows, if it's a session's.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn parse(path: &str) -> Option<SessionId> {
    SessionId::parse(path.strip_prefix("sessions/")?.trim_end_matches('/')).ok()
}

/// Whether a click on a link is a plain one, for the page to follow itself, rather than one asking the browser to open the link elsewhere, such as in a new tab.
pub fn plain_click(ev: &leptos::ev::MouseEvent) -> bool {
    ev.button() == 0 && !(ev.ctrl_key() || ev.meta_key() || ev.shift_key() || ev.alt_key())
}

/// The session shown, if any, kept in step with the page's URL.
#[derive(Clone, Copy)]
pub struct Route {
    selected: RwSignal<Option<SessionId>>,
}

impl Route {
    /// Starts with the session the page's URL shows, following the URL as the user goes back and forward.
    pub fn track() -> Self {
        let selected = RwSignal::new(browser::current());
        browser::on_change(move || selected.set(browser::current()));
        Self { selected }
    }

    pub fn selected(self) -> ReadSignal<Option<SessionId>> {
        self.selected.read_only()
    }

    /// Shows a session, as a new entry in the history.
    pub fn open(self, id: SessionId) {
        if self.selected.with_untracked(|s| s.as_ref() == Some(&id)) {
            return;
        }
        // Recorded on the entry, so going back to the sessions from it can tell whether the entry before is them.
        let from_sessions = self.selected.with_untracked(Option::is_none);
        browser::push(&href(&id), from_sessions);
        self.selected.set(Some(id));
    }

    /// Goes back to the sessions: back through the history if the session was opened from them, which on a phone keeps the back gesture from returning to the session, and as a new entry otherwise.
    pub fn back(self) {
        if !browser::back_to_sessions() {
            browser::push("./", false);
            self.selected.set(None);
        }
    }

    /// Shows the sessions in place of the session shown, which is gone, rather than as a new entry.
    pub fn reset(self) {
        browser::replace("./");
        self.selected.set(None);
    }
}

/// The UI's root, the base the page gives its relative URLs.
#[cfg(target_arch = "wasm32")]
pub fn root() -> Option<web_sys::Url> {
    web_sys::Url::new(&document().base_uri().ok()??).ok()
}

#[cfg(target_arch = "wasm32")]
mod browser {
    use fools_bar_protocol::SessionId;
    use leptos::prelude::*;
    use wasm_bindgen::JsValue;

    pub fn current() -> Option<SessionId> {
        let root = super::root()?;
        let path = window().location().pathname().ok()?;
        super::parse(path.strip_prefix(&root.pathname())?)
    }

    pub fn on_change(f: impl Fn() + 'static) {
        let _ = window_event_listener(leptos::ev::popstate, move |_| f());
    }

    pub fn push(href: &str, from_sessions: bool) {
        let _ = window().history().and_then(|h| {
            h.push_state_with_url(&JsValue::from_bool(from_sessions), "", Some(href))
        });
    }

    pub fn replace(href: &str) {
        let _ = window()
            .history()
            .and_then(|h| h.replace_state_with_url(&JsValue::NULL, "", Some(href)));
    }

    /// Goes back if the entry before is the sessions, which the URL changing then shows.
    pub fn back_to_sessions() -> bool {
        let Ok(history) = window().history() else {
            return false;
        };
        history.state().ok().and_then(|s| s.as_bool()) == Some(true) && history.back().is_ok()
    }
}

/// Natively there's no URL or history, so the session shown is just what was last picked.
#[cfg(not(target_arch = "wasm32"))]
mod browser {
    use fools_bar_protocol::SessionId;

    pub fn current() -> Option<SessionId> {
        None
    }

    pub fn on_change(_: impl Fn() + 'static) {}

    pub fn push(_: &str, _: bool) {}

    pub fn replace(_: &str) {}

    pub fn back_to_sessions() -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::{href, parse};
    use fools_bar_protocol::SessionId;

    #[test]
    fn a_session_s_path_shows_it() {
        let id = SessionId::from_bytes([1; 8]);
        assert_eq!(parse(&href(&id)), Some(id.clone()));
        assert_eq!(parse(&format!("{}/", href(&id))), Some(id));
        assert_eq!(parse(""), None);
        assert_eq!(parse("sessions/not-an-id"), None);
        assert_eq!(parse("elsewhere"), None);
    }
}
