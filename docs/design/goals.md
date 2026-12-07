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

## Open questions

These are left until code needs them; [sessions](sessions.md) settles how clients reach the server and how sessions are kept.

- Where an agent does its work, and how its tools are isolated.
- Which model providers come first, and where their credentials come from.
