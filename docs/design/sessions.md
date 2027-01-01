# Sessions

How clients see and drive sessions, how the server keeps them, and how the server itself runs.

## Documents are the interface

Every piece of state a client sees is an Automerge document that the client and the server each hold a copy of.
There is one index, listing the sessions, and one document per session, holding its conversation.
A client acts by editing its copy: it creates a session by listing it in the index and opening its document, and posts a message by appending it.
The server sees the change through sync and acts on it.
There is no request API besides sync, so every client, and anything added later, gets the same view of a session by the same means, and edits made while disconnected merge when the client reconnects.

Each side writes different fields, so no merge has to choose between two meanings of a value.
Clients create sessions, post the user's messages and record what the user has seen, and the server writes replies and statuses.
The documents would merge either way; the split is a convention, not enforced.

Two replicas that each create the same document would otherwise give it two sets of root objects, and the merge would keep one set and hide whatever was written into the other.
So every replica creates a document with the same first change, written by a fixed actor with a fixed timestamp, which makes the copies identical and lets them merge into one.

Automerge was chosen over Yrs for its JSON-like model, which fits messages with fields, and because it compiles to WebAssembly, so the browser runs the same Rust code as everything else.

## Sync

Clients connect over HTTP and open a WebSocket that carries sync for every document they have open, so one connection serves a client however many sessions it shows.

The sync layer is our own, built directly on Automerge's sync protocol.
`samod`, a Rust implementation of `automerge-repo`, was turned down because it sends a sync message without waiting for the change it carries to be saved.
If the server crashed between the two, a client could hold reply text the server had lost.
The server would then resume the reply from its own saved copy, and the client's copy would merge back in on reconnect, so the reply would contain that text twice.
Since every client is Rust, `automerge-repo` compatibility gains nothing.

## Persistence

The server saves a change to disk before sending any client a message that includes it, so a change a crash loses was never seen by a client and nothing can bring it back later.
Each document is a file holding its saved state followed by the changes made since, each appended and synced as it is made.
A crash can leave the last append torn, so loading drops a torn tail and rewrites the file whole.

## Running sessions

