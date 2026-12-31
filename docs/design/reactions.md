# Reactions

How the user and agents put emoji on messages, and how agents are told of them without disturbing what their provider has cached.

A reply often says no more than "got it" or "done", and posting it as a message costs the user a notification and the agent a whole turn.
A reaction says the same thing on the message it answers, and asks nobody for a reply.

## What a reaction is

A reaction is a single emoji, by one participant, on one message.
Only single emoji are allowed, so clients can lay reactions out alike and an agent can't use one to say more than a reaction should; both clients and the `react` tool also take an emoji's shortcode, such as `:+1:`, since emoji are awkward to type in a terminal.
Each participant has at most one of each emoji on a message, and adding one they already have takes it off, as in other chat apps.

Anything with text can be reacted to: the user's messages, agents', the server's notices and messages from other sessions.
Tools' results can't, since they show with the calls they answer.

## Storing them

Reactions are a map on their message, keyed by the emoji and who added it, each holding when it was added.
Removing one deletes its key, so adding and removing are edits any client can make offline, and reactions added on two devices at once both survive.
The map is flat, rather than a map per emoji, because two replicas each making the same emoji's map at once would keep only one's; for the same reason it's made with the message, and only made later for messages from before reactions.

As with messages, clients write the user's reactions and the server writes agents'.
The server records when it first saw each of the user's, as it does their messages, since a client's clock may be wrong and agents are told when each was added.

A reaction isn't a message, so it doesn't count towards what the user hasn't seen, doesn't mark a session as new, and doesn't start a reply.
It was an optional field from the start, so the schema version didn't change and older builds ignore it.

## Telling agents

An agent is told of others' reactions on the messages it sees, as notices from the server, so it learns that its work was acknowledged or that the user liked an answer.
It isn't woken by one: a reaction is informational, like the server's notices about repositories, and the agent reads it with whatever next asks it to reply.
Its own reactions it already knows of from its calls of `react`.

A reaction reads most plainly right after the message it's on, but that message has usually been handed to the model already, and changing what came before would make the provider process everything after it again, which on a local machine can take longer than the reply.
So where a reaction goes depends on whether its message's place is cached:

- A reaction added before the agent's next reply after the message was started goes right after the message, since that reply's prompt was the first to include the message, and so placed it there.
- One added later goes where it was added in time, after what was already handed over, as a notice quoting the start of the message so it still says what it's on.

Each placement is decided from what's stored, so a conversation is handed over the same way on every request, and a reaction removed later only changes the prompt from where it was.
A reaction of the user's is left out until the server has recorded seeing it, since its place goes by when that was rather than by the client's clock.

The server doesn't yet know when a provider drops its cache, so it takes every cache to last for ever.
Once it tracks that, a reaction added before the cache the provider now holds was first built goes back to its message too, since that prompt was processed from scratch anyway; the conversation already takes when that was, so only the tracking is left to add.

## Agents reacting

An agent with the `react` tool reacts to the latest message the user or another agent wrote before its reply, which is the message it's answering in nearly every case, so a model never has to name a message by an id it would have to copy.
The server's notices are passed over, as it posts some, such as about repositories, just before a reply.
A message from another session is reacted to only in the session it was posted in, so its sender isn't told; the tool says so, and an agent answers such a message with `send_message` instead.

## Showing them

Both clients show a message's reactions under it, each emoji once with who added it.
The web UI shows them as chips with a count, aligned right, the user's own marked, and clicking one toggles the user's own.
A button after them, shown on hover or focus, or always where there's no hovering, opens a picker of a few common emoji and a field for any other; on a message with no reactions it sits in the message's bottom right corner, so it takes no room and barely moves once the first is added.
The terminal client can't select a message, so `/react <emoji> [back]` reacts to the latest message that isn't the user's, or as many back as given, and it names who added each emoji, as there's no hovering to find out.

Neither client shows an agent's calls of `react`, nor a reply that made only those, since the reaction shows on its message anyway and the calls would only crowd the conversation.
A toggle for showing everything, for debugging agents, would bring them back.

## Still to do

- Tracking when a provider drops its cache, as [above](#telling-agents).
- A debugging toggle in the clients that shows hidden calls, as [above](#showing-them).
- Telling the sender of a message from another session that it was reacted to, if agents come to rely on acknowledging each other.
