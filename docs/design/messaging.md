# Messaging

How agents in different sessions find one another, read each other's conversations, exchange messages, and start new sessions.

The [goals](goals.md) keep sessions independent, each with its own conversation and work, but expect tools to let them communicate.
An agent may want to hand part of its work off to a separate session, ask an agent elsewhere a question, or look at what another session has already found.
[Participants](participants.md) already provides everything a session needs to receive such a message.
An agent in another session is identified by its session's ID and its own, as `4Ndq…:reviewer`; a message can be addressed to one participant; and an agent replies whenever someone else has written since its last reply.
What remains are the [tools](tools.md) that send messages and the rules that prevent sessions from talking to each other forever.

## The tools

They are built into the server because they write to other sessions' documents, and a template gives the agent access to them by name, just like any other tool.
None of them runs anything in a sandbox.

- `list_sessions` lists each session's ID, title, and status as well as its agents, so an agent can address one of them when needed.
- `read_session` reads another session's conversation a page at a time, working back from its most recent message, or from before a given message ID.
  The result is passed to the model using the same `<message>` tags as its own conversation, so it reads in the same way.
  It leaves out what the session's agents themselves are not given: each other's work and reasoning, tool calls and their results, messages addressed to one participant, and replies left with no text, such as one that only called tools.
  It is idempotent because reading changes nothing.
- `send_message` posts a message into another session from the calling agent.
  It can be addressed to the session as a whole, with no recipient, or to one of the session's agents.
  It rejects a session that does not exist, an agent the session does not have, and the caller's own session, where a message is simply a reply.
- `create_session` starts a session with a title, a first message from the calling agent, and optionally its agents and repositories, then returns its ID.
  The repositories can be given by URL, or as all of the calling session's repositories, as [repositories](repositories.md#passing-them-on) describes.
  The new session gets its own sandbox, which is created on its first command, as every session's sandbox is.

