//! The commands the user can type in place of a message, which both clients run and explain from the same definitions.
//!
//! A draft starting with `/` is a command, and is never posted: [`parse`] says what it does, or why it can't be run.
//! A message that has to start with `/` is typed with `//`, and posted with one `/` removed.
//! [`help`] says what to show while a draft is typed, from the same parsing, so the help and what running it does always agree.
//!
//! Most commands are edits to the session's document, or to the session's entry in the index, which any client can make.
//! One that can't be undone, such as deleting the session, asks to be confirmed: the client runs it only once the user sends the same draft twice in a row.
//! A few are actions of the client itself, such as quitting, and only the clients that can do them offer them: the others neither list nor take them.

use automerge::transaction::Transaction;

use crate::grants::{self, Effect, Grants, Reach};
use crate::{SessionId, schema};

/// A command the user can type, as `/` followed by its name and arguments.
pub struct Command {
    pub name: &'static str,
    pub arguments: &'static [Argument],
    /// What the command does, in one line.
    pub summary: &'static str,
    pub action: Action,
    /// What to tell the user before running the command, given its arguments, for a command that can't be undone; the client runs it only when the same draft is sent again.
    pub confirm: Option<fn(&[&str]) -> &'static str>,
}

/// What running a command does.
#[derive(Clone, Copy)]
pub enum Action {
    /// An edit to the session's document, given the command's arguments.
    Edit(fn(&mut Transaction<'_>, &[&str], &Context<'_>)),
    /// An edit to the index, given the session it's typed in and the command's arguments.
    IndexEdit(fn(&mut Transaction<'_>, &SessionId, &[&str], &Context<'_>)),
    /// An edit to the grants, given the session it's typed in and the command's arguments.
    GrantsEdit(fn(&mut Transaction<'_>, &SessionId, &[&str], &Context<'_>)),
    /// Shows what the user has granted the session, which each client does in its own way.
    ShowGrants,
    /// Quits the client, which only the terminal client can do; a browser won't let a page close its own tab.
    Quit,
}

/// The client a draft is typed in, which decides the commands on offer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Client {
    Terminal,
    Web,
}

/// What a command's edit needs to know of the client running it.
pub struct Context<'a> {
    /// The time by the client's clock, in milliseconds since the Unix epoch.
    pub now: i64,
    /// The client's name and version, as a message it posts records them.
    pub client: &'a str,
    /// The browser's user agent, in the web UI.
    pub user_agent: Option<&'a str>,
    /// The IANA name of the client's time zone, if it can tell.
    pub time_zone: Option<&'a str>,
}

/// One of a command's arguments.
pub struct Argument {
    pub name: &'static str,
    pub optional: bool,
    pub kind: Kind,
    /// What the argument is for, in one line.
    pub description: &'static str,
    /// The words it can be, if it can't be just anything.
    pub choices: &'static [&'static str],
}

/// How much of the draft an argument takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A single word, ending at whitespace.
    Word,
    /// The rest of the line, for an argument that is prose; only ever the last argument.
    Rest,
    /// A single word that's a number from 1 up.
    Number,
    /// A single word that's an emoji or an emoji's shortcode, such as `:+1:`.
    Emoji,
}

