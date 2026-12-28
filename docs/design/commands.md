# Commands

How the user drives a session by typing commands in place of a message, and how clients show which commands there are and what they take while one is being typed.

Typing `/repository <url> [branch]` is the first command, and each client recognises it before posting what was typed.
That works for one command, but nothing tells the user it exists, a typo or a missing URL is posted to the agents as a message, and every new command would mean another special case in both clients.
So commands become something both clients know by the same definitions, which they use to run them, to explain them and to refuse what isn't one.

## What a command is

A command is a way for the user to make an edit to the session's document by typing it, the same edit a button or a form could make.
[Documents are the interface](sessions.md#documents-are-the-interface), so a command needs no request API and no part of the server: the client makes the edit, sync carries it, and the server acts on it as it would on any other.
`/repository` already works this way, adding the repository to the session's list for the next command to clone in.

Each command is defined once, in the [protocol](../../crates/protocol/src/lib.rs) crate both clients build, as [renderers](tools.md#renderers) are in the crate they share:

- Its name, which follows the `/`.
- Its arguments, in order, each with a name, whether it's optional, a kind and a short description.
  A kind is a single word, such as a URL or a branch, or the rest of the line, for an argument that is prose, such as a title.
- A one-line summary of what it does.
- The edit it makes, given its parsed arguments and the session.

The usage shown to the user, such as `/repository <url> [branch]`, is built from the arguments, so it can't fall out of step with what the parser takes.
The definitions are code rather than data in the catalogue: a client can only run a command it has the code for, so there would be nothing for it to do with one it learned about from the server.
The web UI is always the server's own version, and the terminal client already refuses a server whose schema differs from its own, as [checking versions](sessions.md#checking-versions) describes, so the commands a client knows always make edits the server understands.

Agents' tools are a separate thing, defined in the server for models to call, and a command never runs on the server or reaches a model.
Where both do the same thing, such as adding a repository, they share the function that makes the edit, not a definition.

### Alternatives

- Posting commands as messages for the server to interpret was turned down.
  They'd sit in the conversation, every agent would have to be told to ignore them, and a command written offline would be acted on whenever it synced, with nothing to show the user whether it had worked.
- Listing commands in the catalogue was turned down for now, as above.
  It's worth revisiting if a command ever needs the server to do something no edit can ask for, which would then be done through a field the server watches, like any other request.

## What counts as a command

A draft that starts with `/` is a command, and is never posted as a message.
If it names no command, or its arguments don't parse, the client shows why beneath the input and keeps the draft, so it can be fixed rather than retyped.
A message that has to start with `/`, such as a path, is typed with `//`, and posted with one `/` removed.

Refusing every unknown command, rather than posting it, is what keeps typos away from the agents, and `//` is rare enough to type that it costs little.
The [echo provider](../../crates/server/src/provider/echo.rs) calls a tool when a message starts with `/call`, so that trigger moves out of the command namespace, to `!call`, with the tests that use it.

Commands are taken in a session's message input only, since that's where they make sense; the title typed when creating a session isn't one.

## Showing commands while typing

The help is shown as the draft is typed, so the user never needs to know a command's name to find it or remember its arguments to use it.
What's shown depends on where the cursor is in the draft:

- While the command's name is being typed, from the `/` onwards, a list of the commands whose names start with what's typed, each with its usage and summary, the first selected.
  A `/` alone lists every command, which is why there's no `/help`.
- Once the name is complete and followed by a space, a single line with the command's usage, the argument the cursor is in emphasised, followed by that argument's description, or the summary while no argument is begun.
- With nothing matching, a line saying so, which is the same error Enter would give.

Up and down move the selection in the list, Tab completes the selected name and the space after it, and Escape hides the help until the draft changes.
Enter runs a draft that parses, completes the selected name when the name is still being typed, and otherwise shows the error.
The parser behind all of this is the one that runs commands, given the text up to the cursor, so what the help says and what Enter does always agree.

In the terminal client the list is drawn over the bottom of the conversation, just above the input, in the same style as the list of agents when creating a session, and the status line's hints change to those of the list.
Tab already unfolds calls and reasoning, so it completes while the draft starts with `/` and unfolds otherwise.
The input only ever has its cursor at the end, so the help is always about the last argument.

In the web UI the list is a listbox below the input, which follows the ARIA combobox pattern so a screen reader announces the selection.
Tapping an entry completes it, since a phone's keyboard has no Tab, and a tap or Enter on a complete draft runs it.

## Completing arguments

An argument's kind will be able to offer values to complete as well as describe itself, shown in the same list as names are.
The first kinds that can are those whose values a client already holds: an agent's id from the session, or a template's name from the catalogue.
Kinds whose values only the server knows, such as a repository's branches, have none, since asking would need a request API that the documents are meant to make unnecessary; they could come later through a document the server keeps of them.

## Still to do

In the order they're meant to be built:

- The definitions and parser, with `/repository` moved into them, unknown commands refused, `//` posting a literal `/`, and the echo provider's trigger moved to `!call`.
  Each client's input then only asks the shared parser what a draft is, replacing its special case for `/repository`.
- The help in the terminal client, with snapshots of the list after `/`, the usage line after `/repository `, and an error.
- The same in the web UI, with the same snapshots, and the browser test typing a command and completing it.
- Completing arguments, with the first command that takes an agent or a template, such as one adding an agent to a running session as [agents](agents.md#a-sessions-agents) plans.

Commands that would follow the same pattern, once what they edit exists, include adding an agent, renaming the session and removing a repository.
