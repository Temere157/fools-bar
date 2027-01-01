//! The screen of the MCP servers the server calls tools from, with keys to sign in, sign out and list a server's tools again, and the lines asking the user to sign in for calls waiting on a server.
//!
//! A terminal can't open the sign-in page itself, so the link is shown in full, below the list for the server picked, to be opened in a browser.

use crossterm::event::{KeyCode, KeyEvent};
use fools_bar_protocol::DocId;
use fools_bar_protocol::SessionId;
use fools_bar_protocol::mcp::{self, Action, Auth, Server, Servers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, List, ListItem, ListState, Paragraph, Wrap};

use crate::{App, Screen};

/// How a server's state is summed up beside its name.
fn status(server: &Server) -> String {
    match server.auth {
        Auth::OAuth if server.sign_in.is_some() => "signing in".to_owned(),
        Auth::OAuth if server.signed_in && server.scopes.is_empty() => "signed in".to_owned(),
        Auth::OAuth if server.signed_in => format!("signed in for {}", server.scopes.join(", ")),
        Auth::OAuth => "not signed in".to_owned(),
        Auth::None | Auth::Headers => format!("uses {}", server.auth.label()),
    }
}

/// The line offering the link to sign in with while signing in is under way, otherwise saying how to start.
fn sign_in_line(server: &Server, key: &str) -> Line<'static> {
    match &server.sign_in {
        Some(link) => Line::from(vec![
            Span::raw("  sign in at ").dim(),
            Span::raw(link.clone()).underlined(),
        ]),
        None if server.wanted(Action::SignIn).is_some() => Line::from("  signing in…").dim(),
        None if server.signed_in => Line::from(format!("  {key} to sign in again")).dim(),
        None => Line::from(format!("  {key} to sign in")).dim(),
    }
}

impl App {
    pub(crate) fn mcp(&self) -> Servers {
        self.replica
            .doc(&DocId::Mcp)
            .and_then(|doc| Servers::read(doc).ok())
            .unwrap_or_default()
    }

    fn want_mcp(&mut self, server: &str, action: Action) {
        let now = (self.sources.now_ms)();
        self.replica
            .change(&DocId::Mcp, |tx| mcp::want(tx, server, action, now));
    }

    /// A key on the servers screen.
    pub(crate) fn mcp_key(&mut self, key: KeyEvent) {
        let servers = self.mcp().servers;
        let Screen::Mcp { selected } = &mut self.screen else {
            return;
        };
        *selected = (*selected).min(servers.len().saturating_sub(1));
        let server = servers.get(*selected);
        let action = match key.code {
            KeyCode::Esc => {
                self.screen = Screen::Sessions { selected: 0 };
                return;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                *selected = selected.saturating_sub(1);
                return;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                *selected = (*selected + 1).min(servers.len().saturating_sub(1));
                return;
            }
            KeyCode::Char('s') => Action::SignIn,
            KeyCode::Char('o') => Action::SignOut,
            KeyCode::Char('l') => Action::Refresh,
            _ => return,
        };
        let Some(server) = server else {
            return;
        };
        let applies = match action {
            Action::SignIn => server.auth == Auth::OAuth,
            Action::SignOut => server.auth == Auth::OAuth,
            Action::Refresh => true,
        };
        if applies {
            let name = server.name.clone();
            self.want_mcp(&name, action);
        }
    }

