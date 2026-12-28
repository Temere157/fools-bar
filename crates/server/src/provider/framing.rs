//! Taking the `<message>` tags out of a reply whose model copied them.
//!
//! Every message a model is handed but its own comes wrapped in a tag, and a model that misreads them may write them too.
//! It may wrap its whole reply in one, as if it had to say who wrote it, or carry on past the end of its reply, closing a tag and opening another to write the next message as the user or another agent.
//! A tag in a reply never means anything, since the server sets every message's author from what it knows, but one left in is shown to the user and handed back to the model on the next request, where it reads as a message someone else wrote.
//!
//! So a reply's text goes through an [`Unframe`] on its way into the session.
//! A tag opening the reply is dropped, and the reply's text ends at a tag opening or closing a line, or at a closing tag anywhere once an opening one was dropped, since what follows is the model writing as someone else.
//! The model is only stopped once it writes more text after that, so a tool call it makes after a closing tag is still made.
//! A tag in a fenced code block is left alone, as there it's being shown rather than used, such as by an agent working on code that renders tags.

/// Filters the text of a reply as it streams, dropping the `<message>` tags its model copied, and ending it where the model starts writing as someone else.
///
/// Text that could be the start of a tag is held back until it's known not to be, as are line breaks, so a reply ended by a tag doesn't keep the blank lines before it.
#[derive(Debug, Default)]
pub struct Unframe {
    /// Text received but not yet given out.
    held: String,
    /// What has been given out of the line being written, to recognise the fences of code blocks by.
    line: String,
    /// Whether anything but whitespace has been given out or dropped, after which a tag no longer opens the reply.
    started: bool,
    /// Whether a tag opening the reply was dropped, after which a closing tag anywhere ends it.
    wrapped: bool,
    /// The fence of the code block the line being written is in, if it's in one.
    fence: Option<Fence>,
    /// Whether a tag has ended the reply's text, after which all of it is dropped.
    ended: bool,
    /// Whether the model has gone on to write as someone else, so there's nothing more worth having from it.
    cancelled: bool,
}

/// The line opening a fenced code block, which only a line of at least as many of the same character closes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Fence {
    char: u8,
    len: usize,
}

/// What to do with the start of the held text.
enum Step {
    /// Give out this many bytes.
    Release(usize),
    /// Drop this many bytes, a tag opening the reply with the newline after it.
    Unwrap(usize),
    /// End the reply's text at a tag, giving out the bytes before it and dropping the rest, and the model too if the tag is an opening one.
    End { tag: usize, opening: bool },
    /// Wait for more text to decide.
    Wait,
}

/// How some text starts, compared with a tag.
#[derive(PartialEq)]
enum Tag {
    /// It starts with the tag, which is this many bytes long, its attributes included if it's an opening tag.
    Is(usize),
    /// It could still be the start of the tag, once more text comes.
    Partial,
    /// It doesn't start with the tag.
    Not,
}

impl Unframe {
    /// Filters a reply that already holds `prefill`, which went through a filter when it was written.
    ///
    /// The prefill doesn't say whether a tag opening it was dropped, so the filter carries on as if none was.
    pub fn new(prefill: &str) -> Self {
        let mut unframe = Self {
            started: !prefill.trim().is_empty(),
            ..Self::default()
        };
        unframe.record(prefill);
        unframe
    }

    /// Whether the model has started writing as someone else, so its generating the reply can be stopped.
    ///
    /// That's at an opening tag, or at any text after a closing one, which ends the reply's text but could still be followed by tool calls.
    pub fn cancelled(&self) -> bool {
        self.cancelled
    }

    /// Takes more of the reply's text, giving out what can be told isn't a tag.
    pub fn push(&mut self, text: &str) -> String {
        if self.ended {
            if !text.trim().is_empty() {
                self.cancelled = true;
            }
            return String::new();
        }
        self.held.push_str(text);
        self.drain(false)
    }

