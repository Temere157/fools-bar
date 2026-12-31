# Commands

How the user controls a session by typing commands instead of messages, and how clients show the available commands and their arguments while a command is being typed.

Without a shared definition, nothing would tell the user which commands exist, a typo or missing argument would be posted to the agents as a message, and every new command would require another special case in both clients.
Instead, both clients use the same definitions to run commands, explain them, and reject anything that is not a command.

## What a command is

A command lets the user make an edit to the session's document by typing it.
It makes the same edit a button or form could make.
[Documents are the interface](sessions.md#documents-are-the-interface), so a command needs no request API and no part of the server: the client makes the edit, sync carries it, and the server acts on it as it would on any other edit.
`/repository` works this way, adding the repository to the session's list so the next command clones it in.
`/stop` works the same way, appending the same [stop](sessions.md#stopping) that the web UI's stop button does.
`/continue` does too, appending the user asking the session to [continue](sessions.md#continuing).
`/allow` and `/deny` answer the first request the session is [waiting](grants.md#asking) on, by the number of one of the choices shown with it and how far the answer reaches, editing the grants document rather than the session's.

A few commands instead act on the client itself, such as `/quit`, which edits nothing.
Only clients that can perform what such a command asks for offer it; the others neither list nor accept it.
For example, the web UI has no `/quit`, because a browser will not let it close its own tab.
`/grants` opens the screen of the session's grants in either client.
Each command is still defined once with the rest, so its name and help are the same wherever it is offered.

Each command is defined once in the [commands](../../crates/protocol/src/commands.rs) module that both clients build, just as [renderers](tools.md#renderers) are defined in the crate they share.
The definition includes its arguments, a line of help for the command and each argument, and either the edit it makes or, for the few commands that act on the client, what it does.
The usage shown to the user, such as `/repository <url> [branch]`, is generated from the arguments, so it cannot fall out of step with what the parser accepts.
The definitions are code rather than data in the catalogue: a client can run only a command for which it has the code, so there would be nothing for it to do with a command it learned about from the server.
The web UI is always the server's own version, and the terminal client already refuses a server whose schema differs from its own, as [checking versions](sessions.md#checking-versions) describes.
Therefore, the commands a client knows always make edits the server understands.

Agents' tools are separate, defined in the server for models to call; a command never runs on the server or reaches a model.
Where both perform the same action, such as adding a repository, they share the function that makes the edit, not a definition.

### Alternatives

- Posting commands as messages for the server to interpret was rejected.
  They would appear in the conversation, every agent would have to be told to ignore them, and a command written offline would be carried out whenever it synced, with nothing to show the user whether it had worked.
- Listing commands in the catalogue was also rejected for now, as described above.
  It is worth revisiting if a command ever needs the server to perform an action that no edit can request; that action would then be handled through a field the server watches, like any other request.

## What counts as a command

A draft that starts with `/`, after any whitespace, is a command and is never posted as a message.
If it does not name a known command or its arguments cannot be parsed, the client shows why beside the input and keeps the draft so it can be fixed rather than retyped.
A message that must start with `/`, such as a path, is typed with `//` and posted with one `/` removed.

Refusing every unknown command instead of posting it keeps typos away from the agents, and `//` is rare enough to type that it costs little.
For the same reason, the [echo provider](../../crates/server/src/provider/echo.rs) calls a tool for a message starting with `!call`, which is outside the commands' namespace, rather than `/call`.

Commands are accepted only in a session's message input, since that is where they make sense; the title entered when creating a session is not a command.

## Showing commands while typing

Help is shown as the draft is typed, so the user never needs to know a command's name to find it or remember its arguments to use it.
As the name is typed, the help lists the possible commands, each with its usage and summary.
Once the name is followed by a space, it shows the usage with the argument at the cursor highlighted, along with that argument's description.
A `/` alone lists every command, which is why there is no `/help`.
The help comes from the same parser that runs commands, given the text up to the cursor, so what it shows and what Enter does always agree.

Both clients show the help just above the input, since the input sits at the bottom of the screen and a list below it would be cut off.
In the terminal client, Tab already unfolds calls and reasoning, so it completes a name while the draft is a command and unfolds them otherwise.
In the web UI, the input and list follow the ARIA combobox pattern so a screen reader announces the selection.
Tapping an entry completes the name, since a phone's keyboard has no Tab.

## Completing arguments

An argument's kind will be able to offer values for completion as well as describe itself.
These values would be shown in the same list as command names.
The first kinds that can do so are those whose values a client already holds: an agent's ID from the session or a template's name from the catalogue.
Kinds whose values only the server knows, such as a repository's branches, have none, since asking would require a request API that the documents are meant to make unnecessary.
They could come later through a document that the server keeps of them.

## Commands that can't be undone

A command that can't be undone, such as deleting the session, isn't run the first time it's sent: the client says what it would do instead, and runs it only when the same draft is sent again.
Editing the draft, or hiding the help, cancels it.
Asking with a dialog was turned down: the terminal client has none, and a second send keeps the user's hands where they already are.

## Still to do

- Completing arguments, with the first command to take an agent or a template, such as one adding an agent to a running session, as [agents](agents.md#a-sessions-agents) plans.
- More commands, once the things they edit exist, such as adding an agent and removing a repository.
