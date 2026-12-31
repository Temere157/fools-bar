//! The screens of what the user lets agents do: the requests waiting on them, the grants held beyond single sessions, and what one session was granted.

use crossterm::event::{KeyCode, KeyEvent};
use fools_bar_protocol::grants::{
    self, Choice, Effect, Grant, Grants, Reach, Request, Resource, Scope,
};
use fools_bar_protocol::schema::{DEFAULT_AGENT, Session};
use fools_bar_protocol::{DocId, SessionId};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, List, ListItem, ListState, Paragraph, Wrap};

use crate::{App, Screen};

/// One line of a list of grants: the grant, and for one inherited by a session, the effect the session overrides it with, if it does.
struct Row {
    grant: Grant,
    inherited: bool,
    overridden: Option<Effect>,
}

/// How an effect is named on a grant, coloured by what it does.
fn effect_span(effect: Effect) -> Span<'static> {
    match effect {
        Effect::Allow => Span::raw("allowed").fg(Color::Green),
        Effect::Ask => Span::raw("ask    ").fg(Color::Yellow),
        Effect::Deny => Span::raw("denied ").fg(Color::Red),
    }
}

impl App {
    pub(crate) fn grants(&self) -> Grants {
        self.replica
            .doc(&DocId::Grants)
            .and_then(|doc| Grants::read(doc).ok())
            .unwrap_or_default()
    }

    /// The template of the session's agent, once its document is here.
    fn template_of(&self, id: &SessionId) -> Option<String> {
        let session = Session::read(self.replica.doc(&DocId::Session(id.clone()))?).ok()?;
        Some(
            session
                .agents
                .first()
                .map_or_else(|| DEFAULT_AGENT.to_owned(), |a| a.template.clone()),
        )
    }

    /// How the user names a template: by its display name if it has one.
    fn template_label(&self, name: &str) -> String {
        self.catalogue()
            .get(name)
            .map_or_else(|| name.to_owned(), |info| info.label().to_owned())
    }

    fn scope_label(&self, scope: &Scope) -> String {
        scope.label(|name| self.template_label(name))
    }

    /// The grants a screen lists, in order: those beyond single sessions, or a session's own then those it inherits.
    fn rows(&self) -> Vec<Row> {
        let grants = self.grants();
        match &self.screen {
            Screen::Grants { .. } => grants
                .wide()
                .into_iter()
                .map(|g| Row {
                    grant: g.clone(),
                    inherited: false,
                    overridden: None,
                })
                .collect(),
            Screen::SessionGrants { id, .. } => {
                let mut rows: Vec<Row> = grants
                    .of_session(id)
                    .into_iter()
                    .map(|g| Row {
                        grant: g.clone(),
                        inherited: false,
                        overridden: None,
                    })
                    .collect();
                if let Some(template) = self.template_of(id) {
                    rows.extend(grants.inherited(&template).into_iter().map(|g| Row {
                        grant: g.clone(),
                        inherited: true,
                        overridden: grants.override_of(id, g).map(|o| o.effect),
                    }));
                }
                rows
            }
            _ => Vec::new(),
        }
    }

