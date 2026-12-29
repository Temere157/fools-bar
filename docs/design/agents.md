# Agents

This document explains how agents are defined, how a session acquires them, and what remains before a session can have several.

The [Participants](participants.md#agents-and-their-ids) document defines an agent within a session as an instance of a template, with an ID unique to that session.
A template is a named definition of an agent: it specifies the model the agent uses to reply, its instructions, the [tools](tools.md#tools-in-templates) it can call, and a description and display name for clients.
An instance takes the template's name as its ID, following the same rule: it reads as a name, is shown to models, and is used to address agents.

## Where templates are defined

Each template has its own Markdown file in an `agents` directory next to the configuration file.
The file is named for the template; its body contains the instructions, and its other fields are front matter, as the [templates](../../crates/server/src/agents.rs) module describes.
Instructions are long prose that the user edits as text, so each has its own file rather than being stored as a string in the configuration.
The file can be read, diffed, and previewed as Markdown.
Keeping the other fields in the same file keeps everything about an agent in one place, and adding or removing an agent means adding or removing a file.
The configuration file keeps the providers and default model, which templates refer to but do not define.

Tables under `agents` in the configuration file were rejected because instructions in a TOML string are awkward to write, and because pointing each table at a separate instructions file would split one agent across two files.

The front matter is YAML between `---` lines, as most Markdown tools expect.
It is parsed with `serde-saphyr`, since `serde_yaml` is no longer maintained and its forks either carry advisories or are barely maintained themselves.

A file whose front matter or model is invalid is skipped with a warning rather than stopping the server, so one bad template does not bring down every session.
The `default` template is a file like any other.
When there is no such file, the server supplies one with no instructions and the default model, so running without templates, or without a configuration at all, works as it did before templates.

## Templates are read live

A session's agents refer to their templates by name, and each reply reads its template's file when the reply starts.
Editing a template changes how every session's instances behave starting with their next reply; this is how editing an agent's instructions takes effect.

Copying the template into the session when the instance is created was rejected.
It would make a session reproducible, but it would leave the user unable to fix an agent's instructions everywhere at once, and the reply's metadata is the better place to record what produced it.
Consequently, a reply records the template it was generated from, alongside the provider and model.

A session cannot reply if an agent names a missing template or if its file fails validation.
Until failures are shown to clients, as [sessions](sessions.md#still-to-do) plans, the server logs the failure and leaves the session idle, and tries again when the catalogue changes.

## The system prompt

Providers are given the replying agent's system prompt before the conversation.
It begins with the server's own preamble, which names the agent, explains what the `<message>` tags mean, and states how much to trust each kind of author, as [participants](participants.md#trust) sets out.
The template's instructions follow.
The preamble turns the tags from labels into something a model can rely on, so every agent receives it.
It lives in the server's code rather than being repeated in every template.
Like the rest of a request, the system prompt is generated identically each time for the same agent and template, so the provider's cache holds across replies.

A system prompt is the first message in every API the project targets, and all of llama.cpp's chat templates accept one there, so there is no fallback for providers without one.

## Templates reach clients

Clients need the templates to offer them when a session is created, and to show an agent's display name.
Like everything else clients see, they receive them through a document: a catalogue that the server generates from the templates.
It contains everything except the instructions, which clients do not need and which can be long.
Later, it can also carry the models each provider offers, which [sessions](sessions.md#still-to-do) wants clients to see.

The server rewrites the catalogue at startup and when the agents directory changes, so it lists the templates replies will use.
It detects changes by checking the directory every few seconds rather than watching it with inotify: the directory holds a handful of files, a reply reads its template afresh anyway, and polling needs no dependency and behaves the same everywhere the server runs.

## A session's agents

A session lists its agents in its document, with each ID and the template it was created from.
A session with no list has only `default`, so sessions from before the list need no migration.
A client that creates a session with only the `default` agent writes no list.
The user chooses the list, so clients write it in the change immediately after the document's first change.
The first change must be identical on every replica.

Adding an agent to a running session will add it to the list.
An instance is never renamed or removed while messages carry its ID; removing one will mark it as gone so clients can still label its messages.

## Still to do

- Several agents in a session.
  Until then, a session that lists more than one is answered by only the first agent.
  It needs the reply rule [participants](participants.md#still-to-do) plans: an agent replies only to the user's messages and to messages addressed to it, and the server stops agents answering each other after a few exchanges without the user.
  With one agent, that rule produces the same replies as now.
  Each instance replies independently, so the server will run one task per instance rather than per session, with each task examining the document from its own agent's point of view as the single task does now.
  Clients will choose several agents for a session, add them later, and address a message to one by setting its recipient.
- Whether a template can inherit from another, such as a reviewer that is the default with extra instructions.
  This is deferred until enough templates exist that they repeat each other.
- Whether the instructions should be able to refer to the session, such as its ID or the other agents in it, through placeholders that the server fills in.
  The preamble could instead list a session's agents, which keeps templates plain text.
- Whether the server should reload the rest of its configuration without restarting too, as it does with templates, so that adding a provider does not stop running replies.