/// Every command, in the order they're listed.
pub const COMMANDS: &[Command] = &[
    Command {
        name: "repository",
        arguments: &[
            Argument {
                name: "url",
                optional: false,
                kind: Kind::Word,
                description: "where to clone the repository from",
                choices: &[],
            },
            Argument {
                name: "branch",
                optional: true,
                kind: Kind::Word,
                description: "the branch to start from, by default the repository's default branch",
                choices: &[],
            },
        ],
        summary: "add a repository for the next command to clone into the sandbox",
        action: Action::Edit(|tx, args, _| {
            schema::add_repository_at(tx, args[0], args.get(1).copied())
        }),
        confirm: None,
    },
    Command {
        name: "rename",
        arguments: &[Argument {
            name: "title",
            optional: false,
            kind: Kind::Rest,
            description: "the session's new title",
            choices: &[],
        }],
        summary: "give the session a new title",
        action: Action::IndexEdit(|tx, id, args, _| schema::rename_session(tx, id, args[0])),
        confirm: None,
    },
    Command {
        name: "react",
        arguments: &[
            Argument {
                name: "emoji",
                optional: false,
                kind: Kind::Emoji,
                description: "an emoji, or its shortcode such as :+1:; reacting with one you already have takes it off",
                choices: &[],
            },
            Argument {
                name: "back",
                optional: true,
                kind: Kind::Number,
                description: "which message to react to, counting back from the latest that isn't yours, which is 1",
                choices: &[],
            },
        ],
        summary: "react to the latest message that isn't yours, or take the reaction off",
        action: Action::Edit(react),
        confirm: None,
    },
    Command {
        name: "stop",
        arguments: &[],
        summary: "stop the session until you write again",
        action: Action::Edit(|tx, _, cx| stop(tx, cx)),
        confirm: None,
    },
    Command {
        name: "continue",
        arguments: &[],
        summary: "carry on without a new message",
        action: Action::Edit(|tx, _, cx| continue_session(tx, cx)),
        confirm: None,
    },
    Command {
        name: "archive",
        arguments: &[TREE],
        summary: "hide the session away and hold it until you write in it again",
        action: Action::IndexEdit(|tx, id, args, cx| {
            for id in with_tree(tx, id, args) {
                schema::archive_session(tx, &id, cx.now);
            }
        }),
        confirm: None,
    },
    Command {
        name: "unarchive",
        arguments: &[TREE],
        summary: "bring the session back from the archive",
        action: Action::IndexEdit(|tx, id, args, _| {
            for id in with_tree(tx, id, args) {
                schema::unarchive_session(tx, &id);
            }
        }),
        confirm: None,
    },
    Command {
        name: "delete",
        arguments: &[TREE],
        summary: "delete the session, its sandbox and its commits for good",
        action: Action::IndexEdit(|tx, id, args, cx| {
            for id in with_tree(tx, id, args) {
                schema::delete_session(tx, &id, cx.now);
            }
        }),
        confirm: Some(|args| {
            if args.is_empty() {
                "send again to delete this session for good"
            } else {
                "send again to delete this session and every session it created for good"
            }
        }),
    },
    Command {
        name: "allow",
        arguments: &[CHOICE, REACH],
        summary: "allow what the session's first request asks, as the choice numbered",
        action: Action::GrantsEdit(|tx, id, args, cx| answer(tx, id, args, Effect::Allow, cx)),
        confirm: None,
    },
    Command {
        name: "deny",
        arguments: &[CHOICE, REACH],
        summary: "deny what the session's first request asks, as the choice numbered",
        action: Action::GrantsEdit(|tx, id, args, cx| answer(tx, id, args, Effect::Deny, cx)),
        confirm: None,
    },
    Command {
        name: "grants",
        arguments: &[],
        summary: "show what's allowed and denied in this session",
        action: Action::ShowGrants,
        confirm: None,
    },
    Command {
        name: "quit",
        arguments: &[],
        summary: "quit the client",
        action: Action::Quit,
        confirm: None,
    },
];

/// The argument of the commands that can act on the sessions a session created too.
const TREE: Argument = Argument {
    name: "tree",
    optional: true,
    kind: Kind::Word,
    description: "tree to do the same to every session it created, and those they created",
    choices: &["tree"],
};

/// The choice of `/allow` and `/deny`.
const CHOICE: Argument = Argument {
    name: "choice",
    optional: false,
    kind: Kind::Number,
    description: "the number of the choice, as the request lists them; widening a rule keeps whether it allows or denies",
    choices: &[],
};

/// How far an answer of `/allow` and `/deny` holds.
const REACH: Argument = Argument {
    name: "where",
    optional: true,
    kind: Kind::Word,
    description: "how far the answer holds: once, session (the default), agent for every agent like this one, or everywhere",
    choices: &["once", "session", "agent", "everywhere"],
};

/// Answers the session's first request waiting on the user with the choice numbered in `args`, held as far as the reach after it says.
fn answer(
    tx: &mut Transaction<'_>,
    id: &SessionId,
    args: &[&str],
    effect: Effect,
    cx: &Context<'_>,
) {
    let Ok(read) = Grants::read(tx) else {
        return;
    };
    let Some(request) = read.waiting_in(id).first().map(|r| (*r).clone()) else {
        return;
    };
    let choices = read.choices(&request);
    let Some(choice) = args[0]
        .parse::<usize>()
        .ok()
        .and_then(|n| choices.get(n.checked_sub(1)?))
    else {
        return;
    };
    let reach = args
        .get(1)
        .and_then(|r| Reach::from_word(r))
        .unwrap_or(Reach::Session);
    grants::answer_all(tx, &[request], choice, effect, reach, cx.now);
}