The documents are the only record of what is left to do.
A session needs a reply when someone else has written since its agent last did, as [participants](participants.md#which-messages-need-a-reply) describes, and a session whose agent's last message is a reply still marked as streaming was cut off.
On startup, and whenever a session changes, the server looks at its document and carries on from there, so there is no queue to keep consistent with the documents.
A shutdown stops replies where they are, exactly as a crash would, so both are recovered the same way.

How a cut-off reply is recovered depends on the provider:

- One that supports prefill, such as llama.cpp, is given the partial reply and continues it in place.
  It is handed as the conversation's last message, the assistant's, which `llama-server` continues rather than answers.
- One that doesn't starts over: the partial reply is kept, marked interrupted, and a new reply follows it.
- One that keeps generating on its own servers and lets a client reconnect to the stream, such as OpenAI's Responses API in background mode, would need its own state saved alongside the reply text, in the same commit so the two always agree.
  The document leaves room for that state; it will be added along with the first provider that needs it.

A reply whose generation fails, because the model's server can't be reached, refuses the request or drops the connection partway, is left as a crash would leave it, still marked as streaming.
The session's task waits, longer after each failure in a row, then recovers it the same way, so there is one path for everything that stops a reply early.
A cut-off reply with no text yet is started over in place, since there is nothing to keep.

A server that refuses the request outright, with the same status each time, would refuse every retry too, so after six such refusals in a row, about half a minute of retrying, the reply is given up on, and a notice from the server saying what the model's server last said is posted after it.
Refusals are counted by status rather than by what the server said, since that may name the request, and the count starts again when the user writes, since the conversation being refused has changed.
The reply is finished off as a stopped one is: kept as far as it got, without its calls, or marked interrupted if it has no text yet.
The notice holds the session, like a stop, until the user writes again.
The notice is for the user, so it's left out of the conversation the model is handed: what the model's server said means nothing to the model, and being told the session stopped trying led models to think they couldn't carry on when asked to.
Failures that may clear up on their own, such as the server being unreachable, still loading its model or overloaded, are retried for as long as they last, and any of them between two refusals starts the count again.

Besides the providers for models, an echo provider replies with the user's message word by word, for trying the clients out without a model.
It can be set to either continue or start over, so both paths are tested, and to reason before replying, so clients can be tried with reasoning.

## Sharing a provider's slots

A model run locally can usually only generate a few replies at once: `llama-server` has a fixed number of slots, each keeping the prompt it last processed cached, so a request carrying on a conversation already in a slot only processes what's new.
With more sessions running than slots, sending every session's request as it comes makes them take turns reply by reply, each evicting another's cache, so every reply processes its whole conversation again, which for a long conversation on a local machine can take far longer than generating the reply.

So a provider can be configured with how many slots it has, and the server only sends it that many requests at once, handing slots out to sessions first come, first served.
A session keeps the slot it's given for as long as it runs: through its tool calls and the replies after them, so its next request finds its conversation still cached.
It gives the slot up once it goes idle, is stopped, or fails and waits to retry.
A session with a long run of work would otherwise keep every other session waiting until it finished, so once it has held a slot for a while, five minutes by default, and another session is waiting, it gives the slot up at the next chance, before its next reply or while a tool runs, and waits for one again behind that session.
A session waiting to answer a message from the session holding a slot makes it give the slot up sooner, though: once the holder has been running a tool for a few seconds, however briefly it has held the slot.
The holder has probably sent that message and wants the answer, and an agent may wait for it with a tool call, such as sleeping in `shell`, rather than by ending its reply as [messaging](messaging.md#answers-come-back-as-messages) intends; keeping the slot through that call would leave the only slot that could produce the answer held by the session waiting for it.
The few seconds let the holder keep its slot through what it's likely to do after sending a message without waiting for the answer: say what it sent, or carry on with commands that are soon done, starting with the call that sent the message.
The slot given up goes to the next session in the queue, which is the one waiting to answer only if none queued ahead of it.
A session that has just given its slot up doesn't count as waiting until it has waited that long too, or giving one slot to a newcomer would make the next holder give its slot to the session that gave way, and so on through every slot, evicting every cache for one new session.
A session given a slot always starts a reply in it before giving it up, so sessions can't keep handing a slot back and forth without either replying.
A session waiting for a slot is shown as queued, and the user stopping it takes it out of the queue.
Its reply isn't started until it has the slot, and it reads its conversation afresh then, so messages written while it waits are answered in one reply rather than one each.

The server doesn't tell `llama-server` which slot to use; with no more requests at once than it has slots, it picks the idle slot whose cache best matches the request, which is the session's own.
A provider without the setting gets every request as it comes, as one that serves many at once, such as a hosted API, should.
A request already sent isn't cancelled for messages written after it, as its prompt may already be being processed; they're answered together in the reply after.

## Stopping

The user can stop a session, cutting off whatever its agent is doing: the reply being written, the tool running, or a failed reply waiting to be retried.
A stopped session then does nothing until the user writes again, not even answering messages from other sessions, since the user stopping it is a sign they want to look before anything carries on.

Like everything else a client does, stopping is an edit to the session's document: the client appends a message of the user's with no text, marked as a stop.
The session is stopped while the user's last message is a stop, so posting anything after it ends the stop, and nothing needs clearing.
A stop is a message rather than a field of the session so it has a place in the conversation: clients show it where it happened, and the agent is handed it, as a notice from the server, when it next replies, so it knows its work was cut off on purpose.

The server drops the reply or tool it's running as soon as it sees the stop, which cancels the request to the model and kills a command running in the sandbox, and then finishes off what it cut off:

- A reply is kept as far as it got, since the user saw it, and is handed to the model as its own message from then on.
  Its tool calls are dropped, as none had run and their arguments may be unfinished, and one with no text yet is marked interrupted, which leaves it out of the conversation.
- A tool cut off, and every call of a finished reply that hadn't run, is answered with a failure saying the user stopped it, so every call has its result, as APIs expect.

The server records seeing the stop in the same change that finishes off what it cut off, which marks the stop as acted on.
So it acts on any stop it hasn't yet seen, even one the user has written after, as a client that was offline can bring both at once, and a stop that arrived just before a crash is acted on at startup, from the document alone, as everything else is recovered.
Finishing off looks at the whole session rather than just what comes before the stop, since a reply or result the server wrote as the stop arrived can be merged after it.

Both clients take `/stop` as a [command](commands.md) making the same edit, the web UI also shows a stop button beside the input while the session is running, and the terminal client stops it on Ctrl+C.
A server from before stops would take one for an empty message and answer it.
The schema version isn't raised for that, as it's written into every document's first change, which has to be the same on every replica; the web UI is always its server's own, so only a terminal client newer than its server can send one.

Ctrl+C in the terminal client quits only when there's nothing to stop, and only if pressed twice in quick succession, so a press meant to stop a session that has just finished doesn't quit too.

## Continuing

The user can ask a session to continue without writing anything, such as to let a stopped session carry on, or to have an agent that ended its reply asking them something go on without an answer.
Like a stop, it's a message of the user's with no text, marked as a continue, so it's an edit any client can make and has a place in the conversation.

As a message of the user's, it ends whatever was holding the session until the user wrote: a [stop](#stopping), a reply [given up on](#running-sessions), or the [limit](messaging.md#stopping-loops) on messages from other sessions.
It also asks for a reply as any message does, so the agent replies even if it had nothing left to do.
The agent is handed it only where nothing else follows the agent's own message, or the conversation starts with it, as a notice from the server telling it to carry on with what it was doing rather than wait for an answer, and otherwise it's left out.
Where something else follows, such as a stop, a tool's results or any other notice, the conversation already says what the agent was doing and what happened since, and the user can write instead where it doesn't, so telling the agent more would only add to its conversation.
Right after its own message, though, the conversation would end with that message, which APIs don't expect, and a provider that supports prefill would take it as a reply to continue in place.

Both clients take it as the `/continue` [command](commands.md), and show it in the conversation as a note, as they do a stop, saying the user asked the session to continue.
Typed while the session is running, it's answered once the reply under way is done, as any message written then would be.
A server from before it would take one for an empty message and answer that, which still has the agent carry on, without being told why.

## What the sessions list shows

With many sessions running at once, the user picks which to look at from the list, so each session's line says what the server is doing with it and whether it has anything new to read.

The server records a status on each session's entry in the index, so the list can show it without opening every session:

- Idle: no one is owed a reply, or the session is held, such as by a stop.
- Queued: waiting for one of its provider's [slots](#sharing-a-providers-slots).
- Running: working other than by writing a reply, such as running a tool, or waiting to retry a failed reply.
- Waiting: a call is waiting for the user to answer whether it may go ahead, as [grants](grants.md#asking) describes, with the session's slot given up until they do.
- Streaming: a reply is being written, including while the model processes the prompt before its first token.

A session has something new when it has messages the user hasn't seen: finished messages with text, by anyone but the user, other than tools' results, as those show with the calls they answer.
A reply that only makes calls doesn't count, so a session working through calls doesn't show as new with each one.
The server counts them and records the count on the entry, and a client records how many the user has seen on the same entry while the session is on screen, the web UI only while the page is shown.
The session is new while the first count is ahead of the second.

Both clients show the two together as one dot before the title, so the list stays quiet and a glance down one column reads every session.
The dot is filled while the session is new and hollow otherwise, and its colour and motion say what the server is doing: blue and still when idle, dim and still while queued, amber and breathing slowly while running, pink and still while waiting for the user, and green and pulsing while streaming, while an idle session with nothing new has no dot.
So a filled, still dot is a session that has finished and is waiting to be read.
The terminal client can't animate, so it blinks the dot while streaming and otherwise goes by colour, and the web UI keeps the colours when the system asks for less motion.

The seen count lives in the index rather than in each client, so reading a session on one device clears it on every other.
It's a count rather than a time so it never compares the clocks of the server and a client, and each client copies the server's count rather than counting itself.
A client only ever raises it, though two replicas raising it at once keep one of the two values, which at worst shows a session as new again until it's next opened.
Sessions from before the counts were recorded have no seen count, so each shows as new once.

Opening a session that has something new marks where the new messages start, before the first message counted that the user hadn't seen, and brings that into view so they're read from there rather than from the end.
The client finds it when it records the user seeing them, from the seen count it replaces, and keeps it until the user leaves the session.
It waits for its copies of the session and the index to be as up to date as the server's first, as a copy of either stored when the user last left would have it marking the wrong place, or the user seeing messages they haven't been shown, so while offline it marks nothing.
After that it records messages seen as they arrive, once its copy of the session holds every one the index counts.
Messages that arrive while the user looks on aren't marked, as they watched them come, but in the web UI a page shown again after being hidden marks where what arrived meanwhile starts.
The terminal client can't be scrolled, so it holds the mark on screen only until the user types or something new arrives, then follows the end again, as it otherwise would.

A session opens at the end of the copy the client already has, such as the one the web UI stored when the user last left it, rather than waiting on the server, and says it's loading the latest messages below them until its copy holds everything the server has.
Once it does, it moves on to where the new messages start, which is below where it opened, or if there are none, to the end again, so it only ever moves forward.
A page shown again with nothing new stays where the user left it.

## Renaming

The user can rename a session, by `/rename` or from its menu in the web UI's list.
Each session in the list has a menu, behind a `⋯` button, for renaming, archiving and deleting it, so none of them needs the session opened first.
The title is on the session's entry in the index, which clients write, so renaming is an edit like any other, and two renames made at once keep one of the two.

## Archiving

A session the user is done with for now can be archived, to get it out of the list without losing it.
Archiving records when it happened on the session's entry in the index, and bringing the session back removes that, so either is an edit any client can make, offline too, and the list knows which are archived without opening any session.
Both clients list archived sessions apart from the rest: the web UI folds them away under the list, and the terminal client leaves them out until asked to show them, dim, after the rest.
Each keeps the shape of the tree within its own group, so a session archived with those it created keeps them under it, and one whose creator is archived moves to the top level of the rest.

An archived session is held as a [stopped](#stopping) one is: whatever it was doing is cut off and finished off the same way, and it answers nothing, not even the user, until it's brought back.
Unlike a stop, the hold is the entry's field rather than a message, so archiving doesn't add to the conversation, and the session carries on with whatever it's owed once brought back, answering what came meanwhile in one reply.
Hidden sessions doing work would be surprising, which is why archiving holds the session rather than only hiding it.
Writing in an archived session, or asking it to continue, brings it back, as both mean the user wants it answering again.
The index is watched separately from each session's document, so the server wakes a session's task when its entry is archived or brought back.

The web UI also removes its stored copies of archived sessions, so they don't take up room the sessions in use could have; one opened again is fetched from the server.

## Deleting

Deleting a session removes it for good: its document, its sandbox, and its refs in the mirrors.
It's the one thing a client does to a session that can't be undone, so both clients ask for it to be [confirmed](commands.md#commands-that-cant-be-undone), and archiving is there for anything the user may want back.

The hard part is that every copy of a document merges with every other: a client holding a copy of a deleted session, such as the web UI's stored one or a terminal client that was offline, would otherwise send it back on reconnecting, and the server would take it for a session it hadn't seen.
So deleting leaves the session's entry in the index as a tombstone: the client records when it was deleted and drops everything but the title.
The tombstone is how every replica knows the session is gone, and is kept for good, since it's small and a copy could turn up at any time.
Its title still labels what the session wrote in other sessions, marked as deleted.
A separate map of deleted sessions was turned down because the index has no such map in the first change every replica makes, and two replicas creating it would keep only one's entries; the entry already exists on every replica.

The server acts on a tombstone as it does on everything else, from the documents: it stops the session's task, deletes the document's file, and refuses to open or create it again, then removes the sandbox and the refs once the task has stopped.
Every start of the server does the same for every tombstone, finding nothing to do for those already removed, so a removal cut off by a crash is finished then.
The sync protocol tells a client the document is gone, both when it asks to open one that's deleted and when one it has open is deleted, and ignores what the client sends for it after, so the client drops its copy rather than bringing it back.
A message for this was needed because a reconnecting client reopens its documents before it has the index, so it can't know from the tombstone in time.

Deleting a session deletes only that session, so the sessions it created stay, listed at the top level.
Both clients can archive, bring back or delete a session together with every session created from it, and theirs, as agents that create sessions leave more behind than anything else.
An export of a deleted session goes with its refs, so links to its patch in other sessions stop working, but commits already imported stay in the sessions that imported them.

## Reasoning

A reasoning model thinks before it writes its reply, and the reply records that thinking alongside its text rather than in it.
Kept apart, clients can show it differently from the reply, and the model isn't handed its own earlier thinking with the conversation, which reasoning models don't expect.
Nothing is stored for a reply without reasoning, so documents written before it was recorded read the same.

The thinking only comes before the text, so a reply continued in place keeps what it thought and doesn't think again.
A reply cut off before its text started is retried in place with its thinking cleared, since the retry thinks again from the start.

Clients fold the thinking away by default, showing only that the model is thinking or has thought, because it can be far longer than the reply and push it out of view.

## Metadata

Every message records where it came from.

A user's message records the client that sent it, by name and version, and the web UI adds the browser's user agent, so a message can be traced to what sent it.
The server records when it first saw the message too.
The message's creation time is by the client's clock, which may be wrong, and a message written while disconnected only reaches the server on reconnecting, so the server's time is the one to trust and the gap between them shows the delay.
The server records seeing messages as they arrive, even while it's writing a reply.
It only looks at the messages after the last reply, so those answered before receipt was recorded aren't given a time long after they arrived.

Later, a client could also record which device it runs on, telling apart a laptop and a desktop running the same client.
That would be a name the user configures the client with, sent only when set, rather than anything the client finds out on its own like the hostname, since it says more about the user than the rest.

A reply records how it was generated, so a conversation can be looked back on knowing which model said what, and how well it ran.
The server records the provider and model a reply is asked of when it starts generating it, and when it finished.
It also records what the provider reports once the reply is done: why the model stopped, the model and build that answered, how many tokens the prompt and reply came to and how many of the prompt's were cached, and how long each took.
Speeds aren't stored, since they follow from the counts and durations.
Everything is optional, as providers report different things, so documents written before metadata was recorded read the same, with none.

A report only comes with a finished reply, so one cut off and continued in place reports only on the request that finished it.
Each attempt at generating a reply starts its metadata afresh, so a report never mixes attempts, and a reply the server started over keeps the model it was cut off from.
The echo provider reports too, counting words as tokens, so clients can be tried with metadata.

Clients show a short line under each finished reply: its model, how many tokens it generated and how fast, how much of the model's context it filled, and why it stopped if not because it was done.

## Context usage

A model's context is the most a conversation can grow to before the model can't be handed it, so the user can see how full each agent's context is and what fills it.
The server records, with each reply, what the prompt it was generated from was made of: the agent's instructions, the tools it's offered, the user's messages, other agents', the server's notices, the agent's own replies and tool calls, and the results of its calls.
Most providers count only the prompt as a whole, so the server measures each kind in characters, on the text as it's handed over, tags and all, and clients share the prompt's tokens out between them by those.
That makes each kind's count an estimate, though together they add up to the prompt's count, while the total, the prompt with the reply, is as the provider reported it.

A provider backed by `llama-server` can be set to count exactly instead, through the server's own endpoints beside its OpenAI-compatible ones.
Once a reply is finished, it has the server lay the prompt out with the model's chat template, then tokenize that with each token's text, and finds each message in the laid-out prompt, so each token goes to the message it falls in, and what lies between messages is the template's.
A template lays tools out in its own way, so they can't be found by their text; their share is how many fewer tokens the prompt comes to laid out without them.
The same server says how large its context is, asked once per model, which a size set in the configuration overrides.
A template may trim a message, and writes a call's arguments out again after the server parses them, so those forms are looked for too.
Counting is a few more requests to the server for each reply, so it happens only just after a reply, while the model is most likely still loaded: behind llama-swap, which starts and stops models as they're asked for, asking at any other time could load a model only to count.
Until it's done the reply still shows as being written, so it's given up on after a few seconds, or as soon as the user stops the session.
llama-swap passes requests on to the server running a model under a path naming it, which is how the server's own endpoints are reached there.
Counting is only for showing the user, so a reply is kept as it is if counting fails, and the context's size is used even if counting the prompt fails.

How many tokens a model's context holds is otherwise set on its provider in the configuration, as the OpenAI-compatible API doesn't say, and is recorded with the reply so it reads the same if the configuration changes.
Without it, clients show how many tokens were used but not what share of the whole that is.

The web UI's sidebar shows the prompt of the latest finished reply of each agent: how much of the context it filled, a bar split by kind, spanning the whole context where its size is known, and the kinds under it with their counts and shares in columns that line up, saying when pointed at whether they were counted or estimated.
The reply's own tokens are left out, as the line under it already gives them.

Counted exactly, each token of a tool call or its result is also known to be that call's, so the server records how many tokens a call and its result took on the result, and both clients show it with the call: the web UI right-aligned on its heading, inside its block, and the terminal client on a line under it, as a heading there is already cut to fit the screen.
Tool results are often what fills the context most, so this tells the user which calls did.
It's left out of estimates, whose shares of a whole prompt say too little about one call.

## Session ids

A client names a session it creates with a random id, so sessions made offline never need the server to hand one out.
An id is 64 random bits written as 11 base58 digits, such as `4Ndq8vXbT2k`.
Ids are shown to models in tags and used to address sessions in their tools, so their length matters to local models.
In measurements, local models spent about 20 more tokens on each 128-bit hex id than on a 64-bit base32 one, and 64-bit base58 was cheaper still, the cheapest format tried, with one mistake in about 360 answers that copied an id back.
Word lists read better but cost more tokens, and people only recognise and paste ids, not type them.
64 bits is plenty for the sessions one server holds, and still far too many to guess.

Sessions created when ids were 32 lowercase hex digits keep them: those ids still parse, so their documents load and their links still work, and nothing is migrated.
A rename would have to rewrite every document that names the session, which other sessions' messages do, and copies held by clients would come back under the old name.

A sandbox's directory is named after its session, so on a filesystem that ignores case two ids differing only in case would share one; with 64 random bits that's too unlikely to guard against.

## Running the server

The server only runs under socket activation: it serves the sockets systemd passes it and opens none of its own.
It reads where it keeps its state and configuration from the variables systemd sets, so each instance of the units gets its own socket, state and configuration, and instances can run side by side as system or user services.
The configuration is a TOML file rather than flags or environment variables, because the units are shared templates: an instance is set up by writing its file, without a drop-in.
The [user](../../systemd/user/fools-bar@.service) and [system](../../systemd/system/fools-bar@.service) units are templates over the instance name.
The system instance runs as a dynamic user, isolated from the rest of the machine.

With socket activation alone, sessions left running when the server stopped would wait for a client to connect before carrying on.
Enabling the service as well as the socket starts it at boot or login, so they carry on without waiting.
The server doesn't exit when idle.

The terminal client connects to the user instance's socket if there is one, and otherwise to the system instance's.
The web UI is reached through a reverse proxy, which forwards to the same socket and handles access control, as the [goals](goals.md) require.
The server serves the web UI itself, and the page refers to everything by relative path, so a proxy can serve it under any path.
Everything else the server serves, the sync WebSocket and the patches pulled out of sessions, is under one path, `api/`, so it can serve the UI's page at every other path, leaving the page free to give its views whatever paths suit them.

## The web UI

The web UI is written in Rust with Leptos and runs as WebAssembly.
Leptos updates the DOM through fine-grained reactivity: a change edits only the nodes that depend on it, so a streaming reply changes one text node per piece.
Yew and Dioxus were turned down because they diff a virtual DOM instead, and Sycamore, which works like Leptos, has fewer people working on it.

It shares the client's copies of the documents and its sync with the terminal client, so the two behave alike.

It renders what agents write, their replies and reasoning, as Markdown, since that's what models write in, while the user's and the server's messages are shown as typed.
A line break is kept as one, as chat apps keep it, rather than joining lines as a Markdown document would.
A model may have been led by something it read to write anything, so its Markdown can't make the page do anything on its own: raw HTML is shown as text, links that could run script are left as their text, and images are shown as links rather than loaded, since loading one sends its address, which could carry anything the model saw, to whoever it names.
Each change to a streaming reply renders its Markdown again whole, which is cheap at a reply's size, rather than editing only what changed.

On a phone-sized screen it shows one pane at a time, the sessions until one is picked and then that session, since the two side by side leave neither room to read.
Each session has its own URL, the UI's root followed by `sessions/` and its id, and picking one adds it to the browser's history, so going back returns to what was shown before, where it would otherwise leave the page or close the installed app.
Links to sessions are real links to those URLs, so the browser shows where they lead and can open them in a new tab, while a plain click shows the session in place.
The page served at a session's URL is the same page, which first makes the UI's root the base of its relative paths, so its files and the server are found as from the root; the service worker likewise keeps one copy of the page for every path but the server's, so a session never opened at its own URL still opens there offline.
A session's details, its agents, links and repositories, are in a sidebar down its right side rather than above its messages, so they don't push the conversation down as they grow.
Its links are listed under a heading for each kind and direction, such as the session that created this one, naming each other session by its title alone.
A button beside the title folds the sidebar away, and the page remembers which way it was left for every session, since whether it's wanted depends on the user and the screen more than on the session.
On a phone there's no room for it beside the conversation, so it starts hidden in each session and slides over the messages when asked for, leaving the title and its button uncovered to hide it again.

It's meant to be usable on a phone whose connection comes and goes, so it installs as a progressive web app and opens without a connection.
The bundle is large, several megabytes, so on a slow connection the page shows a loading screen as soon as it arrives, with what little it needs styled inline, and counts through the bundle as it downloads, fetching it itself rather than leaving it to the generated loader, which can't report progress.
The server sends the page's files compressed, with brotli or gzip copies made when the UI is built, which shrinks the bundle to around an eighth with brotli, which browsers ask for over HTTPS and on localhost, or a fifth with gzip; the page is built with the bundle's size so its progress can still be measured against it, as a compressed response's length is of the compressed bytes while the page reads them decompressed.
The UI replaces the screen once it has started and the stylesheet has loaded, and a bundle that fails to load is shown as such, with a button to try again, rather than leaving the screen to wait forever.
A service worker keeps the page and its bundle, trying the network first because the files aren't versioned by name, so the UI is never older than the server whenever the server can be reached.
For the same reason the server tags the files with a hash of them all and has browsers check the tag before every use, rather than going by the files' dates, which a build may give every file alike, so a browser never keeps a copy from before an upgrade.
The page keeps a copy of each document it has open in the browser's local storage, so sessions seen before can be read offline, and messages posted then sync once it reconnects, as Automerge merges them like any other change.
While it can't reach the server it says so, along with how long until it tries again, waiting a second after the first failed try and twice as long after each one after, up to half a minute, so a server that's down for long isn't hammered by every page left open on it.
A button tries again straight away, as does the device coming back online or the page being shown again, since a phone returning to the page after a while away may otherwise sit out most of a long wait.
Until the server records receiving one of the user's messages, the message is shown as not yet sent, which is what the user needs to know, rather than whether its change has merely left the browser.
Only documents the page holds whole are stored: one it opened but never heard from the server about would be stored empty, and taken for a whole one on the next visit.
Local storage was chosen over IndexedDB for its synchronous API, which lets the page store its copies as it's being hidden or closed, when a phone may give it no later chance; its few megabytes are plenty for a person's sessions, and a copy that doesn't fit is skipped rather than evicting others of the same server.
Its components are tested by rendering them to HTML in native tests, against a real server.
A browser test also runs the built bundle in headless Chromium against the packaged server, loading it over a throttled connection to check the loading screen counts through the bundle, and kills the server partway through a reply to check that the page reconnects and the reply finishes, reloads the page at the session's URL to check it opens there and fetches the UI's files from its root, then kills it again to check that the page reopens offline with the session it stored, and finally wipes its state before starting it again and pressing the button to try again, to check the page reconnects at once and doesn't bring the session back.

## Telling servers apart

Every document starts from the same first change on every replica, so any two copies of a document merge, whichever servers they came from.
That's what lets a copy created offline merge into the server's, but it means nothing in the documents can tell a client it's talking to a different server than the one its copies came from.
If a server's state is wiped, or the proxy comes to serve another instance at the same address, the web UI's stored copies would merge into the new state and bring back the old sessions, and the terminal client's copies held across a reconnect would do the same.

So the server's state has an identity: a random id, made up when the state is first created and kept with the documents, so wiping them wipes it too.
A server restored from a backup keeps its id, which is right, since its documents share the copies' history.
A server whose state is copied to make a second instance shares the id too, and should be given a new one by deleting it from the copy.

The server names itself in the first message on every sync connection, and a client sends nothing until it has heard it.
A client carries on if the id is the one its copies came from, and otherwise sets its copies aside and starts afresh, as if it had never seen any server, so nothing from the old state reaches the new one.

The web UI stores its copies under the id of the server they came from, as well as the page's path, and remembers which server it last reached so it can show that one's copies while offline.
Copies of other servers are left where they are rather than deleted, so a message posted offline to a server that turns out to be gone is still there if that server comes back, such as when the proxy was briefly pointed elsewhere.
They're never shown, and are the first removed when a copy doesn't fit, the server reached longest ago first, so they don't crowd out the copies in use.
Copies stored before servers had ids are taken to belong to the first server the page reaches, which is what they'd have merged into.

The other places the id could travel were turned down:

- A field in the index: every server's index starts from the same first change, so a stored index and a wiped server's would merge, and the client would have sent its copy before it could read which id the server holds.
- The page, or a request of its own: the service worker serves a cached page while offline, and a server can be swapped between that request and the socket opening; the browser's WebSocket API can't read the response's headers either, so the socket itself has to carry it.
- An id derived from the documents: a freshly created server has none to derive it from.

The id is checked by the clients, not the server, since a client is the one holding copies and deciding what to send.

## Checking versions

The same first message carries the server's versions, so a client finds out it can't talk to a server before it has sent or merged anything:

- The protocol version, of the messages on the connection.
- The schema version the server writes documents with, since a client would otherwise refuse each document only once it was open.

The first message's encoding is kept readable by every later version as far as the protocol version, so a client can always tell why it can't go on rather than failing to read it.
Clients from before the first message existed can't read it at all, and fail the once.
A server from before it existed sends nothing until a client opens a document, and a client opens nothing until greeted, so a client facing one waits disconnected; since a server is upgraded together with its web UI, that only happens after rolling a server back.

What a client does about a mismatch depends on where it came from:

- The web UI was served by the server, so a mismatch means its bundle is out of date, which happens when a page is left open while the server is upgraded, since the service worker only fetches the bundle when the page loads.
  It stores its copies and reloads, which brings the server's bundle.
  A page that reloads and still doesn't match, such as one cached by a proxy, says so rather than reloading again.
- The terminal client says whether it or the server is the older and needs updating, and stops rather than reconnecting, since another try would reach the same server.

The first message also names the version of the web UI the server serves, the hash its files are tagged with, which the page reads from its bundle's tag since the page can't hold the hash of the files it's one of.
A page that can still talk to the server but is from another UI, such as one left open through an upgrade that changed only the UI, or opened offline from the service worker's copy, stores its copies and reloads for the server's UI.
It doesn't reload while a field holds text the user hasn't sent, which reloading would lose, and says instead that a newer version is available, with a button to reload.
It reloads only once for each UI version in a tab, so a page a proxy keeps serving from before the upgrade doesn't reload every time it reconnects.

For now any difference in either version is a mismatch.
A version that is newer but still readable, such as a schema that only added optional fields, will be allowed when the first such change comes.

## Still to do

- Filtering the sessions list by title, for when there are too many to scan.
- Pinning a session to the top of the list.
- Archiving sessions on their own once they've been idle, with nothing unread, for a while, off unless configured.
- Showing models: the configuration can set up several providers, each offering several models, and an agent's template chooses one, but clients only see the model each template uses, not the lists on offer.
- Swapping slots: `llama-server` can save a slot's cache to disk and restore it, which would let a session given a slot back after sharing it carry on without processing its conversation again.
- Showing failures: a reply that keeps failing in a way that may clear up, such as the model's server being unreachable, is retried forever, and the reason is only logged; clients see the session running with no progress.
- Schema migrations: documents carry a version, and a client refuses a server whose schema differs from its own, but nothing migrates them.
- The server saves to disk while holding a document's lock, on the async runtime's threads; that's fine for one user, but would want moving off the runtime if it shows up.