    fn change_grants(&mut self, f: impl FnOnce(&mut automerge::transaction::Transaction<'_>, i64)) {
        let now = (self.sources.now_ms)();
        self.replica.change(&DocId::Grants, |tx| f(tx, now));
    }

    /// A key on one of these screens.
    pub(crate) fn grants_key(&mut self, key: KeyEvent) {
        match &self.screen {
            Screen::Requests { .. } => self.requests_key(key),
            Screen::Grants { .. } | Screen::SessionGrants { .. } => self.list_key(key),
            _ => {}
        }
    }

    fn requests_key(&mut self, key: KeyEvent) {
        let read = self.grants();
        let groups = read.groups();
        let Screen::Requests {
            selected,
            choice,
            reach,
        } = &mut self.screen
        else {
            return;
        };
        *selected = (*selected).min(groups.len().saturating_sub(1));
        let group = groups.get(*selected);
        let choices = group
            .map(|g| read.choices(&g.requests[0]))
            .unwrap_or_default();
        *choice = (*choice).min(choices.len().saturating_sub(1));
        // An answer for just this once covers just the calls asking, which for one asking ahead is none of the fetches it asks for.
        let once = group.is_some_and(|g| g.requests.iter().all(|r| r.reason.is_none()));
        if !once && *reach == Reach::Once {
            *reach = Reach::Session;
        }
        match key.code {
            KeyCode::Esc => self.screen = Screen::Sessions { selected: 0 },
            KeyCode::Up | KeyCode::Char('k') => {
                *selected = selected.saturating_sub(1);
                *choice = 0;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                *selected = (*selected + 1).min(groups.len().saturating_sub(1));
                *choice = 0;
            }
            KeyCode::Left | KeyCode::Char('h') => *choice = choice.saturating_sub(1),
            KeyCode::Right | KeyCode::Char('l') => {
                *choice = (*choice + 1).min(choices.len().saturating_sub(1));
            }
            KeyCode::Char('w') => {
                let all: Vec<Reach> = Reach::ALL
                    .into_iter()
                    .filter(|r| once || *r != Reach::Once)
                    .collect();
                let at = all.iter().position(|r| r == reach).unwrap_or(0);
                *reach = all[(at + 1) % all.len()];
            }
            KeyCode::Char(c @ ('y' | 'n')) => {
                let (Some(group), Some(picked)) = (group, choices.get(*choice)) else {
                    return;
                };
                let effect = if c == 'y' {
                    Effect::Allow
                } else {
                    Effect::Deny
                };
                let (requests, picked, reach) = (group.requests.clone(), picked.clone(), *reach);
                *choice = 0;
                self.change_grants(|tx, now| {
                    grants::answer_all(tx, &requests, &picked, effect, reach, now);
                });
            }
            KeyCode::Enter => {
                if let Some(group) = group {
                    let id = group.requests[0].session.clone();
                    self.open_session(id);
                }
            }
            _ => {}
        }
    }

    fn list_key(&mut self, key: KeyEvent) {
        let rows = self.rows();
        let (selected, session) = match &mut self.screen {
            Screen::Grants { selected } => (selected, None),
            Screen::SessionGrants { id, selected } => (selected, Some(id.clone())),
            _ => return,
        };
        *selected = (*selected).min(rows.len().saturating_sub(1));
        let row = rows.get(*selected);
        match key.code {
            KeyCode::Esc => match session {
                Some(id) => self.screen = Screen::Session { id },
                None => self.screen = Screen::Sessions { selected: 0 },
            },
            KeyCode::Up | KeyCode::Char('k') => *selected = selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                *selected = (*selected + 1).min(rows.len().saturating_sub(1));
            }
            KeyCode::Char('x') => {
                if let Some(row) = row.filter(|r| !r.inherited) {
                    let id = row.grant.id.clone();
                    self.change_grants(|tx, _| grants::remove_grant(tx, &id));
                }
            }
            KeyCode::Char(c @ ('y' | 'n' | 'a')) => {
                let effect = match c {
                    'y' => Effect::Allow,
                    'n' => Effect::Deny,
                    _ => Effect::Ask,
                };
                let Some(row) = row else {
                    return;
                };
                // A grant of the screen's own is changed in place; one inherited is overridden in the session.
                let scope = match (&session, row.inherited) {
                    (Some(id), true) => Scope::Session(id.clone()),
                    _ => row.grant.scope.clone(),
                };
                let grant = row.grant.clone();
                self.change_grants(|tx, now| {
                    grants::put_grant(tx, &scope, &grant.resource, &grant.action, effect, now);
                });
            }
            _ => {}
        }
    }