/// The session `id`, followed by every session it created if the command was given `tree`.
fn with_tree(tx: &Transaction<'_>, id: &SessionId, args: &[&str]) -> Vec<SessionId> {
    let mut ids = vec![id.clone()];
    if args.first() == Some(&"tree")
        && let Ok(index) = schema::Index::read(tx)
    {
        ids.extend(index.descendants(id));
    }
    ids
}

/// Toggles the user's reaction on a message, as `/react` does: the latest message that isn't the user's and can be reacted to, or as many back as the second argument says.
fn react(tx: &mut Transaction<'_>, args: &[&str], cx: &Context<'_>) {
    let Some(emoji) = schema::emoji(args[0]) else {
        return;
    };
    let back = args
        .get(1)
        .and_then(|n| n.parse::<usize>().ok())
        .unwrap_or(1);
    let Ok(session) = schema::Session::read(tx) else {
        return;
    };
    let Some(message) = session
        .messages
        .iter()
        .rev()
        .filter(|m| {
            m.author != schema::Author::User
                && m.status == schema::MessageStatus::Complete
                && m.reactable()
        })
        .nth(back - 1)
    else {
        return;
    };
    schema::toggle_reaction(tx, &message.id, emoji, &schema::Author::User, cx.now);
}

/// Stops the session, as `/stop` and the clients' buttons for it do.
pub fn stop(tx: &mut Transaction<'_>, cx: &Context<'_>) {
    let id = schema::new_message_id();
    schema::push_stop(tx, &id, cx.now);
    schema::set_client(tx, &id, cx.client, cx.user_agent, cx.time_zone);
}

/// Asks the session to continue, as `/continue` does.
pub fn continue_session(tx: &mut Transaction<'_>, cx: &Context<'_>) {
    let id = schema::new_message_id();
    schema::push_continue(tx, &id, cx.now);
    schema::set_client(tx, &id, cx.client, cx.user_agent, cx.time_zone);
}

impl Command {
    /// The command with this name, if `client` offers one.
    pub fn named(name: &str, client: Client) -> Option<&'static Command> {
        offered(client).find(|c| c.name == name)
    }

    /// Whether `client` can run the command.
    pub fn offered_by(&self, client: Client) -> bool {
        match self.action {
            Action::Edit(_)
            | Action::IndexEdit(..)
            | Action::GrantsEdit(_)
            | Action::ShowGrants => true,
            Action::Quit => client == Client::Terminal,
        }
    }

    /// How the command is typed, such as `/repository <url> [branch]`.
    pub fn usage(&self) -> String {
        let mut usage = format!("/{}", self.name);
        for argument in self.arguments {
            usage.push(' ');
            usage.push_str(&argument.placeholder());
        }
        usage
    }

    fn required(&self) -> usize {
        self.arguments.iter().filter(|a| !a.optional).count()
    }

    fn takes_rest(&self) -> bool {
        self.arguments.last().is_some_and(|a| a.kind == Kind::Rest)
    }
}

impl Argument {
    /// The argument as it's shown in a command's usage: `<name>`, or `[name]` if it's optional, with `…` after one taking the rest of the line.
    pub fn placeholder(&self) -> String {
        let rest = if self.kind == Kind::Rest { "…" } else { "" };
        if self.optional {
            format!("[{}{rest}]", self.name)
        } else {
            format!("<{}{rest}>", self.name)
        }
    }
}

/// What a draft is, once the user asks for it to be sent.
#[derive(Debug, PartialEq, Eq)]
pub enum Draft<'a> {
    /// A message to post, with any escaping `/` removed.
    Message(&'a str),
    /// A command to run.
    Command(Invocation<'a>),
    /// Something that looks like a command but can't be run, and why.
    Invalid(String),
}

/// A command with the arguments it was typed with.
#[derive(Debug, PartialEq, Eq)]
pub struct Invocation<'a> {
    pub command: &'static Command,
    pub arguments: Vec<&'a str>,
}

