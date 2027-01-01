# Design docs

Design docs record decisions that the code cannot explain on its own: choices made outside the code, the reasons for them, and plans that have not yet been implemented.
Each is a living document, kept up to date as the project changes rather than treated as a record of past ideas; the history is in git.

<!-- lynk filesystem.map-entry docs/design/ -->
- `README.md`: this guide to writing and keeping them.
- `agents.md`: how agents are defined as templates and how sessions acquire them.
- `commands.md`: how the user drives a session by typing commands and how clients explain them while they are typed.
- `fetching.md`: how agents read pages from the web into their context and download files into their sandboxes, through a cache every session shares.
- `goals.md`: what the project is for, its scope, and the questions still open.
- `grants.md`: how the user decides what agents may do beyond their sandboxes, such as which hosts they may fetch from, without being asked about every call.
- `mcp.md`: how agents use tools from MCP servers, and how the user signs in to them.
- `messaging.md`: how agents in different sessions read each other's conversations, send each other messages, and start new sessions.
- `participants.md`: who writes a session's messages and how each writer reaches the model.
- `reactions.md`: how the user and agents put emoji on messages, and how agents are told of them without disturbing what their provider has cached.
- `reminders.md`: how agents set reminders for a time or a while from now, and how the server delivers them once due.
- `repositories.md`: how repositories are added to a session and cloned into its sandbox, how agents' commits are exported, and how a repository's devshell is activated.
- `sandboxes.md`: where agents do their work and how it is kept separate from the rest of the machine.
- `sessions.md`: how clients see and drive sessions and how the server keeps and runs them.
- `testing.md`: how the project is tested, given that agents do most of the work on it.
- `tools.md`: how tools are defined and provided to agents, how clients display their calls, and how calls are recovered after a crash.
<!-- /lynk -->

## What goes in one

A design doc covers what a reader cannot recover by reading the code:

- Decisions made for reasons outside the code: requirements; constraints from the people or systems it serves; choices of a dependency, service, or protocol; and rejected alternatives, with the reasons, where someone is likely to propose them again.
- Plans: what should be built, the intended order of implementation, and the questions still open.
- Rules that span many parts of the code and therefore belong to none of them.

It leaves out anything already explained by the code and its comments.
How something works is documented alongside it, in rustdoc and comments, where it changes with the code.

## Keeping them current

When a change alters a decision or carries out part of a plan, the doc is updated in the same commit:

- When a decision changes, rewrite it to describe what holds now.
  The old decision remains only as a rejected alternative, and only while its rationale is still useful.
- As a plan is implemented, it shrinks: completed work moves into the code's own documentation, and the doc retains only the reasons behind the plan and what remains.
  A doc left with nothing the code does not say is deleted.
- Nothing is marked with a status or date; what the doc says describes the current state, and git records when it changed.

## Staying clear of the implementation

A design doc describes ideas and reasons, not code, so it remains accurate when the code is refactored.
It names types, functions, files, or modules only when the decision concerns them, and links to them as described in [Documentation](../../CONTRIBUTING.md#documentation).
This ensures that a rename fails the lint rather than leaving the doc incorrect.
Any detail that would need to change whenever the code changes belongs in the code.

## Writing one

A doc covers a topic, an area of the project, or a concern that spans several areas, rather than a single decision.
A new decision goes into the doc for the topic to which it belongs.
It is named for that topic, and the lint keeps the list above complete.

Write one when a decision is made that the code will not explain, ideally before building on it so the plan can be reviewed first.
There is no fixed template: start with the problem and its constraints, then state what was decided and why, then describe what remains to be done, and omit any part that has nothing to say.