    /// Gives out what's still held, once the reply is finished.
    pub fn finish(&mut self) -> String {
        if self.ended {
            return String::new();
        }
        let mut out = self.drain(true);
        let rest = std::mem::take(&mut self.held);
        self.record(&rest);
        out.push_str(&rest);
        out
    }

    /// Gives out the whitespace still held, once the reply is cut off, dropping what might have been a tag.
    ///
    /// The whitespace is the model's, so it's kept for the reply to be continued after, and the rest is written again by the model continuing it, once more going through a filter.
    pub fn interrupt(&mut self) -> String {
        if self.ended {
            return String::new();
        }
        let space = self.held.len() - self.held.trim_start().len();
        let out: String = self.held.drain(..space).collect();
        self.held.clear();
        self.record(&out);
        out
    }

    fn drain(&mut self, at_end: bool) -> String {
        let mut out = String::new();
        loop {
            match self.step(at_end) {
                Step::Release(n) => {
                    let released: String = self.held.drain(..n).collect();
                    self.record(&released);
                    out.push_str(&released);
                }
                Step::Unwrap(n) => {
                    self.held.drain(..n);
                    self.started = true;
                    self.wrapped = true;
                }
                Step::End { tag, opening } => {
                    let held = std::mem::take(&mut self.held);
                    out.push_str(&held[..tag]);
                    let after = held[tag..].split_once('>').map_or("", |(_, after)| after);
                    self.ended = true;
                    self.cancelled = opening || !after.trim().is_empty();
                    return out;
                }
                Step::Wait => return out,
            }
        }
    }

    /// Notes what was given out, to follow which line it's on and whether that's in a code block.
    fn record(&mut self, text: &str) {
        for piece in text.split_inclusive('\n') {
            match piece.strip_suffix('\n') {
                Some(rest) => {
                    self.line.push_str(rest);
                    self.fence = after(self.fence, &self.line);
                    self.line.clear();
                }
                None => self.line.push_str(piece),
            }
        }
        if !text.trim().is_empty() {
            self.started = true;
        }
    }

    fn step(&self, at_end: bool) -> Step {
        let held = self.held.as_str();
        if held.is_empty() {
            return Step::Wait;
        }
        let space = held.len() - held.trim_start().len();
        // Whitespace that could come before a tag starting a line is held until what follows it shows whether it's the end of the reply.
        if space == held.len() {
            let before_line = !self.started || self.line.is_empty() || held.contains('\n');
            return if at_end || !before_line {
                Step::Release(space)
            } else {
                Step::Wait
            };
        }
        if !self.started {
            match opening(&held[space..], at_end) {
                Tag::Is(len) => return Step::Unwrap(space + len),
                Tag::Partial => return Step::Wait,
                Tag::Not => {}
            }
        }
        // The whitespace is followed by something, which may be a tag starting a line, ending the reply without the whitespace.
        let (line_start, fence) = match held[..space].rfind('\n') {
            Some(at) => (Some(at + 1), after(self.fence, &self.line)),
            None => (self.line.is_empty().then_some(0), self.fence),
        };
        if let Some(at) = line_start.filter(|_| fence.is_none()) {
            let opening = keyword(&held[at..], OPENING, at_end);
            if let Tag::Is(_) = opening {
                return Step::End {
                    tag: 0,
                    opening: true,
                };
            }
            match keyword(&held[at..], CLOSING, at_end) {
                Tag::Is(_) => {
                    return Step::End {
                        tag: 0,
                        opening: false,
                    };
                }
                _ if opening == Tag::Partial => return Step::Wait,
                Tag::Partial => return Step::Wait,
                Tag::Not => {}
            }
        }
        if space > 0 {
            return Step::Release(space);
        }
        // Then a word, which once a tag opening the reply was dropped ends it at a closing tag, or might be one when more text comes.
        let word = held.find(char::is_whitespace).unwrap_or(held.len());
        if self.wrapped && self.fence.is_none() {
            let lower = held[..word].to_ascii_lowercase();
            for (at, _) in lower.match_indices(CLOSING) {
                match keyword(&held[at..], CLOSING, at_end) {
                    Tag::Is(_) => {
                        return Step::End {
                            tag: at,
                            opening: false,
                        };
                    }
                    Tag::Partial if at == 0 => return Step::Wait,
                    Tag::Partial => return Step::Release(at),
                    Tag::Not => {}
                }
            }
            if word == held.len() && !at_end {
                let partial = (1..CLOSING.len())
                    .rev()
                    .find(|&n| lower.ends_with(&CLOSING[..n]));
                if let Some(n) = partial {
                    return match word - n {
                        0 => Step::Wait,
                        at => Step::Release(at),
                    };
                }
            }
        }
        Step::Release(word)
    }
}