impl std::fmt::Debug for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "/{}", self.name)
    }
}

impl PartialEq for Command {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}

impl Eq for Command {}

impl Invocation<'_> {
    /// Makes the command's edit to the session's document, if it edits that.
    pub fn run(&self, tx: &mut Transaction<'_>, cx: &Context<'_>) {
        if let Action::Edit(edit) = self.command.action {
            edit(tx, &self.arguments, cx);
        }
    }

    /// Makes the command's edit to the index, for the session `id` it was typed in, if it edits that.
    pub fn run_on_index(&self, tx: &mut Transaction<'_>, id: &SessionId, cx: &Context<'_>) {
        if let Action::IndexEdit(edit) = self.command.action {
            edit(tx, id, &self.arguments, cx);
        }
    }

    /// Makes the command's edit to the grants, for the session `id` it was typed in, if it edits them.
    pub fn run_on_grants(&self, tx: &mut Transaction<'_>, id: &SessionId, cx: &Context<'_>) {
        if let Action::GrantsEdit(edit) = self.command.action {
            edit(tx, id, &self.arguments, cx);
        }
    }

    /// Whether the command edits the grants.
    pub fn edits_grants(&self) -> bool {
        matches!(self.command.action, Action::GrantsEdit(_))
    }

    /// Whether the command shows the session's grants.
    pub fn shows_grants(&self) -> bool {
        matches!(self.command.action, Action::ShowGrants)
    }

    /// Whether the command edits the session's document, rather than the index or being an action of the client's own.
    pub fn edits(&self) -> bool {
        matches!(self.command.action, Action::Edit(_))
    }

    /// Whether the command edits the index.
    pub fn edits_index(&self) -> bool {
        matches!(self.command.action, Action::IndexEdit(_))
    }

    /// What to tell the user before running it, if it has to be confirmed by sending it again.
    pub fn confirm(&self) -> Option<&'static str> {
        self.command.confirm.map(|confirm| confirm(&self.arguments))
    }

    /// Whether it asks the session for a reply, as a message would, so a client takes the session out of the archive along with it.
    pub fn wakes(&self) -> bool {
        self.command.name == "continue"
    }
}

/// The commands `client` offers, in the order they're listed.
pub fn offered(client: Client) -> impl Iterator<Item = &'static Command> {
    COMMANDS.iter().filter(move |c| c.offered_by(client))
}

/// Says what a draft is: a message to post, a command to run, or a command that can't be.
pub fn parse(text: &str, client: Client) -> Draft<'_> {
    let trimmed = text.trim_start();
    if let Some(message) = trimmed.strip_prefix("//") {
        return Draft::Message(&trimmed[trimmed.len() - message.len() - 1..]);
    }
    let Some(rest) = trimmed.strip_prefix('/') else {
        return Draft::Message(text);
    };
    let (name, rest) = split_word(rest);
    let Some(command) = Command::named(name, client) else {
        return Draft::Invalid(unknown(name));
    };
    let arguments = split_arguments(command, rest);
    if arguments.len() < command.required() {
        let missing = &command.arguments[arguments.len()];
        return Draft::Invalid(format!("/{} needs {}", command.name, missing.placeholder()));
    }
    if arguments.len() > command.arguments.len() {
        return Draft::Invalid(too_many(command));
    }
    for (argument, typed) in command.arguments.iter().zip(&arguments) {
        if argument.kind == Kind::Number && typed.parse::<usize>().map_or(true, |n| n == 0) {
            return Draft::Invalid(format!(
                "{} has to be a number from 1, not {typed}",
                argument.placeholder()
            ));
        }
        if argument.kind == Kind::Emoji && schema::emoji(typed).is_none() {
            return Draft::Invalid(format!(
                "{} has to be an emoji or a shortcode such as :+1:, not {typed}",
                argument.placeholder()
            ));
        }
        if !argument.choices.is_empty() && !argument.choices.contains(typed) {
            return Draft::Invalid(format!(
                "{} can only be {}, not {typed}",
                argument.placeholder(),
                argument.choices.join(" or ")
            ));
        }
    }
    Draft::Command(Invocation { command, arguments })
}

