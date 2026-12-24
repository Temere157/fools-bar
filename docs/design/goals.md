# Goals

fools-bar is a harness for running agents, made for one user running many sessions at once.
Agents come in various kinds with different capabilities, coding being only one of them.

## Scope

- One user.
  There are no accounts, no sharing between people and no multi-tenancy.
- Access control is handled outside the project.
  The server listens only on the sockets systemd hands it and doesn't authenticate clients; reaching it from elsewhere goes through a proxy that does.
- Sessions are independent: each has its own conversation and work, and runs unaffected by the others.
  Tools for sessions to communicate are likely to come later, so nothing should rely on a session never learning of another, but none exist yet.
- A personal project: likely published as open source, but not open to contributions.
  Its documentation is written for working on it, not for selling it.

## Building blocks

Infrastructure, such as the async runtime, terminal UI, serialization, storage and transport, uses established crates from the Rust ecosystem rather than code of its own.

The agent and model parts, such as the agent loop, tool calling and the clients for model providers, are local crates.
They are what the project is about, so they are shaped by its needs rather than by a library's.

## Model providers

The first provider is a model run locally with llama.cpp, reached through the chat completions API that OpenAI defined and `llama-server` copies.
llama.cpp comes first because it runs on the user's own machine, and it continues a conversation that ends with the assistant's message, which lets a cut-off reply carry on in place.
Other servers that copy the API work too, starting cut-off replies over if they don't continue them.

The server is configured with any number of named providers, each offering several models.
A provider whose API lists its models, as `llama-server` does, offers what it lists, so models added there show up without editing the configuration, which can still narrow the list to the ones wanted; one that can't list them offers those the configuration lists.
One provider's model is the default, which an agent replies with unless its [template](agents.md) chooses another.

A provider's API key is read from a file, normally a systemd credential named for the provider that the unit loads with `LoadCredential=`, so it is never in the configuration file, the unit's environment or its command line, and the system instance's dynamic user can read it without owning it.

## Open questions

These are left until code needs them; [sessions](sessions.md) settles how clients reach the server and how sessions are kept.

- Where an agent does its work, and how its tools are isolated.
