# Agents

How agents are defined, how a session comes to have them, and what's left before a session can have several.

[Participants](participants.md#agents-and-their-ids) settled what an agent is to a session: an instance of a template, under an id unique within the session.
A template is a named definition of an agent: the model it replies with, its instructions, a description and display name for clients, and later its tools.
Its name is what an instance takes as its id, so it follows the same rule: it reads as a name, and is shown to models and used to address agents.

## Where templates are defined

Each template is a Markdown file of its own, in an `agents` directory beside the configuration file, named for the template; its body is the instructions and its other fields are front matter, as the [templates](../../crates/server/src/agents.rs) module describes.
Instructions are long prose the user edits as text, so they get a file of their own rather than a string in the configuration, and the file can be read, diffed and previewed as Markdown.
Keeping the other fields in the same file keeps everything about an agent in one place, and adding or removing an agent is adding or removing a file.
The configuration file keeps the providers and the default model, which templates refer to but don't define.

Tables under `agents` in the configuration file were turned down: instructions in a TOML string are awkward to write, and pointing each table at a separate instructions file splits one agent across two files.

The front matter is YAML, between `---` lines, as most Markdown tools expect.
It's parsed with `serde-saphyr`, since `serde_yaml` is no longer maintained and its forks either carry advisories or are barely maintained themselves.

A file whose front matter or model doesn't check out is left out with a warning rather than stopping the server, so one bad template doesn't take every session down.
The `default` template is a file like any other, and the server supplies one with no instructions and the default model when there isn't, so running without templates, or without a configuration at all, works as it did before templates.

## Templates are read live

A session's agents refer to their templates by name, and each reply reads its template's file when the reply starts.
Editing a template changes how every session's instances of it behave from their next reply, which is what editing an agent's instructions is for.

Copying the template into the session when the instance is created was turned down.
It would make a session reproducible, but leaves the user no way to fix an agent's instructions everywhere at once, and the reply's metadata is the better place to record what produced it.
So a reply records the template it was generated from, beside the provider and model.

A session whose agent names a template that's missing, or whose file doesn't check out, can't reply.
Until clients are shown failures, as [sessions](sessions.md#still-to-do) plans, the server logs it and leaves the session idle, and tries again when the catalogue changes.

## The system prompt

Providers are handed the replying agent's system prompt ahead of the conversation.
It starts with the server's own preamble, naming the agent and saying what the `<message>` tags mean and how much to trust each kind of author, as [participants](participants.md#trust) sets out, and the template's instructions follow.
The preamble is what turns the tags from labels into something a model can rely on, so every agent gets it, and it lives in the server's code rather than being repeated in every template.
Like the rest of a request, the system prompt renders the same way every time for the same agent and template, so the provider's cache holds across replies.

A system prompt is the first message in every API the project targets, and llama.cpp's chat templates all accept one there, so there's no fallback for providers without one.

## Templates reach clients

Clients need the templates to offer them when a session is created, and to show an agent's display name.
As with everything else clients see, they get them through a document: a catalogue the server writes from the templates, with everything but their instructions, which clients don't need and can be long.
Later it can carry the models each provider offers too, which [sessions](sessions.md#still-to-do) wants clients to see.

The server rewrites the catalogue at startup and when the agents directory changes, so it lists the templates replies will use.
It notices changes by looking at the directory every few seconds rather than watching it with inotify: the directory holds a handful of files, a reply reads its template afresh anyway, and polling needs no dependency and behaves the same everywhere the server runs.

## A session's agents

A session lists its agents in its document, each id with the template it was made from.
A session with no list has just `default`, so sessions from before the list need no migration, and a client that creates a session with only the `default` agent writes none.
The list is chosen by the user, so clients write it, in the change after the document's first one, which has to be the same from every replica.

Adding an agent to a running session will add to the list, and an instance is never renamed or removed while messages carry its id; removing one will mark it as gone, so clients can still label its messages.

## Still to do

- Several agents in a session.
  A session that lists more than one is answered by just the first until then.
  It needs the reply rule [participants](participants.md#still-to-do) plans: an agent replies only to the user's messages and to messages addressed to it, and the server stops agents answering each other after a few exchanges without the user.
  With one agent that rule gives the same replies as now.
  Each instance replies independently, so the server will run one task per instance rather than per session, each looking at the document from its own agent's point of view as the single task does now.
  Clients will choose several agents for a session, add them later, and address a message to one by setting its recipient.
- Tools in templates, once the [goals](goals.md#open-questions) settle where an agent does its work.
- Whether a template can inherit from another, such as a reviewer that is the default with extra instructions.
  Left until there are enough templates to repeat themselves.
- Whether the instructions should be able to refer to the session, such as its id or the other agents in it, through placeholders the server fills in.
  The preamble could list a session's agents instead, which keeps templates plain text.
- Whether the server should reload the rest of its configuration without restarting too, as it does templates, so adding a provider doesn't stop running replies.