/// What to show while a draft is being typed, given the text before the cursor; nothing for a draft that isn't a command.
pub fn help(before_cursor: &str, client: Client) -> Option<Help> {
    let trimmed = before_cursor.trim_start();
    if trimmed.starts_with("//") {
        return None;
    }
    let rest = trimmed.strip_prefix('/')?;
    let Some((name, rest)) = rest.split_once(char::is_whitespace) else {
        let matching: Vec<_> = offered(client)
            .filter(|c| c.name.starts_with(rest))
            .collect();
        return Some(if matching.is_empty() {
            Help::Error(format!("no command starts with /{rest}"))
        } else {
            Help::Names(matching)
        });
    };
    let Some(command) = Command::named(name, client) else {
        return Some(Help::Error(unknown(name)));
    };
    // A command without arguments has no usage to point into, so it's shown as while being named.
    if command.arguments.is_empty() && rest.trim().is_empty() {
        return Some(Help::Names(vec![command]));
    }
    // The cursor is in the last argument begun, or in a new one after whitespace.
    let mut index = split_arguments(command, rest).len();
    if !rest.is_empty() && !rest.ends_with(char::is_whitespace) {
        index -= 1;
    }
    if command.takes_rest() {
        index = index.min(command.arguments.len() - 1);
    }
    if index >= command.arguments.len() {
        return Some(Help::Error(too_many(command)));
    }
    Some(Help::Usage {
        command,
        argument: index,
    })
}

/// What to show of the commands while a draft is typed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Help {
    /// The commands whose names start with what's typed of the name.
    Names(Vec<&'static Command>),
    /// The command whose arguments are being typed, and the argument the cursor is in, by its place.
    Usage {
        command: &'static Command,
        argument: usize,
    },
    /// Why what's typed can't be a command.
    Error(String),
}

/// The draft once the name of `command` is completed: the name after `/`, and a space to start its arguments.
pub fn complete(command: &Command) -> String {
    format!("/{} ", command.name)
}

fn too_many(command: &Command) -> String {
    format!("too many arguments: {}", command.usage())
}

fn unknown(name: &str) -> String {
    if name.is_empty() {
        "type a command after /, or // to start a message with /".to_owned()
    } else {
        format!("no command /{name}; type // to start a message with /")
    }
}

/// Splits off the word at the start of `text`, returning it and what follows.
fn split_word(text: &str) -> (&str, &str) {
    text.split_once(char::is_whitespace).unwrap_or((text, ""))
}

