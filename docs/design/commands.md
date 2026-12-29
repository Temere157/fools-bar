# Commands

How the user drives a session by typing commands in place of a message, and how clients show which commands there are and what they take while one is being typed.

Without a shared definition, nothing tells the user which commands exist, a typo or a missing argument would be posted to the agents as a message, and every new command would mean another special case in both clients.
So both clients know commands by the same definitions, which they use to run them, to explain them and to refuse what isn't one.

## What a command is

A command is a way for the user to make an edit to the session's document by typing it, the same edit a button or a form could make.
[Documents are the interface](sessions.md#documents-are-the-interface), so a command needs no request API and no part of the server: the client makes the edit, sync carries it, and the server acts on it as it would on any other.
`/repository` works this way, adding the repository to the session's list for the next command to clone in, and so does `/stop`, appending the same [stop](sessions.md#stopping) the web UI's stop button does.

A few commands instead act on the client itself, such as `/quit`, which edit nothing.
Only the clients that can do what such a command asks offer it, and the others neither list it nor take it, so the web UI, which a browser won't let close its own tab, has no `/quit`.
Each is still defined once with the rest, so its name and help are the same wherever it's offered.

Each command is defined once, in the [commands](../../crates/protocol/src/commands.rs) module both clients build, as [renderers](tools.md#renderers) are in the crate they share, with its arguments, a line of help for it and each argument, and the edit it makes or, for the few that act on the client, what it does.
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

A draft that starts with `/`, after any whitespace, is a command, and is never posted as a message.
If it names no command, or its arguments don't parse, the client shows why beside the input and keeps the draft, so it can be fixed rather than retyped.
A message that has to start with `/`, such as a path, is typed with `//`, and posted with one `/` removed.

Refusing every unknown command, rather than posting it, is what keeps typos away from the agents, and `//` is rare enough to type that it costs little.
For the same reason the [echo provider](../../crates/server/src/provider/echo.rs) calls a tool for a message starting with `!call`, outside the commands' namespace, rather than `/call`.

Commands are taken in a session's message input only, since that's where they make sense; the title typed when creating a session isn't one.

## Showing commands while typing

The help is shown as the draft is typed, so the user never needs to know a command's name to find it or remember its arguments to use it.
While the name is typed, it lists the commands it could be, each with its usage and summary; once the name is followed by a space, it shows the usage with the argument the cursor is in emphasised, and that argument's description.
A `/` alone lists every command, which is why there's no `/help`.
The help comes from the same parser that runs commands, given the text up to the cursor, so what it says and what Enter does always agree.

Both clients show it just above the input, since the input sits at the bottom of the screen and a list below it would be cut off.
In the terminal client, Tab already unfolds calls and reasoning, so it completes a name while the draft is a command and unfolds otherwise.
In the web UI the input and the list follow the ARIA combobox pattern so a screen reader announces the selection, and tapping an entry completes it, since a phone's keyboard has no Tab.

## Completing arguments

An argument's kind will be able to offer values to complete as well as describe itself, shown in the same list as names are.
The first kinds that can are those whose values a client already holds: an agent's id from the session, or a template's name from the catalogue.
Kinds whose values only the server knows, such as a repository's branches, have none, since asking would need a request API that the documents are meant to make unnecessary; they could come later through a document the server keeps of them.

## Still to do

- Completing arguments, with the first command that takes an agent or a template, such as one adding an agent to a running session as [agents](agents.md#a-sessions-agents) plans.
- More commands, once what they edit exists, such as adding an agent, renaming the session and removing a repository.
