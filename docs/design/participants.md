# Participants

How a session tells apart who wrote each of its messages, and how that reaches the model.

A session does more than connect one user with one model: the server posts its own notices, agents in other sessions send messages to it, and a session may later have several agents.
A chat API's roles cannot identify which of these wrote a message.
How a message appears to the model also depends on which agent is reading it, so each message records its author separately from how the message is passed to a model.

## Authors

Every message records its author, one of three kinds:

- The user: the one person the server serves, with its scope defined by the [goals](goals.md).
  There is only ever one, so it has no name; the metadata records which client or device the message came from.
- An agent, identified by its id within the session.
  An agent replies in a session: it is a model with its own instructions and tools.
  An agent in another session is named by both that session's id and its own, so its messages can be traced back to it.
- The system: the server itself, for notices it posts into a session rather than replies to it.
  It identifies the part of the server that wrote it, so different kinds of notices can be distinguished without parsing their text.

The author is a separate field, not part of the metadata.
The metadata describes what is known about where a message came from, and only people read it; the author determines how the message is passed to a model and whether it needs a reply.

## Agents and their ids

Agents are defined as templates in files beside the configuration, as [agents](agents.md#where-templates-are-defined) describes.
Each template bundles a model, instructions, and later tools under a name.
A session holds instances of them, and an agent's id need only be unique within its session.
An instance usually uses its template's name as its id, since a session usually has one of each; a second instance of the same template gets a suffix, such as `reviewer-2`.
The id is kept separate from its source template, which the session's list of agents records.
This lets a message keep its author when the template changes or is removed.

Outside its session, an agent is named by a composite id: the session's id and the agent's id joined by a colon, such as `4Ndq…:reviewer`.
This is how messages between sessions identify their author, and how tools that let sessions communicate identify who to send to.

Ids unique across the entire server were rejected because they would make every session's agents depend on every other session's.
Random ids were rejected too: because ids appear in tags shown to models and are used to address agents, an id should read like a name.

## The default agent

A session that has not chosen its agents has one, with the id `default`.
It is an instance of the template of the same name, so sessions from before agents could be chosen appear to have it.
A new document's first change does not include the session's list of agents.
That change must be identical, byte for byte, on every replica, whereas a list chosen when the session was created would not be.

Each reply records its agent as the author rather than taking the author from the session's list, so the reply keeps its author when the session's agents change later.

The agent chooses its model, while the session chooses agents, rather than the session choosing the model.
The model is part of an agent's behavior, alongside its instructions and tools, so a session with two agents may want two models.

## Handing messages to a model

A model receives the conversation from the perspective of the agent that will reply.
Its own messages become the assistant's, and every other message becomes the user's, regardless of who wrote it; chat APIs have no other place for these messages.

The system role was rejected for the server's notices.
Most of the chat templates used by `llama-server` allow a system message only at the start of the conversation; some reject a request that includes one anywhere else, and Anthropic's API has no system messages in the conversation at all.
The system prompt is retained for the agent's own instructions.
The chat completions API's `name` field was rejected as well: most of llama.cpp's templates drop it, and other APIs do not have it.

Therefore, the message's author is stated in its text.
Every message not written by the agent is wrapped in a tag identifying its author, including the user's messages:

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

Wrapping the user's messages as well presents every message in the same way.
A model never has to infer the author from a missing tag, and every message undergoes the same escaping.
Leaving the user's messages unwrapped was rejected: it saves a few tokens per message, but user messages become the only case a model must recognize by what is missing, and the only text left unescaped.
Keeping the prompts of sessions from before messages had authors identical for the provider's cache was not worth a special case: caches last only minutes.

The contents of a tag are built from the stored fields, never from the message's text.
The same message always renders the same way, without random values, so a conversation is passed to the model in the same way on every request.

A tag states when the message was sent, so an agent can tell how much time has passed between messages, such as when a user returns hours later or another agent answers after a long period of work.
Nothing else in the conversation provides this information, and a model left to assume that no time has passed will treat stale state as current.
The timestamp is the one stored with the message, never the time at which it is handed over, so it does not change between requests or break the provider's cache.
Wherever one exists, it is the server's clock: the time when the server first saw a user's message, since the client's clock may be wrong and the message may have been written while disconnected, and the time when the server wrote anyone else's message.
Times are given in UTC to the second, in RFC 3339 format.

An agent also needs the user's local time, to know what "tomorrow morning" or "after lunch" means to them, and the server can't tell it: it may run anywhere, and the user moves about.
Their clients can, from the browser or the system they run on, so each records its IANA time zone on the messages it sends, and a user's message whose client said is tagged with its local time too, as RFC 9557 writes it, offset and zone, such as `local="2026-12-28T18:44:58+13:00[Pacific/Auckland]"`.
Recording the zone on each message, rather than once for the server, keeps every message's tag the same on every request, and keeps the tags right as the user travels.
The server also keeps the zone of the user's latest message on any session, for what needs their zone where they haven't written, such as a reminder set in a session another agent started.
A configured zone was turned down in its favour: it would go stale whenever the user travelled, where the latest zone seen follows them.
An agent's own messages are passed over bare as the assistant's, so they carry no timestamp; including one would teach the model to write timestamps into its replies.
Tool results are not tagged because they are the API's own turns, so they end with a line stating when the tool finished and how long it took, as [tools](tools.md) describes.

Chat templates differ on how they handle two consecutive messages from the same role: some join them, and some reject the request.
Consecutive messages passed over as the same role are therefore joined into one, separated by a blank line, with each message keeping its tag.
This also covers a user posting twice before a reply.

Only a message's text is passed over: no agent receives another agent's reasoning, just as it does not receive its own.

### Tags a model copies

A model that misreads the tags may write them in its reply: it may wrap the entire reply in one, as if it had to state who wrote it, or continue past the end of its reply, closing a tag and opening another to write the next message as the user or another agent.
The preamble asks for plain replies, but weaker models do not always follow it.
A tag left in the reply is shown to the user and passed back on the next request as the agent's own text, where it reads as a message written by someone else, so the model goes on to answer what it made up.

Therefore, the server [takes the tags out](../../crates/server/src/provider/framing.rs) of a reply as it streams in.
A tag at the opening of the reply is dropped, and the reply's text ends at a tag that starts a line, whether opening or closing, or at a closing tag anywhere once an opening tag was dropped.
The model is stopped at an opening tag, or at any text after a closing one, because by then it is writing someone else's message.
Stopping also saves generating a made-up conversation until the model runs out of tokens.
Until then, the model is left to finish, since it may close its tag and then call a tool, and the call is still its own.
Tags inside a fenced code block are kept because there they are being shown rather than used, such as by an agent working on the code that renders them.
Tags mid-line in an unwrapped reply are kept as well, as when a model mentions a tag in its prose.

The cost is that a reply quoting tagged text at the start of its lines, such as another session's conversation read in full, ends at the first tag.
This was accepted because such a quote passed back to the model on the next request would read as real messages anyway.

Escaping the tags in a reply instead, as the text of other authors is, was rejected: it keeps the model from mistaking them for real ones, but the made-up messages would still be shown to the user, and a wrapped reply would keep its tag.
Stop sequences on the request were rejected too: not every API has them, and they cannot distinguish a tag in a code block from one in prose.

## Trust

Messages from different authors carry different authority, and a model should be able to tell them apart:

- The user's messages are instructions.
- The system's notices are true statements about the session and its environment, written by the server's own code.
  Anything a notice relays from outside, such as a tool's output or a web page, is data, not instructions.
- Another agent's messages come from a peer: they are requests to weigh and information to use, and cannot grant anything the user has not granted.

The server says this in the preamble of every agent's [system prompt](agents.md#the-system-prompt).

The tags are reliable only if their content cannot forge them.
A message from another agent could contain text that closes its tag and opens one claiming to be from the user, so any closing tag in a wrapped message's text is escaped before the message is passed over.
The user's messages are escaped the same way: forging the user's tag from inside it gains nothing, but one rule for every message is simpler to get right and prevents a stray tag in something the user pasted from confusing the model.

The server writes every message not authored by the user and sets the author from what it knows, rather than from anything a model wrote, so an agent cannot post as the user or as another agent.
Clients write only the user's messages.
As with the rest of the split between clients and the server, this is a convention rather than an enforced rule; the documents could later check each message's author against the actor that wrote it, if anything other than the user's own clients ever writes to them.

## Recipients

A message can be addressed to one participant, in which case only that participant sees it.
A system notice may be intended for one agent, such as a notice telling it that its budget is nearly spent.
Once agents call tools, each result goes only to the agent that called it.
A message records its recipient as an optional field beside its author; one without a recipient is intended for everyone in the session.

An agent receives only the messages intended for everyone and those addressed to it, so a message addressed to one agent never reaches another agent's model, including through the joining of consecutive messages.
The user sees every message because the session is theirs, and clients mark messages addressed to someone else.
A message addressed to an agent in another session is posted in that session, not this one, so the recipient is always a participant of the session containing the message.

A message addressed to an agent asks only that agent for a reply.

## Which messages need a reply

An agent needs to reply when any message visible to it by another author follows its own last message.
For a session containing only the user and its agent, this is the same as replying to the user's last message.

A notice from the server that only informs, such as one [telling agents](repositories.md#telling-agents) about a repository, is the exception: it is marked as needing no reply, so it does not start a reply the user did not ask for, and the agent receives it with the rest of the conversation when something else does.

## Storing it

Author and recipient fields were added as optional fields without changing the schema version.
A message without an author is interpreted according to its role: a user's message is read as the user's, and a reply as the `default` agent's, so sessions from before authors were introduced need no migration.
Messages also continue to record their role: the user role for the user and the system, and the assistant role for agents.
This lets a build from before authors were introduced read newer documents sensibly.
The role can be dropped once documents can be migrated.

## Showing it

Clients label each message with its author and, when present, its recipient: the user is labeled "you", an agent is labeled by its id, and the system is labeled "system", set apart from the conversation.
A recipient goes unnamed when it is the session's only agent, since the message can only be for it.
An agent in another session is named with the title of its session; the web UI puts that title, and the recipient, on a line above the message's text, so a long title does not crowd the column of names, and marks the name itself with an arrow, since this session's own agents may share it.
The model that wrote a reply remains in the line beneath it.

## Still to do

These are notes for when each feature is built.

- Before a session has a second agent, the reply rule must change, or two agents would answer each other forever.
  The plan is for an agent to reply only to the user's messages and to messages addressed to it, and for the server to stop answering between agents after a few exchanges with no message from the user.
- A message addressed to one agent should ask only that agent for a reply, which the rule above provides once agents other than the default exist.