const OPENING: &str = "<message";
const CLOSING: &str = "</message";

/// Whether the line after `line` is in a code block, and which, given the block `line` was in, as Markdown has fences open and close them.
fn after(fence: Option<Fence>, line: &str) -> Option<Fence> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    let line = &line[indent..];
    let char = line.bytes().next().filter(|c| *c == b'`' || *c == b'~');
    let found = char.filter(|_| indent < 4).map(|char| {
        let len = line.len() - line.trim_start_matches(char as char).len();
        let info = !line[len..].trim().is_empty();
        (Fence { char, len }, info)
    });
    match (fence, found) {
        (None, Some((found, _))) if found.len >= 3 => Some(found),
        (Some(open), Some((found, false))) if found.char == open.char && found.len >= open.len => {
            None
        }
        (fence, _) => fence,
    }
}

/// Whether `text` starts with a whole opening tag, attributes and all, and the newline after it.
fn opening(text: &str, at_end: bool) -> Tag {
    match keyword(text, OPENING, at_end) {
        Tag::Is(_) => {}
        found => return found,
    }
    let Some(close) = text.find(['>', '\n']) else {
        return if at_end { Tag::Not } else { Tag::Partial };
    };
    if text.as_bytes()[close] == b'\n' {
        return Tag::Not;
    }
    let after = &text[close + 1..];
    if after.starts_with('\n') {
        Tag::Is(close + 2)
    } else if after.is_empty() && !at_end {
        Tag::Partial
    } else {
        Tag::Is(close + 1)
    }
}

