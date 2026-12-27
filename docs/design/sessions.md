# Sessions

How clients see and drive sessions, how the server keeps them, and how it runs.

## Documents are the interface

Every piece of state a client sees is an Automerge document that the client and the server each hold a copy of.
There is one index, listing the sessions, and one document per session, holding its conversation.
A client acts by editing its copy: it creates a session by listing it in the index and opening its document, and posts a message by appending it.
The server sees the change through sync and acts on it.
There is no request API besides sync, so every client, and anything added later, gets the same view of a session by the same means, and edits made while disconnected merge when the client reconnects.

Each side writes different fields, so no merge has to choose between two meanings of a value.
Clients create sessions and post the user's messages, and the server writes replies and statuses.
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
Each document is a file holding its saved state followed by the changes made since, each appended and synced as it's made.
A crash can leave the last append torn, so loading drops a torn tail and rewrites the file whole.

## Running sessions

The documents are the only record of what is left to do.
A session needs a reply when someone else has written since its agent last did, as [participants](participants.md#which-messages-need-a-reply) describes, and one whose agent's last message is a reply still marked as streaming was cut off.
On startup, and whenever a session changes, the server looks at its document and carries on from there, so there is no queue to keep consistent with the documents.
A shutdown stops replies where they are, exactly as a crash would, so both are recovered the same way.

How a cut-off reply is recovered depends on the provider:

- One that supports prefill, such as llama.cpp, is given the partial reply and continues it in place.
  It's handed as the conversation's last message, the assistant's, which `llama-server` continues rather than answers.
- One that doesn't starts over: the partial reply is kept, marked interrupted, and a new reply follows it.
- One that keeps generating on its own servers and lets a client reconnect to the stream, such as OpenAI's Responses API in background mode, would need its own state saved alongside the reply text, in the same commit so the two always agree.
  The document leaves room for that state; it'll be added along with the first provider that needs it.

A reply whose generation fails, because the model's server can't be reached, refuses the request or drops the connection partway, is left as a crash would leave it, still marked as streaming.
The session's task waits, longer after each failure in a row, then recovers it the same way, so there is one path for everything that stops a reply early.
A cut-off reply with no text yet is started over in place, since there is nothing to keep.

Besides the providers for models, an echo provider replies with the user's message word by word, for trying the clients out without a model.
It can be set to either continue or start over, so both paths are tested, and to reason before replying, so clients can be tried with reasoning.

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

Clients show a short line under each finished reply: its model, how many tokens it generated and how fast, and why it stopped if not because it was done.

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

## The web UI

The web UI is written in Rust with Leptos and runs as WebAssembly.
Leptos updates the DOM through fine-grained reactivity: a change edits only the nodes that depend on it, so a streaming reply changes one text node per piece.
Yew and Dioxus were turned down because they diff a virtual DOM instead, and Sycamore, which works like Leptos, has fewer people working on it.

It shares the client's copies of the documents and its sync with the terminal client, so the two behave alike.

On a phone-sized screen it shows one pane at a time, the sessions until one is picked and then that session, since the two side by side leave neither room to read.
Picking a session adds to the browser's history, so going back returns to the sessions, where it would otherwise leave the page or close the installed app.

It's meant to be usable on a phone whose connection comes and goes, so it installs as a progressive web app and opens without a connection.
A service worker keeps the page and its bundle, trying the network first because the files aren't versioned by name, so the UI is never older than the server whenever the server can be reached.
The page keeps a copy of each document it has open in the browser's local storage, so sessions seen before can be read offline, and messages posted then sync once it reconnects, as Automerge merges them like any other change.
Until the server records receiving one of the user's messages, the message is shown as not yet sent, which is what the user needs to know, rather than whether its change has merely left the browser.
Only documents the page holds whole are stored: one it opened but never heard from the server about would be stored empty, and taken for a whole one on the next visit.
Local storage was chosen over IndexedDB for its synchronous API, which lets the page store its copies as it's being hidden or closed, when a phone may give it no later chance; its few megabytes are plenty for a person's sessions, and a copy that doesn't fit is skipped rather than evicting others.
Its components are tested by rendering them to HTML in native tests, against a real server.
A browser test also runs the built bundle in headless Chromium against the packaged server, and kills the server partway through a reply to check that the page reconnects and the reply finishes, then kills it again to check that the page reopens offline with the session it stored.

## Telling servers apart

Every document starts from the same first change on every replica, so any two copies of a document merge, whichever servers they came from.
That's what lets a copy created offline merge into the server's, but it means nothing in the documents can tell a client it's talking to a different server than the one its copies came from.
If a server's state is wiped, or the proxy comes to serve another instance at the same address, the web UI's stored copies would merge into the new state and bring back the old sessions, and the terminal client's copies held across a reconnect would do the same.

So the server's state will have an identity: a random id, made up when the state is first created and kept with the documents, so wiping them wipes it too.
A server restored from a backup keeps its id, which is right, since its documents share the copies' history.
A server whose state is copied to make a second instance would share the id too, and should be given a new one when that's done.

The server will name itself as the first message on every sync connection, before anything else is sent either way, and a client will send nothing until it has heard it.
A client then carries on as now if the id is the one its copies came from, and otherwise sets its copies aside and starts afresh, as if it had never seen any server, so nothing from the old state reaches the new one.

The web UI will store its copies under the id of the server they came from, as well as the page's path, and remember which server it last reached so it can show that one's copies while offline.
Copies of other servers are left where they are rather than deleted, so a message posted offline to a server that turns out to be gone is still there if that server comes back, such as when the proxy was briefly pointed elsewhere.
They're never shown, and are the first removed when a copy doesn't fit, oldest server first, so they don't crowd out the copies in use.
Copies stored before servers had ids are taken to belong to the first server the page reaches, which is what they'd merge into today.

The terminal client stores nothing, but it keeps the server's id for as long as it runs, and drops its copies if a reconnect reaches a different server.

The other places the id could travel were turned down:

- A field in the index: every server's index starts from the same first change, so a stored index and a wiped server's would merge, and the client would have sent its copy before it could read which id the server holds.
- The page, or a request of its own: the service worker serves a cached page while offline, and a server can be swapped between that request and the socket opening; the browser's WebSocket API can't read the response's headers either, so the socket itself has to carry it.
- An id derived from the documents: a freshly created server has none to derive it from.

The id is checked by the clients, not the server, since a client is the one holding copies and deciding what to send.
The same first message will carry the server's versions, so a client finds out it can't talk to a server before it has sent or merged anything:

- The protocol version, of the messages on the connection, which a client must match exactly.
- The schema version the server writes documents with, which a client must know, since it would otherwise refuse each document only once it was open.

The first message's encoding will be kept readable by every later version, at least as far as its versions, so a client can always tell why it can't go on rather than failing to read it.
Clients from before the first message existed can't read it at all, and fail the once.

What a client does about a mismatch depends on where it came from:

- The web UI was served by the server, so a mismatch means its bundle is out of date, which happens when a page is left open while the server is upgraded, since the service worker only fetches the bundle when the page loads.
  It stores its copies and reloads, which brings the server's bundle.
  A page that reloads and still doesn't match, such as one cached by a proxy, says so rather than reloading again.
- The terminal client says whether it or the server is the older and needs updating, and stops rather than reconnecting.

A version that is newer but still readable, such as a schema that only added optional fields, will be handled when the first such change comes; until then any difference is a mismatch.

The feature tests will connect a client, create a session, replace the server with one with fresh state on the same socket, reconnect, and check the session reaches neither the new server nor the client's view, and that reconnecting to the first server instead finds it.
The web UI's component tests will check a page with copies from another server shows none of them, and the browser test will wipe the server's state before restarting it and check the page doesn't bring the old session back.
The feature tests will also connect a client expecting other versions and check it stops before sending anything, and the component tests a page whose bundle is out of date reloading once.

## Still to do

- Deleting sessions: nothing removes a session from the index, or a document from disk, yet.
- Showing models: the configuration can set up several providers, each offering several models, and an agent's template chooses one, but clients only see the model each template uses, not the lists on offer.
- Showing failures: a reply that keeps failing, such as one the model's server refuses outright, is retried forever, and the reason is only logged; clients see the session running with no progress.
- Telling servers apart, as [above](#telling-servers-apart) plans, so a wiped server doesn't get its old sessions back from the web UI's stored copies.
- Schema migrations: documents carry a version, and a build refuses documents newer than it knows, but nothing migrates them.
- The server saves to disk while holding a document's lock, on the async runtime's threads; that's fine for one user, but would want moving off the runtime if it shows up.
