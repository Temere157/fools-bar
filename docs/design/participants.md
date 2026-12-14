# Participants

How a session tells apart who wrote each of its messages, and how that reaches the model.

Today a session has two speakers, the user and one model, and a message's role says which.
Sessions are to have more: the server posting notices of its own, agents in other sessions sending messages in, and later several agents in one session.
A role can't say which of these wrote a message, and what a message is to the model depends on which agent is reading it, so the document needs to record who wrote each message, separately from how it's handed to a model.

## Authors

Every message records its author, one of three kinds:

- The user, the one person the server serves, as the [goals](goals.md) scope it.
  There is only ever one, so it has no name; which client or device a message came from stays in its metadata.
- An agent, named by its id within the session.
  An agent is what replies in a session: for now just a model, later with its own instructions and tools.
  One that lives in another session is named by that session's id and its own together, so its messages can be traced back to it.
- The system, the server itself, for notices it posts into a session rather than replies to it.
  It names the part of the server that wrote it, so different kinds of notice can be told apart without parsing their text.

The author is a field of its own, not part of the metadata.
Metadata is what's known about where a message came from, and nothing reads it but people; the author decides how the message is handed to a model and whether it needs a reply.

## Agents and their ids

What the configuration will define are agent templates: a model, instructions and tools under a name.
A session holds instances of them, and an agent's id need only be unique within its session.
An instance usually takes its template's name as its id, since a session usually has one of each; a second instance of the same template gets a suffix, such as `reviewer-2`.
The id is kept separate from the template it came from, which the session's list of agents records, so a message keeps its author when the template changes or is removed.

Outside its session an agent is named by a composite id, the session's id and the agent's joined by a colon, such as `3f2a…:reviewer`.
That is how messages between sessions name their author, and how tools that let sessions talk will name who to send to.

Ids unique across the server were turned down, since they'd make every session's agents depend on every other's.
Random ids were turned down too: an id is shown to models in tags and used to address agents, so it should read as a name.

## The fixed agent

Until a session can choose its agents, every session has one, with the id `default`, which replies using the default model as every reply does now.
A session's document can list its agents, but doesn't yet, and a session with no list has just `default`.
The list isn't written into a new document's first change, since that change has to be the same byte for byte from every replica, and a list chosen when the session is created wouldn't be.

The fixed agent stands in for an instance of a template of the same name, so when templates arrive existing sessions read as having one instance of `default`.
Each reply records its agent as its author, rather than taking it from the session's list, so a reply keeps its author when the session's agents change later.

Once agents can be configured, choosing the model belongs to the agent, with the session choosing agents, rather than the session choosing a model as [sessions](sessions.md#still-to-do) plans.
An agent's model is part of how it behaves, alongside its instructions and tools, and a session with two agents may want two models.

## Handing messages to a model

What a model is handed is the conversation from the point of view of the agent replying.
Its own messages are the assistant's, and every other message is the user's, whoever wrote it; chat APIs have no other place to put them.

The system role was turned down for the server's notices.
Most chat templates `llama-server` uses only allow a system message at the start of the conversation, some refuse a request with one anywhere else, and Anthropic's API has no system messages in the conversation at all.
The system prompt is kept for the agent's own instructions, once it has some.
The chat completions API's `name` field was turned down too: llama.cpp's templates mostly drop it, and other APIs don't have it.

So who wrote a message goes in its text.
Every message the agent didn't write is wrapped in a tag saying who did, the user's included:

```text
<message from="user">
Can you check the tests?
</message>

<message from="agent" name="3f2a…:reviewer">
The tests pass on my side.
</message>

<message from="system" source="scheduler">
The reminder set for 9:00 is due.
</message>
```

Wrapping the user's messages too means every message is presented the same way, so a model never has to infer who wrote text from the absence of a tag, and every message goes through the same escaping.
Leaving the user's unwrapped was turned down: it saves a few tokens a message, but makes the user's messages the one case a model has to recognise by what's missing, and the only text left unescaped.
A session's prompt changes once when this is introduced; provider caches last minutes, so keeping old prompts identical isn't worth a special case.

What a tag says is built from the stored fields, never taken from a message's text, and the same message always renders the same way, with no timestamps or random values, so a conversation is handed over the same way on every request.

Chat templates differ on two messages in a row from the same role: some join them, and some refuse the request.
So consecutive messages that are handed over as the same role are joined into one, separated by a blank line, each keeping its tag.
That covers the user posting twice before a reply, which already sends two user messages in a row.

Only a message's text is handed over: no agent is handed another's reasoning, just as it isn't handed its own.

## Trust

Messages from different authors carry different authority, and a model should know which is which:

- The user's messages are instructions.
- The system's notices are true statements about the session and its environment, written by the server's own code.
  Anything a notice relays from outside, such as a tool's output or a web page, is data, not instructions.
- Another agent's messages are a peer's: requests to weigh and information to use, which can't grant anything the user hasn't.

This is said in an agent's instructions once it has them; until then the tags are only labels.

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

Today a session needs a reply when its last message is the user's.
With authors, an agent needs to reply when any message it can see, by another author, follows its own last one, which is the same in every session that exists now.

That rule would have two agents in one session reply to each other forever, so it changes before a session has a second agent.
The plan is for an agent to reply only to the user's messages and to messages addressed to it, and for the server to stop answering between agents after a few exchanges with no message from the user.
A system notice that only informs is marked as needing no reply, so a notice doesn't start a reply the user didn't ask for.

The other places that look for the last reply, such as recording when the server saw the user's messages and finding a reply cut off partway, look for the agent's own last message rather than any assistant message.

## Storing it

The author and recipient are added as optional fields, and the schema version stays the same.
A message without one reads by its role: a user's message as the user's, and a reply as the `default` agent's, so existing sessions need no migration.
Messages keep recording their role too, the user's for the user and the system and the assistant's for agents, so a build from before authors reads newer documents sensibly.
The role is dropped once documents can be migrated.

## Showing it

Clients label each message by its author, and by its recipient when it has one: the user's as "you", an agent's by its name, and a notice from the system set apart from the conversation, without a speaker.
The label for replies, "echo" today whichever provider wrote them, becomes the agent's name, with the model kept in the line under each reply.
A message from an agent in another session names that session and links to it.

## Order of work

1. Record authors and recipients: the fields, reading the author with the fallback from the role, and the server writing `default` on its replies.
2. Hand messages to the model by author: rendering from the replying agent's point of view, leaving out what's addressed to others, the tags and their escaping, and joining consecutive messages.
3. Show authors in both clients.
4. System notices, with the first feature that needs one, along with which notices need a reply.
5. Messages from other sessions, with the tools for sessions to talk that the [goals](goals.md) anticipate.
6. Agent templates, their instances in a session's list of agents, along with the rules for when agents reply to each other.
