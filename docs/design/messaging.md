# Messaging

How agents in different sessions find each other, read each other's conversations, send each other messages and start new sessions.

The [goals](goals.md) keep sessions independent, each with its own conversation and work, but expect tools for them to communicate.
An agent may want to hand part of its work to a session of its own, ask an agent elsewhere a question, or look at what another session has already found.
[Participants](participants.md) already gives everything a session needs to receive such a message: an agent in another session is named by its session's id and its own, as `4Ndq…:reviewer`, a message can be addressed to one participant, and an agent replies whenever someone else has written since its last reply.
What's left is the [tools](tools.md) that send them, and the rules that keep sessions from talking to each other forever.

## The tools

They're built into the server, since they write to other sessions' documents, and a template gives them to its agent by name like any other tool.
None of them runs anything in a sandbox.

- `list_sessions` lists each session's agents as well as its id, title and status, so an agent can address one of them when it needs to.
- `read_session` reads another session's conversation, a page at a time from its most recent message back, as far as a message id given to read before.
  It's handed to the model with the same `<message>` tags its own conversation is, so it reads the same way.
  It leaves out what the session's agents themselves aren't handed of each other's work, reasoning, tool calls and their results, and messages addressed to one participant, and so replies left with no text, such as one that only called tools.
  It's idempotent, since reading changes nothing.
- `send_message` posts a message into another session, from the calling agent.
  It's addressed to the session as a whole, with no recipient, and can be addressed to one of the session's agents instead.
  It refuses a session that doesn't exist, an agent the session doesn't have, and the caller's own session, where a message is just a reply.
- `create_session` starts a session with a title, a first message from the calling agent, and optionally its agents and repositories, and returns its id.
  The repositories can be given by URL, and as all of the calling session's too, as [repositories](repositories.md#passing-them-on) describes.
  The new session gets its own sandbox, created on its first command as every session's is.

