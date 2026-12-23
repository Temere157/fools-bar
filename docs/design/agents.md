# Agents

How agents are defined, how a session comes to have them, and the order they're meant to be built in.

[Participants](participants.md#agents-and-their-ids) settled what an agent is to a session: a template defined beside the configuration, instantiated under an id unique within the session, with the fixed `default` agent standing in until templates exist.
This doc plans the templates themselves and the steps from one fixed agent to sessions that choose several.

## Templates

A template is a named definition of an agent: the model it replies with, its instructions, and later its tools.
The name is what an instance takes as its id, so it follows the same rule: it reads as a name, and is shown to models and used to address agents.

A template holds:

- Its model, a provider and one of that provider's models, checked against the configuration's providers; without one it uses the configuration's default model.
- Its instructions, the text of its system prompt.
- A short description, for clients to show when choosing agents.
- A display name, optional, which clients show in place of the id.
- Later, its tools, once the [goals](goals.md#open-questions) settle where an agent does its work.

### Where templates are defined

Each template is a Markdown file of its own, in an `agents` directory beside the configuration file, named for the template.
The file's body is the template's instructions, and its other fields are front matter, in YAML between `---` lines as most Markdown tools expect:

```markdown
---
description: Reviews changes for bugs.
model:
  provider: llama
  model: qwen3-coder
---

You review changes for bugs.
...
```

Instructions are long prose the user edits as text, so they get a file of their own rather than a string in the configuration, and the file can be read, diffed and previewed as Markdown.
Keeping the other fields in the same file keeps everything about an agent in one place, and adding or removing an agent is adding or removing a file.
A file whose front matter or model doesn't check out is skipped with a warning rather than stopping the server, so one bad template doesn't take every session down.

Tables under `agents` in the configuration file were turned down: instructions in a TOML string are awkward to write, and pointing each table at a separate instructions file splits one agent across two files.

The configuration file keeps the providers and the default model, which templates refer to but don't define.

### The default template

The `default` agent becomes a template like any other, defined by `agents/default.md`.
Without that file the server supplies one with no instructions and the default model, so running without any templates, or without a configuration at all, works as it does now.

### Templates are read live

A session's agents refer to their templates by name, and each reply reads its template's file when the reply starts.
Editing a template changes how every session's instances of it behave from their next reply, which is what editing an agent's instructions is for.

Copying the template into the session when the instance is created was turned down.
It would make a session reproducible, but leaves the user no way to fix an agent's instructions everywhere at once, and the reply's metadata is the better place to record what produced it.
So a reply records the template it was generated from, beside the provider and model it already records.

A session whose instance names a template that no longer exists, or whose file no longer checks out, can't reply for that agent.
Until clients are shown failures, as [sessions](sessions.md#still-to-do) plans, the server logs it and leaves the session idle.

## The system prompt

Providers are handed the replying agent's system prompt alongside the conversation, which is the first change providers need.
It is built by the server from two parts, in this order:

- The server's own preamble, saying how messages are presented: what the `<message>` tags mean, and how much to trust each kind of author, as [participants](participants.md#trust) sets out.
  It is the same for every agent, so it lives in the server's code rather than in each template.
- The template's instructions.

The preamble is what turns the tags from labels into something a model can rely on, so every agent gets it, the `default` with no instructions included.
Like the rest of a request, the system prompt renders the same way every time for the same template, so the provider's cache holds across replies.

A system prompt is the first message in every API the project targets, and llama.cpp's templates all accept one there, so no fallback for providers without one is planned.

## Templates reach clients

Clients need the templates to offer them when a session is created, and to show an agent's display name.
As with everything else clients see, they get them through a document: a catalogue the server writes from the templates, listing each template's name, display name, description and model, and later the models each provider offers, which [sessions](sessions.md#still-to-do) wants clients to see too.
Instructions stay out of it, since clients don't need them and they can be long.

The server rewrites the catalogue when it starts and whenever the directory of templates changes, so it always reflects the templates replies will use.
Clients only read it.

## A session's agents

A session lists its agents in its document, each id with the template it was made from, as [participants](participants.md#agents-and-their-ids) describes.
A session with no list has just `default`, so existing sessions need no migration.

The list is chosen by the user, so clients write it, in the change after the document's first one.
A client that creates a session with only the `default` agent writes no list.
Adding an agent to a running session appends to the list, and an instance is never renamed or removed while messages carry its id; removing one marks it as gone, so clients still label its messages.

## Several agents

A session with more than one agent needs the reply rule [participants](participants.md#still-to-do) plans: an agent replies only to the user's messages and to messages addressed to it, and the server stops agents answering each other after a few exchanges without the user.
With one agent that rule gives the same replies as now.

Each instance replies independently, so the server runs one task per instance rather than per session, each looking at the document from its own agent's point of view as the single task does now.
Two agents may reply at once; their replies interleave in the document by when each started.

The user addresses a message to an agent by choosing it in the client, which sets the message's recipient.
How clients present that, such as by mentioning the agent at the start of the message, is left to them.

## Order

Each step is usable on its own, and none needs a schema version change:

1. Templates read from their files, and the system prompt, with its preamble, reaching providers.
   Sessions still have only `default`, but its model and instructions can be set in its file, and each reply records its template.
2. The catalogue document, and clients showing an agent's display name.
3. A session's list of agents, with clients choosing one template when creating a session in place of `default`.
4. The new reply rule, a task per instance, and clients choosing several agents and addressing messages to one.
5. Tools in templates, once where an agent does its work is settled.

## Open questions

- Whether a template can inherit from another, such as a reviewer that is the default with extra instructions.
  Left until there are enough templates to repeat themselves.
- Whether the instructions should be able to refer to the session, such as its id or the other agents in it, through placeholders the server fills in.
  The preamble could list a session's agents instead, which keeps templates plain text.
- Whether the server should reload the rest of its configuration without restarting too, as templates already are, so adding a provider doesn't stop running replies.