/// The arguments typed after a command's name, the last taking the rest of the line if it's of that kind.
fn split_arguments<'a>(command: &Command, mut rest: &'a str) -> Vec<&'a str> {
    let mut arguments = Vec::new();
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            return arguments;
        }
        let kind = command.arguments.get(arguments.len()).map(|a| a.kind);
        if kind == Some(Kind::Rest) {
            arguments.push(rest.trim_end());
            return arguments;
        }
        let (word, tail) = split_word(rest);
        arguments.push(word);
        rest = tail;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Draft<'_> {
        super::parse(text, Client::Terminal)
    }

    fn help(before_cursor: &str) -> Option<Help> {
        super::help(before_cursor, Client::Terminal)
    }

    fn repository() -> &'static Command {
        Command::named("repository", Client::Terminal).unwrap()
    }

    #[test]
    fn usage_is_built_from_the_arguments() {
        assert_eq!(repository().usage(), "/repository <url> [branch]");
    }

    #[test]
    fn plain_text_is_a_message() {
        assert_eq!(parse("hello /there"), Draft::Message("hello /there"));
    }

    #[test]
    fn a_double_slash_posts_one_slash() {
        assert_eq!(parse("//etc/hosts"), Draft::Message("/etc/hosts"));
        assert_eq!(parse("  //x"), Draft::Message("/x"));
    }

    #[test]
    fn parses_a_command_and_its_arguments() {
        assert_eq!(
            parse("/repository https://example.com/a  dev "),
            Draft::Command(Invocation {
                command: repository(),
                arguments: vec!["https://example.com/a", "dev"],
            })
        );
        assert_eq!(
            parse("/repository https://example.com/a"),
            Draft::Command(Invocation {
                command: repository(),
                arguments: vec!["https://example.com/a"],
            })
        );
    }

    #[test]
    fn refuses_what_isnt_a_command() {
        assert_eq!(
            parse("/repo x"),
            Draft::Invalid("no command /repo; type // to start a message with /".to_owned())
        );
        assert_eq!(
            parse("/"),
            Draft::Invalid("type a command after /, or // to start a message with /".to_owned())
        );
        assert_eq!(
            parse("/repository"),
            Draft::Invalid("/repository needs <url>".to_owned())
        );
        assert_eq!(
            parse("/repository a b c"),
            Draft::Invalid("too many arguments: /repository <url> [branch]".to_owned())
        );
    }

    #[test]
    fn helps_with_the_name_then_each_argument() {
        assert_eq!(help("hello"), None);
        assert_eq!(help("//x"), None);
        assert_eq!(help("/"), Some(Help::Names(COMMANDS.iter().collect())));
        assert_eq!(help("/rep"), Some(Help::Names(vec![repository()])));
        let stop = Command::named("stop", Client::Terminal).unwrap();
        assert_eq!(help("/stop "), Some(Help::Names(vec![stop])));
        assert_eq!(
            help("/stop now"),
            Some(Help::Error("too many arguments: /stop".to_owned()))
        );
        assert_eq!(
            help("/x"),
            Some(Help::Error("no command starts with /x".to_owned()))
        );
        let usage = |argument| {
            Some(Help::Usage {
                command: repository(),
                argument,
            })
        };
        assert_eq!(help("/repository "), usage(0));
        assert_eq!(help("/repository http"), usage(0));
        assert_eq!(help("/repository http "), usage(1));
        assert_eq!(help("/repository http de"), usage(1));
        assert_eq!(
            help("/repository http dev "),
            Some(Help::Error(
                "too many arguments: /repository <url> [branch]".to_owned()
            ))
        );
    }

    #[test]
    fn offers_quitting_only_where_the_client_can_quit() {
        assert!(matches!(parse("/quit"), Draft::Command(i) if !i.edits()));
        assert_eq!(
            super::parse("/quit", Client::Web),
            Draft::Invalid(unknown("quit"))
        );
        assert_eq!(
            super::help("/q", Client::Web),
            Some(Help::Error("no command starts with /q".to_owned()))
        );
    }

    #[test]
    fn an_argument_with_choices_takes_only_those() {
        let archive = Command::named("archive", Client::Terminal).unwrap();
        assert_eq!(archive.usage(), "/archive [tree]");
        assert!(matches!(parse("/archive"), Draft::Command(i) if i.arguments.is_empty()));
        assert!(matches!(parse("/archive tree"), Draft::Command(i) if i.arguments == ["tree"]));
        assert_eq!(
            parse("/archive all"),
            Draft::Invalid("[tree] can only be tree, not all".to_owned())
        );
    }

    #[test]
    fn answering_takes_a_number_and_how_far_it_holds() {
        let allow = Command::named("allow", Client::Web).unwrap();
        assert_eq!(allow.usage(), "/allow <choice> [where]");
        assert!(matches!(parse("/allow 2 everywhere"), Draft::Command(i) if i.edits_grants()));
        assert_eq!(
            parse("/allow two"),
            Draft::Invalid("<choice> has to be a number from 1, not two".to_owned())
        );
        assert_eq!(
            parse("/deny 0"),
            Draft::Invalid("<choice> has to be a number from 1, not 0".to_owned())
        );
        assert!(matches!(parse("/grants"), Draft::Command(i) if i.shows_grants()));
    }

    #[test]
    fn deleting_asks_to_be_confirmed() {
        let Draft::Command(delete) = parse("/delete") else {
            panic!("/delete is a command");
        };
        assert!(delete.edits_index());
        assert_eq!(
            delete.confirm(),
            Some("send again to delete this session for good")
        );
        let Draft::Command(archive) = parse("/archive") else {
            panic!("/archive is a command");
        };
        assert_eq!(archive.confirm(), None);
    }

    #[test]
    fn an_argument_can_take_the_rest_of_the_line() {
        static REST: Command = Command {
            name: "title",
            arguments: &[Argument {
                name: "title",
                optional: false,
                kind: Kind::Rest,
                description: "",
                choices: &[],
            }],
            summary: "",
            action: Action::Edit(|_, _, _| {}),
            confirm: None,
        };
        assert_eq!(REST.usage(), "/title <title…>");
        assert_eq!(split_arguments(&REST, "  a b  c "), vec!["a b  c"]);
    }
}
