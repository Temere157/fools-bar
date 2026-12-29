# Goals

fools-bar is a harness for running agents, designed for one user to run many sessions simultaneously.
Agents come in various types with different capabilities; coding is only one of them.

## Scope

- One user.
  There are no user accounts, no sharing between people, and no multi-tenancy.
- Access control is handled outside the project.
  The server listens only on the sockets that systemd provides and does not authenticate clients.
  Connections from elsewhere pass through a proxy that does.
- Sessions are independent: each has its own conversation and work and runs without affecting the others.
  Agents can be given tools that allow sessions to communicate, as described in [messaging](messaging.md), so nothing should rely on one session never learning of another.
- A personal project: it is likely to be published as open source, but it is not open to contributions.
  The documentation is written for working on the project, not for selling it.

## Building blocks

Infrastructure, such as the async runtime, terminal UI, serialization, storage, and transport, uses established crates from the Rust ecosystem rather than custom code.

The agent and model components, such as the agent loop, tool calling, and model provider clients, are local crates.
These are the focus of the project, so they are designed around its needs rather than around a library's.

## Model providers

The first provider runs a model locally with llama.cpp and is accessed through the chat completions API defined by OpenAI and copied by `llama-server`.
llama.cpp comes first because it runs on the user's own machine and can continue a conversation that ends with the assistant's message.
This allows a cut-off reply to continue in place.
Other servers that copy the API also work; if they do not continue these conversations, cut-off replies are started over.

The server can be configured with any number of named providers, each offering several models.
A provider whose API lists its models, as `llama-server` does, offers the models it lists, so models added there appear without any configuration changes.
The configuration can still narrow the list to the desired models.
A provider that cannot list its models offers those specified in the configuration.
One provider's model is the default, which an agent uses to reply unless its [template](agents.md) selects another model.

A provider's API key is read from a file, normally a systemd credential named for the provider and loaded by the unit with `LoadCredential=`.
It therefore never appears in the configuration file, the unit's environment, or its command line, and the system instance's dynamic user can read it without owning it.