    /// The lines under a session's messages for what it's waiting on the user for: signing in to MCP servers, then the first request in full with its choices numbered for `/allow` and `/deny`, and how many more there are.
    pub(crate) fn waiting_lines(&self, id: &SessionId) -> Vec<Line<'static>> {
        let grants = self.grants();
        let waiting = grants.waiting_in(id);
        let sign_in = self.sign_in_lines(Some(id));
        if waiting.is_empty() && sign_in.is_empty() {
            return Vec::new();
        }
        let mut lines = vec![
            Line::default(),
            Line::from("── waiting for you ──").magenta(),
        ];
        lines.extend(sign_in);
        let Some(first) = waiting.first() else {
            return lines;
        };
        lines.extend(self.request_lines(&grants, std::slice::from_ref(*first), None, false));
        lines.push(
            Line::from("/allow <choice> [where] or /deny <choice> [where], where is once, session, agent or everywhere").dim(),
        );
        if waiting.len() > 1 {
            lines.push(Line::from(format!("{} more waiting after it", waiting.len() - 1)).dim());
        }
        lines
    }

    /// A request's lines: who asks for what, why, which sessions if `sessions`, then each way of answering, numbered, with `picked` marked.
    fn request_lines(
        &self,
        grants: &Grants,
        requests: &[Request],
        picked: Option<usize>,
        sessions: bool,
    ) -> Vec<Line<'static>> {
        let first = &requests[0];
        let mut agents: Vec<&str> = requests.iter().map(|r| r.agent.as_str()).collect();
        agents.dedup();
        let asking = match &first.resource {
            Resource::McpTool {
                server,
                tool: Some(tool),
            } => vec![
                Span::raw(" wants to call "),
                Span::raw(tool.clone()).magenta(),
                Span::raw(" on "),
                Span::raw(server.clone()).magenta(),
            ],
            resource => vec![
                Span::raw(format!(" wants to {} from ", first.action)),
                Span::raw(resource.label()).magenta(),
            ],
        };
        let mut lines = vec![Line::from(
            [vec![Span::raw(agents.join(", ")).bold().cyan()], asking].concat(),
        )];
        let mut reasons: Vec<&str> = requests
            .iter()
            .filter_map(|r| r.reason.as_deref())
            .collect();
        reasons.dedup();
        for reason in reasons {
            lines.push(Line::from(format!("  {reason}")).italic());
        }
        if sessions {
            let index = self.index();
            let mut ids: Vec<&SessionId> = requests.iter().map(|r| &r.session).collect();
            ids.sort();
            ids.dedup();
            let titles: Vec<String> = ids.into_iter().map(|id| index.title(id)).collect();
            lines.push(Line::from(format!("  in {}", titles.join(", "))).dim());
        }
        for (n, choice) in grants.choices(first).iter().enumerate() {
            let label = choice.label(|name| self.template_label(name));
            let label = match choice {
                Choice::Expand { grant, .. } => format!("{label} ({} only)", grant.effect),
                Choice::New(_) => label,
            };
            let marker = if picked == Some(n) { "> " } else { "  " };
            let line = Line::from(format!("{marker}{} {label}", n + 1));
            lines.push(if picked == Some(n) { line.bold() } else { line });
        }
        lines
    }

    pub(crate) fn draw_grants(&self, frame: &mut Frame, area: Rect) {
        match &self.screen {
            Screen::Requests {
                selected,
                choice,
                reach,
            } => {
                let grants = self.grants();
                let groups = grants.groups();
                let sign_in = self.sign_in_lines(None);
                let area = if sign_in.is_empty() {
                    area
                } else {
                    let paragraph = Paragraph::new(Text::from(sign_in))
                        .wrap(Wrap { trim: false })
                        .block(Block::bordered().title("waiting to sign in"));
                    let height = if groups.is_empty() {
                        area.height
                    } else {
                        (paragraph.line_count(area.width.saturating_sub(2)) as u16)
                            .min(area.height / 2)
                    };
                    let [top, rest] = ratatui::layout::Layout::vertical([
                        ratatui::layout::Constraint::Length(height),
                        ratatui::layout::Constraint::Fill(1),
                    ])
                    .areas(area);
                    frame.render_widget(paragraph, top);
                    if groups.is_empty() {
                        return;
                    }
                    rest
                };
                if groups.is_empty() {
                    frame.render_widget(
                        Paragraph::new(Line::from("nothing is waiting on you").dim())
                            .block(Block::bordered().title("requests")),
                        area,
                    );
                    return;
                }
                let selected = (*selected).min(groups.len() - 1);
                let items: Vec<ListItem> = groups
                    .iter()
                    .enumerate()
                    .map(|(i, group)| {
                        let picked = (i == selected).then_some(*choice);
                        let mut lines = self.request_lines(&grants, &group.requests, picked, true);
                        lines.push(Line::default());
                        ListItem::new(Text::from(lines))
                    })
                    .collect();
                let several = groups[selected]
                    .requests
                    .iter()
                    .any(|r| r.session != groups[selected].requests[0].session);
                let once = groups[selected].requests.iter().all(|r| r.reason.is_none());
                let reach = match reach {
                    Reach::Once if !once => "in this session".to_owned(),
                    Reach::Session if several => "in each of their sessions".to_owned(),
                    Reach::Template => "for every agent like theirs".to_owned(),
                    other => other.label().to_owned(),
                };
                let list = List::new(items)
                    .block(Block::bordered().title(format!("requests · answering {reach}")))
                    .highlight_symbol("▌")
                    .highlight_style(Style::new().add_modifier(Modifier::BOLD));
                let mut state = ListState::default().with_selected(Some(selected));
                frame.render_stateful_widget(list, area, &mut state);
            }
            Screen::Grants { selected } | Screen::SessionGrants { selected, .. } => {
                let rows = self.rows();
                let title = match &self.screen {
                    Screen::SessionGrants { id, .. } => {
                        format!("grants · {}", self.index().title(id))
                    }
                    _ => "grants beyond single sessions".to_owned(),
                };
                if rows.is_empty() {
                    frame.render_widget(
                        Paragraph::new(Line::from("nothing is granted or denied here").dim())
                            .wrap(Wrap { trim: false })
                            .block(Block::bordered().title(title)),
                        area,
                    );
                    return;
                }
                let items: Vec<ListItem> = rows
                    .iter()
                    .map(|row| {
                        let mut line = vec![
                            effect_span(row.grant.effect),
                            Span::raw(format!(" {} ", row.grant.action)).dim(),
                            Span::raw(row.grant.resource.label()),
                            Span::raw(format!("  {}", self.scope_label(&row.grant.scope))).dim(),
                        ];
                        if let Some(effect) = row.overridden {
                            line.push(Span::raw(format!("  overridden here: {effect}")).italic());
                        }
                        ListItem::new(Line::from(line))
                    })
                    .collect();
                let list = List::new(items)
                    .block(Block::bordered().title(title))
                    .highlight_symbol("> ")
                    .highlight_style(Style::new().add_modifier(Modifier::BOLD));
                let mut state =
                    ListState::default().with_selected(Some((*selected).min(rows.len() - 1)));
                frame.render_stateful_widget(list, area, &mut state);
            }
            _ => {}
        }
    }
}