Reading a session's files was left out because the [sandboxes](sandboxes.md) keep sessions' work separate.
Getting work from one session to another is better done through its commits, as [exports](repositories.md#exports) describes.

## Answers come back as messages

A message goes in one direction only.
A message arriving from another session is written by another author, so it wakes the agents it is intended for according to the rule participants sets out.

Most messages will be sent to a session rather than to one of its agents, because the sender usually knows which session has the work it wants, not how that session's agents divide that work.
A message sent to a session is therefore for everyone in it, just like any message without a recipient, and which of its agents answers is left to the session.
Until a session can have several agents, as [agents](agents.md#still-to-do) plans, that is its only agent.
When sessions can have several agents, a message for the whole session will follow the same reply rule as a message from the user, whatever that rule turns out to be.
Sending to a session will therefore keep working without the sender needing to know who is in it.
Addressing one agent is for when the sender does know, such as when answering the agent that asked.
If that agent wants the sender to see its answer, it sends a message back, which wakes the sender in turn.
Its reply in its own session stays there, something a model is unlikely to expect, so the agent is reminded wherever it would act on such a message: the preamble of an agent with `send_message` says so, the tool's description explains how to answer, and every message from another session is handed over followed by a server notice naming the session and agent to answer with the tool.
An agent that has sent a message may also not expect the answer to wake it, and wait for it instead, such as by sleeping in `shell`, which holds a [slot](sessions.md#sharing-a-providers-slots) the answer may need.
So the same preamble and the descriptions of `send_message` and `create_session` tell it that the answer starts a new reply, and to end its reply rather than wait once it has nothing else to do.
The notice is rendered when the conversation is handed over, not stored, just as the tags are not, so it is the same on every request and changes everywhere at once if its wording changes.

This keeps every exchange in the documents.
No tool waits on another session, so two sessions waiting on each other cannot deadlock, and a crash is recovered from the documents, just as [sessions](sessions.md#running-sessions) recovers everything else.

The following alternatives were rejected:

- Forwarding the target's next reply to the sender automatically.
  The reply that follows a message from another session may also answer the user, or it may be the first in a run of tool calls, and nothing in it indicates which part is intended for whom.
- A tool that sends a message and waits for the answer as its result.
  A call still running holds its agent, so an agent asked something in turn by the agent it is waiting on could not answer.
  The server would also need timeouts and a way to find cycles, and a crash would leave a call that could not safely be run again.
  It may be worth building this on top of messages later if agents struggle to pick up an answer that arrives as a new message.

## Sending at most once

A call interrupted by a crash is run again only if its tool is idempotent, as [recovering](tools.md#recovering-from-a-crash) describes; posting a message twice, or creating two sessions, is not.
These tools therefore name what they write after the call: a message's ID and a new session's ID are derived from the calling session's ID and the call's ID.
Running the call again finds what it already wrote and returns it, which also makes `send_message` and `create_session` idempotent.

A session created this way receives a non-random ID, unlike one created by a client, but it is just as unique, since no two calls share both a session ID and a call ID.

## Links between sessions

A session created by an agent records which session and agent created it, so clients can link the two in both directions and show where each session came from.
Creation by another is only the first relation between sessions worth showing; later relations could include a session forked from another, one waiting on another's work, or two sessions that have messaged each other.
It is therefore stored as the first kind of a general link, rather than as a field of its own, and a new kind is a new value rather than a change to the schema.

A link is recorded on the session it starts from, in its entry in the index, because that is where clients show sessions and where they can get what they need to draw a tree without opening every document.
Each link names its kind, the session it points to, and optionally an agent in either session, such as the one that created it.
A session's links are kept in a map keyed by kind and the other session.
Writing the same link twice, as a call run again after a crash would, therefore leaves one entry, and links written by different replicas merge without conflict.
The map is created with the entry when the session is listed, so when two replicas later add links, they add them to the same map rather than each creating its own, which would leave only one of them.
A link is stored in only one direction, and clients find the other direction by looking through the index, so the two ends can never disagree.
Fields that a kind needs beyond these are added to its links as optional fields, just as with the document's own fields.

The first kind is `created-by`, running from the new session to its creator, and is written by `create_session` in the same change that lists the session.
A client that does not know a kind displays it generically, with the kind's name and a link to the other session, just as it displays tools without a renderer, so links from a newer server still appear in an older client.

The new session's first message is written by the creating agent, as `4Ndq…:lead`, and is addressed to the whole session, so the new session's agent knows who to answer.

## Which sessions can be reached

An agent with these tools can reach any session on the server.
The user chooses which templates include them, and a message from another agent is a peer's, as [trust](participants.md#trust) sets out, so it cannot grant anything the user has not.
Limiting an agent to the sessions it created or that have messaged it may come later if agents turn out to reach sessions they should not.

A session the user has [archived](sessions.md#archiving) still takes messages, so they're there if it's brought back, but the tool's result tells the sender it won't answer until then.
One the user has [deleted](sessions.md#deleting) can't be reached at all, and a `create_session` call run again after a crash refuses to bring back a session it made that has since been deleted.

## Stopping loops

The agents of two sessions could message each other forever, with each answer waking the other.
A session therefore stops replying to messages from other sessions after ten in a row with no user message in between.
The server then posts a notice saying so, once, and the session remains held, answering neither the notice nor any further messages from other sessions, until the user's next message resets the count.

When the user [stops](sessions.md#stopping) a session, it is held in the same way until their next message.
Asking the session to [continue](sessions.md#continuing) counts as a message from the user, so it ends either hold and resets the count.

A session created by an agent has never had a message from the user, so its creating message counts toward the ten just like any other.
This is the same budget participants plans for several agents in one session, applied to messages that come from elsewhere, and it is likely that the two will become one rule.

## Showing it

Clients label a message from another session with its agent and that session's title, and the web UI links the label to the session.
The renderers for these tools name the session they reached or created by its title and the beginning of its ID, and the web UI links the title to the session.
The terminal client will also link them and its labels where a terminal supports links, as [tools](tools.md#still-to-do) plans.
The sessions list shows the sessions an agent created under the session that created them, and a session's other links beside it, including a creator that is not listed, with unknown kinds shown generically.
A session's own view begins with all its links, in both directions.

## Still to do

- Links to sessions in the terminal client, as [above](#showing-it).

These are left until the tools work and agents have used them for a while:

- A tool that asks a question and waits for the answer, as [above](#answers-come-back-as-messages), if agents need one.
- Limiting which sessions an agent can reach.
- `create_session` taking [exports](repositories.md#exports) to bring into the new session, so a session handed a task starts from the work of the one that created it.
- Telling a session when one it created goes idle, so it learns that a task is done even when the agent there forgot to say so.
- More kinds of [link](#links-between-sessions), each added alongside the feature that requires it, such as forking a session.
