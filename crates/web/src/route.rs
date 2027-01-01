//! The page's URL: the sessions at the UI's root, a session at `sessions/<id>` under it and what the user granted it at `sessions/<id>/grants`, the requests waiting on the user at `requests`, the grants held in more than one session at `grants`, and the MCP servers at `mcp`.
//!
//! Showing a session adds it to the browser's history, so going back and forward moves between what was shown, and a link to a session can be opened wherever a link can, such as in a new tab.
//! The server serves the page at every path but its files and its API, so opening a session's URL opens the page, which shows the session.
//! The page makes the UI's root the base of its relative URLs before referring to anything, so its files and the server's API are found from a session's page as from the root, whatever path a proxy serves the UI under.

use fools_bar_protocol::SessionId;
use leptos::prelude::*;

/// What the main part of the page shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Page {
    /// Nothing but the sessions, which on a narrow screen fill the page.
    Sessions,
    Session(SessionId),
    /// What the user granted a session.
    SessionGrants(SessionId),
    /// The requests waiting on the user, from every session.
    Requests,
    /// The grants held in every session, or every session of an agent.
    Grants,
    /// The MCP servers agents can call tools from.
    Mcp,
}

impl Page {
    /// Where the page is, relative to the UI's root.
    pub fn href(&self) -> String {
        match self {
            Page::Sessions => "./".to_owned(),
            Page::Session(id) => href(id),
            Page::SessionGrants(id) => format!("sessions/{id}/grants"),
            Page::Requests => "requests".to_owned(),
            Page::Grants => "grants".to_owned(),
            Page::Mcp => "mcp".to_owned(),
        }
    }

    /// The session the page is about, if it's about one.
    pub fn session(&self) -> Option<&SessionId> {
        match self {
            Page::Session(id) | Page::SessionGrants(id) => Some(id),
            _ => None,
        }
    }
}

/// Where a session is shown, relative to the UI's root.
pub fn href(id: &SessionId) -> String {
    format!("sessions/{id}")
}

/// The page a path relative to the UI's root shows, the sessions if it's none of the others.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn parse(path: &str) -> Page {
    let path = path.trim_end_matches('/');
    match path {
        "requests" => return Page::Requests,
        "grants" => return Page::Grants,
        "mcp" => return Page::Mcp,
        _ => {}
    }
    let Some(rest) = path.strip_prefix("sessions/") else {
        return Page::Sessions;
    };
    let (id, grants) = match rest.strip_suffix("/grants") {
        Some(id) => (id, true),
        None => (rest, false),
    };
    match SessionId::parse(id) {
        Ok(id) if grants => Page::SessionGrants(id),
        Ok(id) => Page::Session(id),
        Err(_) => Page::Sessions,
    }
}

/// Whether a click on a link is a plain one, for the page to follow itself, rather than one asking the browser to open the link elsewhere, such as in a new tab.
pub fn plain_click(ev: &leptos::ev::MouseEvent) -> bool {
    ev.button() == 0 && !(ev.ctrl_key() || ev.meta_key() || ev.shift_key() || ev.alt_key())
}

/// The page shown, kept in step with the page's URL.
#[derive(Clone, Copy)]
pub struct Route {
    page: RwSignal<Page>,
}

impl Route {
    /// Starts with the page the URL shows, following the URL as the user goes back and forward.
    pub fn track() -> Self {
        let page = RwSignal::new(browser::current());
        browser::on_change(move || page.set(browser::current()));
        Self { page }
    }

    pub fn page(self) -> ReadSignal<Page> {
        self.page.read_only()
    }

    /// The session shown, if the page is about one.
    pub fn selected(self) -> Memo<Option<SessionId>> {
        Memo::new(move |_| self.page.with(|p| p.session().cloned()))
    }

    /// Shows a session, as a new entry in the history.
    pub fn open(self, id: SessionId) {
        self.go(Page::Session(id));
    }

    /// Shows `page`, as a new entry in the history.
    pub fn go(self, page: Page) {
        if self.page.with_untracked(|p| *p == page) {
            return;
        }
        // Recorded on the entry, so going back to the sessions from it can tell whether the entry before is them.
        let from_sessions = self.page.with_untracked(|p| *p == Page::Sessions);
        browser::push(&page.href(), from_sessions);
        self.page.set(page);
    }

    /// Goes back to the sessions: back through the history if the page was opened from them, which on a phone keeps the back gesture from returning to the page, and as a new entry otherwise.
    pub fn back(self) {
        if !browser::back_to_sessions() {
            browser::push("./", false);
            self.page.set(Page::Sessions);
        }
    }

    /// Shows the sessions in place of the page shown, which is gone, rather than as a new entry.
    pub fn reset(self) {
        browser::replace("./");
        self.page.set(Page::Sessions);
    }
}

/// The UI's root, the base the page gives its relative URLs.
#[cfg(target_arch = "wasm32")]
pub fn root() -> Option<web_sys::Url> {
    web_sys::Url::new(&document().base_uri().ok()??).ok()
}

#[cfg(target_arch = "wasm32")]
mod browser {
    use leptos::prelude::*;
    use wasm_bindgen::JsValue;

    use super::Page;

    pub fn current() -> Page {
        let path = super::root().zip(window().location().pathname().ok());
        path.and_then(|(root, path)| path.strip_prefix(&root.pathname()).map(super::parse))
            .unwrap_or(Page::Sessions)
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

/// Natively there's no URL or history, so the page shown is just what was last picked.
#[cfg(not(target_arch = "wasm32"))]
mod browser {
    use super::Page;

    pub fn current() -> Page {
        Page::Sessions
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
    use super::{Page, href, parse};
    use fools_bar_protocol::SessionId;

    #[test]
    fn a_session_s_path_shows_it() {
        let id = SessionId::from_bytes([1; 8]);
        assert_eq!(parse(&href(&id)), Page::Session(id.clone()));
        assert_eq!(parse(&format!("{}/", href(&id))), Page::Session(id));
        assert_eq!(parse(""), Page::Sessions);
        assert_eq!(parse("sessions/not-an-id"), Page::Sessions);
        assert_eq!(parse("elsewhere"), Page::Sessions);
    }

    #[test]
    fn every_page_s_path_shows_it() {
        let id = SessionId::from_bytes([1; 8]);
        for page in [
            Page::Sessions,
            Page::Session(id.clone()),
            Page::SessionGrants(id),
            Page::Requests,
            Page::Grants,
            Page::Mcp,
        ] {
            assert_eq!(parse(page.href().trim_start_matches("./")), page);
        }
    }
}
