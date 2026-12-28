# Design docs

Design docs record the decisions the code can't explain itself: what was chosen outside the code and why, and what is planned but not built yet.
Each is a living document, kept true as the project changes rather than kept as a record of what was once thought; the history is in git.

<!-- lynk filesystem.map-entry docs/design/ -->
- `README.md`: this guide to writing and keeping them.
- `agents.md`: how agents are defined as templates, and how sessions come to have them.
- `commands.md`: how the user drives a session by typing commands, and how clients explain them while they are typed.
- `goals.md`: what the project is for, its scope and the questions still open.
- `messaging.md`: how agents in different sessions read each other's conversations, send each other messages and start new sessions.
- `participants.md`: who writes a session's messages, and how each reaches the model.
- `repositories.md`: how repositories are added to a session and cloned into its sandbox, how agents' commits get out, and how a repository's devshell is activated.
- `sandboxes.md`: where agents do their work, and how it's kept apart from the rest of the machine.
- `sessions.md`: how clients see and drive sessions, and how the server keeps and runs them.
- `testing.md`: how the project is tested, given agents do most of the work on it.
- `tools.md`: how tools are defined and given to agents, how clients show their calls, and how calls are recovered after a crash.
<!-- /lynk -->

## What goes in one

A design doc is for what a reader of the code can't recover from it:

- Decisions made for reasons outside the code: requirements, constraints from the people or systems it serves, the choice of a dependency, service or protocol, and the alternatives turned down with why, where someone is likely to suggest them again.
- Plans: what is meant to be built, the order it's meant to come in and the questions still open.
- Rules that span many parts of the code and so belong to none of them.

It leaves out what the code and its comments already say.
How something works is documented next to it, in rustdoc and comments, where it changes with the code.

## Keeping them current

A change that alters a decision or carries out part of a plan updates the doc in the same commit:

- A decision that changes is rewritten to say what holds now.
  The old one stays only as a rejected alternative, and only while its reason is still useful.
- A plan shrinks as it's built: what is implemented moves into the code's own documentation, and the doc keeps just the reasons behind it and what remains.
  A doc left with nothing the code doesn't say is deleted.
- Nothing is marked with a status or a date; what the doc says is the current state, and git says when it changed.

## Staying clear of the implementation

A design doc describes ideas and reasons, not code, so it stays true while the code is refactored.
It names types, functions, files or modules only where the decision is about them, and then with a link as [Documentation](../../CONTRIBUTING.md#documentation) describes, so a rename fails the lint instead of leaving the doc wrong.
A detail that would have to change every time the code does belongs in the code.

## Writing one

A doc covers a topic, an area of the project or a concern that crosses several, not a single decision; a new decision goes into the doc whose topic it belongs to.
It's named for that topic, and the list above is kept complete by the lint.

Write one when a decision is made that the code won't explain, ideally before building on it, so the plan can be reviewed first.
There's no fixed template: start with the problem and the constraints on it, then what was decided and why, then what is still to do, and drop any part that has nothing to say.