    /// One server's lines on the servers screen: its name and state, why it last failed, how to sign in, and its tools with what they say of themselves.
    fn server_lines(server: &Server) -> Vec<Line<'static>> {
        let mut lines = vec![Line::from(vec![
            Span::raw(server.name.clone()).bold().cyan(),
            Span::raw(format!("  {}", status(server))),
            Span::raw(format!("  {}", server.url)).dim(),
        ])];
        if let Some(error) = &server.error {
            lines.push(Line::from(format!("  {error}")).red());
        }
        if !server.waiting.is_empty() {
            let n = server.waiting.len();
            let calls = if n == 1 { "call is" } else { "calls are" };
            lines.push(Line::from(format!("  {n} {calls} waiting for you to sign in")).magenta());
        }
        if server.auth == Auth::OAuth {
            lines.push(sign_in_line(server, "s"));
        }
        for action in [Action::SignOut, Action::Refresh] {
            if server.wanted(action).is_some() {
                let doing = match action {
                    Action::SignOut => "signing out…",
                    _ => "listing tools…",
                };
                lines.push(Line::from(format!("  {doing}")).dim());
            }
        }
        if server.tools.is_empty() {
            let none = match server.listed {
                Some(_) => "  offers no tools",
                None => "  tools not listed yet",
            };
            lines.push(Line::from(none).dim());
        }
        for tool in &server.tools {
            let mut line = vec![Span::raw(format!("  {}", tool.original))];
            if tool.name != format!("{}__{}", server.name, tool.original) {
                line.push(Span::raw(format!(" (offered as {})", tool.name)).dim());
            }
            if tool.read_only {
                line.push(Span::raw(" read-only").green());
            }
            if tool.destructive {
                line.push(Span::raw(" destructive").red());
            }
            if tool.idempotent && !tool.read_only {
                line.push(Span::raw(" idempotent").dim());
            }
            if let Some(first) = tool.description.lines().next().filter(|l| !l.is_empty()) {
                line.push(Span::raw(format!("  {first}")).dim());
            }
            lines.push(Line::from(line));
        }
        lines
    }

    pub(crate) fn draw_mcp(&self, frame: &mut Frame, area: Rect) {
        let Screen::Mcp { selected } = &self.screen else {
            return;
        };
        let servers = self.mcp().servers;
        if servers.is_empty() {
            frame.render_widget(
                Paragraph::new(Line::from("no MCP servers are configured").dim())
                    .wrap(Wrap { trim: false })
                    .block(Block::bordered().title("MCP servers")),
                area,
            );
            return;
        }
        let selected = (*selected).min(servers.len() - 1);
        // A list doesn't wrap, so the picked server's link to sign in with, and why it last failed, are shown whole below it, for the link to be copied.
        let picked = &servers[selected];
        let mut detail = Vec::new();
        if let Some(error) = &picked.error {
            detail.push(Line::from(error.clone()).red());
        }
        if let Some(link) = &picked.sign_in {
            detail.push(Line::from("open this link to sign in:").dim());
            detail.push(Line::from(link.clone()));
        }
        let area = if detail.is_empty() {
            area
        } else {
            let paragraph = Paragraph::new(Text::from(detail))
                .wrap(Wrap { trim: false })
                .block(Block::bordered().title(picked.name.clone()));
            let height =
                (paragraph.line_count(area.width.saturating_sub(2)) as u16).min(area.height / 2);
            let [list, below] =
                Layout::vertical([Constraint::Fill(1), Constraint::Length(height)]).areas(area);
            frame.render_widget(paragraph, below);
            list
        };
        let items: Vec<ListItem> = servers
            .iter()
            .map(|server| {
                let mut lines = Self::server_lines(server);
                lines.push(Line::default());
                ListItem::new(Text::from(lines))
            })
            .collect();
        let list = List::new(items)
            .block(Block::bordered().title("MCP servers"))
            .highlight_symbol("▌")
            .highlight_style(Style::new().add_modifier(Modifier::BOLD));
        let mut state = ListState::default().with_selected(Some(selected));
        frame.render_stateful_widget(list, area, &mut state);
    }

    /// Lines asking the user to sign in to each server with calls waiting on it, from `session` or any session.
    pub(crate) fn sign_in_lines(&self, session: Option<&SessionId>) -> Vec<Line<'static>> {
        let servers = self.mcp();
        let waiting = match session {
            Some(id) => servers.waiting_in(id),
            None => servers.needing_user(),
        };
        let mut lines = Vec::new();
        for server in waiting {
            let mut agents: Vec<&str> = server
                .waiting
                .iter()
                .filter(|w| session.is_none_or(|s| *s == w.session))
                .map(|w| w.agent.as_str())
                .collect();
            agents.sort_unstable();
            agents.dedup();
            lines.push(Line::from(vec![
                Span::raw(agents.join(", ")).bold().cyan(),
                Span::raw(" is waiting for you to sign in to "),
                Span::raw(server.name.clone()).magenta(),
            ]));
            if let Some(error) = &server.error {
                lines.push(Line::from(format!("  {error}")).italic());
            }
            lines.push(sign_in_line(server, "m then s"));
        }
        lines
    }
}
