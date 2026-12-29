# Participants

How a session tells apart who wrote each of its messages, and how that reaches the model.

A session isn't just the user and one model: the server posts notices of its own, agents in other sessions will send messages in, and later a session will have several agents.
A chat API's role can't say which of these wrote a message, and what a message is to the model depends on which agent is reading it, so each message records who wrote it, separately from how it's handed to a model.

## Authors

Every message records its author, one of three kinds:

- The user, the one person the server serves, as the [goals](goals.md) scope it.
  There is only ever one, so it has no name; which client or device a message came from stays in its metadata.
- An agent, named by its id within the session.
  An agent is what replies in a session: a model with its own instructions and its tools.
  One that lives in another session is named by that session's id and its own together, so its messages can be traced back to it.
- The system, the server itself, for notices it posts into a session rather than replies to it.
  It names the part of the server that wrote it, so different kinds of notice can be told apart without parsing their text.

The author is a field of its own, not part of the metadata.
Metadata is what's known about where a message came from, and nothing reads it but people; the author decides how the message is handed to a model and whether it needs a reply.

## Agents and their ids

Agents are defined as templates, each a model, instructions and later tools under a name, in files beside the configuration, as [agents](agents.md#where-templates-are-defined) describes.
A session holds instances of them, and an agent's id need only be unique within its session.
An instance usually takes its template's name as its id, since a session usually has one of each; a second instance of the same template gets a suffix, such as `reviewer-2`.
The id is kept separate from the template it came from, which the session's list of agents records, so a message keeps its author when the template changes or is removed.

Outside its session an agent is named by a composite id, the session's id and the agent's joined by a colon, such as `4Ndq…:reviewer`.
That is how messages between sessions name their author, and how tools that let sessions talk will name who to send to.

Ids unique across the server were turned down, since they'd make every session's agents depend on every other's.
Random ids were turned down too: an id is shown to models in tags and used to address agents, so it should read as a name.

## The default agent

A session that hasn't chosen its agents has one, with the id `default`, an instance of the template of the same name, so sessions from before agents could be chosen read as having it.
The list of a session's agents isn't written into a new document's first change, since that change has to be the same byte for byte from every replica, and a list chosen when the session is created wouldn't be.

Each reply records its agent as its author, rather than taking it from the session's list, so a reply keeps its author when the session's agents change later.

Choosing the model belongs to the agent, with the session choosing agents, rather than to the session.
An agent's model is part of how it behaves, alongside its instructions and tools, and a session with two agents may want two models.

## Handing messages to a model

What a model is handed is the conversation from the point of view of the agent replying.
Its own messages are the assistant's, and every other message is the user's, whoever wrote it; chat APIs have no other place to put them.

The system role was turned down for the server's notices.
Most chat templates `llama-server` uses only allow a system message at the start of the conversation, some refuse a request with one anywhere else, and Anthropic's API has no system messages in the conversation at all.
The system prompt is kept for the agent's own instructions.
The chat completions API's `name` field was turned down too: llama.cpp's templates mostly drop it, and other APIs don't have it.

So who wrote a message goes in its text.
Every message the agent didn't write is wrapped in a tag saying who did, the user's included:

```text
<message from="user" time="2026-12-28T05:44:58Z">
Can you check the tests?
</message>

<message from="agent" name="4Ndq…:reviewer" time="2026-12-28T06:12:03Z">
The tests pass on my side.
</message>

<message from="system" source="scheduler" time="2026-12-28T09:00:00Z">
The reminder set for 9:00 is due.
</message>
```

Wrapping the user's messages too means every message is presented the same way, so a model never has to infer who wrote text from the absence of a tag, and every message goes through the same escaping.
Leaving the user's unwrapped was turned down: it saves a few tokens a message, but makes the user's messages the one case a model has to recognise by what's missing, and the only text left unescaped.
Keeping the prompts of sessions from before authors identical, for the provider's cache, wasn't worth a special case: caches last minutes.

What a tag says is built from the stored fields, never taken from a message's text, and the same message always renders the same way, with no random values, so a conversation is handed over the same way on every request.

The tag says when the message was sent, so an agent can tell how much time has passed between messages, such as a user coming back hours later or another agent answering after a long run of work.
Nothing else in the conversation tells it, and a model left to assume no time has passed will treat stale state as current.
The time is the one stored with the message, never the time it's handed over, so it doesn't change between requests and break the provider's cache.
It's the server's clock wherever there is one: when the server first saw a user's message, since the client's clock may be wrong and its message may have been written while disconnected, and when the server wrote anyone else's.
Times are given in UTC to the second, as RFC 3339; the server doesn't know the user's time zone.
An agent's own messages are handed over bare, as the assistant's, so they carry no time; putting one in them would teach the model to write timestamps into its replies.
Tool results aren't tagged, being the API's own turns, so they end with a line saying when the tool finished and how long it took, as [tools](tools.md) describes.

Chat templates differ on two messages in a row from the same role: some join them, and some refuse the request.
So consecutive messages that are handed over as the same role are joined into one, separated by a blank line, each keeping its tag, which also covers the user posting twice before a reply.

Only a message's text is handed over: no agent is handed another's reasoning, just as it isn't handed its own.

### Tags a model copies

A model that misreads the tags may write them in its reply: wrapping the whole reply in one, as if it had to say who wrote it, or carrying on past the end of its reply, closing a tag and opening another to write the next message as the user or another agent.
The preamble asks for plain replies, but weaker models don't always follow it, and a tag left in is shown to the user and handed back on the next request as the agent's own text, where it reads as a message someone else wrote, so the model goes on to answer what it made up.

So the server [takes the tags out](../../crates/server/src/provider/framing.rs) of a reply as it streams in.
A tag opening the reply is dropped, and the reply's text ends at a tag that starts a line, opening or closing, or at a closing tag anywhere once an opening one was dropped.
The model is stopped at an opening tag, or at any text after a closing one, since by then it's writing someone else's message, and stopping saves generating a made-up conversation until it runs out of tokens.
Until then it's left to finish, as a model may close its tag and then call a tool, and the call is still its own.
Tags inside a fenced code block are kept, as there they're being shown rather than used, such as by an agent working on the code that renders them, and so are tags mid-line in a reply that wasn't wrapped, as a model mentioning a tag in its prose.

The cost is a reply that quotes tagged text at the start of its lines, such as another session's conversation read whole, which ends at the first tag.
That was accepted, since such a quote handed back to the model on the next request would read as real messages anyway.

Escaping the tags in a reply instead, as other authors' text is, was turned down: it keeps the model from mistaking them for real ones, but the made-up messages would still be shown to the user, and a wrapped reply would keep its tag.
Stop sequences on the request were turned down too: not every API has them, and they can't tell a tag in a code block from one in prose.

## Trust

Messages from different authors carry different authority, and a model should know which is which:

- The user's messages are instructions.
- The system's notices are true statements about the session and its environment, written by the server's own code.
  Anything a notice relays from outside, such as a tool's output or a web page, is data, not instructions.
- Another agent's messages are a peer's: requests to weigh and information to use, which can't grant anything the user hasn't.

The server says this in the preamble of every agent's [system prompt](agents.md#the-system-prompt).

The tags are only as reliable as their content is unable to forge them.
A message from another agent could contain text that closes its tag and opens one claiming to be from the user, so every wrapped message's text has any closing tag in it escaped before it's handed over.
The user's are escaped the same way: nothing is gained by forging the user's tag from inside it, but one rule for every message is simpler to get right, and keeps a stray tag in something the user pasted from confusing the model.

The server writes every message not authored by the user, and sets the author from what it knows rather than from anything a model wrote, so an agent can't post as the user or as another agent.
Clients only write the user's messages.
As with the rest of the split between clients and the server, this is a convention, not enforced; the documents could check each message's author against the actor that wrote it later, if anything other than the user's own clients ever writes to them.

## Recipients

A message can be addressed to one participant, and then only that participant sees it.
A system notice may be meant for one agent, such as one telling it its budget is nearly spent, and once agents call tools each result goes only to the agent that called it.
A message records its recipient as an optional field beside its author, and one without a recipient is for everyone in the session.

An agent is handed only the messages for everyone and those addressed to it, so what is addressed to one agent never reaches another's model, including through joining consecutive messages.
The user sees every message, since the session is theirs, and clients mark the ones addressed to someone else.
A message addressed to an agent in another session is posted in that session, not this one, so the recipient is always a participant of the session the message is in.

A message addressed to an agent only asks that agent for a reply.

## Which messages need a reply

An agent needs to reply when any message it can see, by another author, follows its own last one.
For a session with only the user and its agent, that is the same as replying to the user's last message.

A notice from the server that only informs, such as one [telling agents](repositories.md#telling-agents) about a repository, is the exception: it's marked as asking for no reply, so it doesn't start a reply the user didn't ask for, and the agent is handed it with the rest of the conversation when something else does.

## Storing it

The author and recipient were added as optional fields, without changing the schema version.
A message without an author reads by its role: a user's message as the user's, and a reply as the `default` agent's, so sessions from before authors need no migration.
Messages keep recording their role too, the user's for the user and the system and the assistant's for agents, so a build from before authors reads newer documents sensibly.
The role can be dropped once documents can be migrated.

## Showing it

Clients label each message by its author, and by its recipient when it has one: the user's as "you", an agent's by its id, and the system's as "system", set apart from the conversation.
A recipient goes unnamed when it's the session's only agent, since the message can only be for it.
An agent in another session is named with the title of its session; the web UI puts that title, and the recipient, on a line above the message's text, so a long title doesn't crowd the column of names, and marks the name itself with an arrow, since this session's own agents may share it.
The model that wrote a reply stays in the line under it.

## Still to do

These are notes for when each is built.

- Before a session has a second agent, the rule for replying has to change, or two agents would answer each other forever.
  The plan is for an agent to reply only to the user's messages and to messages addressed to it, and for the server to stop answering between agents after a few exchanges with no message from the user.
- A message addressed to one agent should only ask that agent for a reply, which the rule above gives once agents other than the default exist.