/// Whether `text` starts with `keyword`, in any case, as a tag's name rather than the start of a longer one.
fn keyword(text: &str, keyword: &str, at_end: bool) -> Tag {
    let len = keyword.len().min(text.len());
    if !text.as_bytes()[..len].eq_ignore_ascii_case(&keyword.as_bytes()[..len]) {
        return Tag::Not;
    }
    match text[len..].chars().next() {
        _ if len < keyword.len() => {
            if at_end {
                Tag::Not
            } else {
                Tag::Partial
            }
        }
        None if at_end => Tag::Not,
        None => Tag::Partial,
        Some(c) if c.is_whitespace() || c == '>' || c == '/' => Tag::Is(keyword.len()),
        Some(_) => Tag::Not,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `pieces` filtered one after another, as a reply streams.
    fn unframe(pieces: &[&str]) -> String {
        let mut unframe = Unframe::new("");
        let mut out: String = pieces.iter().map(|p| unframe.push(p)).collect();
        out.push_str(&unframe.finish());
        out
    }

    /// `text` filtered whole, and a character at a time, which must give the same.
    fn check(text: &str, expected: &str) {
        assert_eq!(unframe(&[text]), expected, "whole: {text:?}");
        let chars: Vec<String> = text.chars().map(String::from).collect();
        let chars: Vec<&str> = chars.iter().map(String::as_str).collect();
        assert_eq!(unframe(&chars), expected, "by character: {text:?}");
    }

    #[test]
    fn leaves_plain_replies_alone() {
        check("Hello there", "Hello there");
        check(
            "  indented\n\nand trailing\n\n",
            "  indented\n\nand trailing\n\n",
        );
        check("", "");
        check("\n", "\n");
        check("a <message> mid-line", "a <message> mid-line");
        check("<messages are tags", "<messages are tags");
        check("<messagefoo", "<messagefoo");
        check("ends with <mess", "ends with <mess");
        check("x\n<mess", "x\n<mess");
    }

    #[test]
    fn drops_a_tag_wrapping_the_reply() {
        check(
            "<message from=\"agent\" name=\"default\">\nHello\n</message>",
            "Hello",
        );
        check("\n<MESSAGE from=\"agent\">Hello</message>", "Hello");
        check(
            "<message from=\"agent\">\nHello\n</message>\n\n<message from=\"user\">\nmore\n</message>",
            "Hello",
        );
        check("<message from=\"agent\">\nunclosed", "unclosed");
        check("<message>\n", "");
    }

    #[test]
    fn ends_where_the_model_writes_as_someone_else() {
        check(
            "Done.\n\n<message from=\"user\">\nThanks!\n</message>",
            "Done.",
        );
        check("Done.\n</message>\n\n<message from=\"user\">", "Done.");
        check("Done.\n</Message", "Done.\n</Message");
        check("Done.\n</message>", "Done.");
    }

    #[test]
    fn leaves_tags_in_code_blocks() {
        let code = "Like this:\n\n```text\n<message from=\"user\">\nhi\n</message>\n```\n\nok";
        check(code, code);
        check(
            "```\n<message>\n```\n<message from=\"user\">",
            "```\n<message>\n```",
        );
        check(
            "<message from=\"agent\">\n```\nx</message>\n```\ny</message>z",
            "```\nx</message>\n```\ny",
        );
    }

    #[test]
    fn closes_code_blocks_only_with_a_matching_fence() {
        check(
            "```\n~~~\n<message from=\"user\">\n```\n<message>",
            "```\n~~~\n<message from=\"user\">\n```",
        );
        check(
            "````md\n```\n<message>\n```rust\n````\n</message>",
            "````md\n```\n<message>\n```rust\n````",
        );
        check("    ```\n<message>", "    ```");
    }

    #[test]
    fn cancels_the_model_only_once_it_writes_as_someone_else() {
        let mut unframe = Unframe::new("");
        assert_eq!(
            unframe.push("<message>\nI'll look.\n</message>"),
            "I'll look."
        );
        assert!(!unframe.cancelled());
        assert_eq!(unframe.push("\n\n"), "");
        assert!(!unframe.cancelled());
        assert_eq!(unframe.push("<message from=\"user\">"), "");
        assert!(unframe.cancelled());

        let mut unframe = Unframe::new("");
        assert_eq!(unframe.push("Done.\n<message from=\"user\">"), "Done.");
        assert!(unframe.cancelled());
    }

    #[test]
    fn only_ends_mid_line_inside_a_dropped_wrapper() {
        check("<message>\nsee </messages> here", "see </messages> here");
        check("<message>\nsee </message/>", "see ");
        check("say </message> here", "say </message> here");
        check("<message>\nsay</message> here", "say");
        check("<message>\nnear </messag", "near </messag");
    }

    #[test]
    fn carries_on_from_a_prefill() {
        let mut unframe = Unframe::new("Started");
        assert_eq!(unframe.push(" <message>\n"), " <message>");
        assert_eq!(unframe.push("<message from=\"user\">"), "");
        assert!(unframe.cancelled());
        assert_eq!(unframe.push("more"), "");
        assert_eq!(unframe.finish(), "");

        let mut unframe = Unframe::new("");
        assert_eq!(unframe.push("one \n<mess"), "one");
        assert_eq!(unframe.interrupt(), " \n");

        let mut unframe = Unframe::new("```\n");
        assert_eq!(unframe.push("<message>\n"), "<message>");
        assert_eq!(unframe.finish(), "\n");
    }
}