Reading a session's files was left out: the [sandboxes](sandboxes.md) keep sessions' work apart, and getting work from one session to another is better done through its commits, as [below](#still-to-do).

## Answers come back as messages

A message goes one way.
One arriving from another session is a message by another author, so it wakes the agents it's for through the rule participants sets out.

Most messages will be sent to a session rather than to one of its agents: the sender usually knows which session has the work it wants, not how that session's agents divide it.
So a message sent to a session is for everyone in it, as any message without a recipient is, and which of its agents answers is left to the session.
Until a session can have several agents, as [agents](agents.md#still-to-do) plans, that is its only agent.
When it can, a message for the whole session will follow the same rule for replying as a message from the user does, whatever that comes to be, so sending to a session keeps working without the sender learning who is in it.
Addressing one agent is for when the sender does know, such as answering the agent that asked.
If that agent wants the sender to see its answer, it sends a message back, which wakes the sender in turn.
Its reply in its own session stays there, which a model is unlikely to expect, so it's reminded wherever it would act on such a message: the preamble of an agent with `send_message` says so, the tool's description says how to answer, and every message from another session is handed over followed by a notice from the server naming the session and agent to answer with the tool.
The notice is rendered when the conversation is handed over, not stored, as the tags are, so it's the same on every request and changes everywhere at once if its wording does.

That keeps every exchange in the documents: no tool waits on another session, so two sessions waiting on each other can't deadlock, and a crash is recovered from the documents as [sessions](sessions.md#running-sessions) recovers everything else.

The alternatives were turned down:

- Forwarding the target's next reply to the sender automatically.
  The reply that follows a message from another session may answer the user too, or be the first of a run of tool calls, and nothing in it says which part is meant for whom.
- A tool that sends a message and waits for the answer as its result.
  A call still running holds its agent, so an agent asked something in turn by the one it's waiting on couldn't answer, and the server would need timeouts and a way to find cycles; a crash would leave a call that can't safely be run again.
  It's worth building on top of messages later if agents struggle to pick up an answer that arrives as a new message.

## Sending at most once

A call cut off by a crash is run again only if its tool is idempotent, as [recovering](tools.md#recovering-from-a-crash) describes, and posting a message twice, or creating two sessions, isn't.
So what these tools write is named from the call: a message's id, and a new session's id, are derived from the calling session's id and the call's.
Running a call again finds what it wrote already there and returns it, which makes `send_message` and `create_session` idempotent too.

A session created this way gets an id that isn't random, unlike one a client creates, but it's as unique, since no two calls share a session and a call's id.

## Links between sessions

A session created by an agent records which session and agent created it, so clients can link the two both ways and show which sessions came from which.
Being created by another is only the first relation between sessions worth showing; later ones might be a session forked from another, one waiting on another's work, or two that have messaged each other.
So it's stored as the first kind of a general link, rather than a field of its own, and a new kind is a new value rather than a change to the schema.

A link is recorded on the session it starts from, in its entry in the index, since that's where clients show sessions and what they need to draw a tree without opening every document.
Each link names its kind, the session it points to, and optionally an agent in either, such as the one that did the creating.
A session's links are kept as a map keyed by kind and the other session, so writing the same link twice, as a call run again after a crash would, leaves one, and links written by different replicas merge without conflict.
The map is made with the entry when the session is listed, so two replicas adding links to it later add them to the same map rather than each making one of their own, which would leave just one of them.
A link is stored one way only, and clients find the other direction by looking through the index, so the two ends can never disagree.
Fields a kind needs beyond these are added to its links as optional, as the document's own are.

The first kind is `created-by`, from the new session to its creator, written by `create_session` in the same change that lists the session.
A client that doesn't know a kind shows it generically, with the kind's name and a link to the other session, as tools without a renderer are shown, so a newer server's links still show in an older client.

The new session's first message is by the creating agent, as `4Ndq…:lead`, and is for the whole session, so the new session's agent knows who to answer.

## Which sessions can be reached

An agent with these tools can reach any session on the server.
The user chooses which templates get them, and a message from another agent is a peer's, as [trust](participants.md#trust) sets out, so it can't grant anything the user hasn't.
Limiting an agent to the sessions it created, or that have messaged it, may come later if agents turn out to reach sessions they shouldn't.

## Stopping loops

Two sessions' agents could message each other forever, each answer waking the other.
So a session stops replying to messages from other sessions after ten in a row with nothing from the user in between.
The server then posts a notice saying so, once, and the session stays held, answering neither the notice nor more messages from other sessions, until the user's next message starts the count again.

The user [stopping](sessions.md#stopping) a session holds it the same way, until their next message.

A session an agent created has never had a message from the user, so its creating message counts towards the ten like any other.
This is the same budget participants plans for several agents in one session, applied to messages that come from elsewhere, and it's likely the two will be one rule.

## Showing it

Clients label a message from another session by its agent and that session's title, and the web UI links the label to the session.
The renderers for these tools name the session they reached, or made, by its title and the start of its id, and the web UI links the title to the session; the terminal client will link them and its labels too, where a terminal supports links, as [tools](tools.md#still-to-do) plans.
The sessions list shows the sessions an agent created under the session that created them, and a session's other links beside it, including a creator that isn't listed, with the kinds it doesn't know shown generically.
A session's own view starts with all its links, both ways.

## Still to do

- Links to sessions in the terminal client, as [above](#showing-it).

These are left until the tools work, and agents have used them a while:

- A tool that asks and waits for the answer, as [above](#answers-come-back-as-messages), if agents need one.
- Limiting which sessions an agent can reach.
- Getting another session's commits into an agent's sandbox, through the patch each session's branches are served as in [repositories](repositories.md), so a session can build on work done in one it created.
- Telling a session when one it created goes idle, so it learns a task is done even when the agent there forgot to say.
- More kinds of [link](#links-between-sessions), each added with the feature that makes it, such as forking a session.
