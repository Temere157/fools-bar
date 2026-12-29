//! Styled text, which renderers produce and each client draws in its own way.
//!
//! Spans are styled by what they mean rather than by colour, so the terminal client and the web UI each map them to their own theme.
//! A span can also link to a session, which a client that can go there makes it do, or to a page the server serves, which a client that can open it does.

/// What a span means, which a client turns into a colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Plain,
    /// The name of the tool, heading its call.
    Title,
    /// What the call is about, such as a URL or a title, to stand out.
    Accent,
    /// Supporting information.
    Muted,
    /// What can be passed over, fainter than muted.
    Dim,
    Success,
    /// Something in progress, or to be wary of.
    Warning,
    Error,
}

impl Style {
    /// The style's name, as the web UI's CSS classes use it.
    pub fn name(self) -> &'static str {
        match self {
            Style::Plain => "plain",
            Style::Title => "title",
            Style::Accent => "accent",
            Style::Muted => "muted",
            Style::Dim => "dim",
            Style::Success => "success",
            Style::Warning => "warning",
            Style::Error => "error",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub text: String,
    pub style: Style,
    pub bold: bool,
    /// The id of the session the span links to, if it does.
    pub session: Option<String>,
    /// The path, relative to the server's root, of what the server serves that the span links to, if it does.
    pub href: Option<String>,
}

/// A line of spans.
pub type Line = Vec<Span>;

/// A span of `text` in `style`.
pub fn span(style: Style, text: impl Into<String>) -> Span {
    Span {
        text: text.into(),
        style,
        bold: false,
        session: None,
        href: None,
    }
}

/// A bold span of `text` in `style`.
pub fn bold(style: Style, text: impl Into<String>) -> Span {
    Span {
        bold: true,
        ..span(style, text)
    }
}

/// A span of `text` in `style` linking to `path`, relative to the server's root, such as a patch it serves.
pub fn page(style: Style, text: impl Into<String>, path: impl Into<String>) -> Span {
    Span {
        href: Some(path.into()),
        ..span(style, text)
    }
}

/// A span of `text` in `style` linking to the session `session`.
pub fn link(style: Style, text: impl Into<String>, session: impl Into<String>) -> Span {
    Span {
        session: Some(session.into()),
        ..span(style, text)
    }
}
