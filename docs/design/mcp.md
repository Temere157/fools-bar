# MCP

How agents use tools from servers speaking the [Model Context Protocol](https://modelcontextprotocol.io/), and how the user signs in to them.

The server is an MCP client: an agent's template can list tools from MCP servers beside the built-in ones, and the server calls them on the agent's behalf.
Exposing fools-bar itself as an MCP server, for other harnesses to drive its sessions, is a separate question this doc doesn't settle.

## Remote servers only

Only remote servers are supported, reached over MCP's Streamable HTTP transport by the fools-bar server itself, as it [fetches](fetching.md) from the web.
[Sandboxes](sandboxes.md) have no network, and the services worth reaching, such as an issue tracker, are on the network and need credentials that a hostile command in a sandbox must never see, so the server is the only place a call to one can come from.

Local servers, run as programs in a session's sandbox over standard input and output, are left for later.
They'd fit the sandbox's rule that nothing runs between commands by starting a fresh process for each list and call, which the protocol's stateless revision allows, and they'd need no grants, since they can only reach the workspace.
Until a useful server needs one, an agent with `shell` can run a program in its sandbox directly.

## The client

The server uses [rmcp](https://github.com/modelcontextprotocol/rust-sdk), the protocol's official Rust SDK, rather than a client of its own.
Servers in use speak every revision since the Streamable HTTP transport appeared, the stateless 2026-07-28 revision without a handshake and the older ones with it, and their authorization differs between revisions too.
A client covering those and OAuth's registration and token handling would be larger than the rest of the tool code, for no gain in how agents work, which is what the [goals](goals.md#building-blocks) keep local crates for.
rmcp probes a server for the stateless revision and falls back to the handshake for an older one.

## Configuring servers

Servers are configured in the server's configuration file, each under a name, with its URL and how to authenticate to it.
Templates name the servers' tools but not the servers' details, since a server's credentials belong to the server's configuration, alongside providers' keys, not in a file an agent's definition lives in.
A server's name is used in its tools' names, so it follows the rule for template names, can't contain `__`, which separates it from a tool's name, and can't be the name of a built-in tool, which would make a template's list ambiguous.

How a server is authenticated is one of:

- None.
- Static headers, such as a bearer token, each given in the configuration or read from a file, normally a systemd credential, so a token needn't be in the configuration.
- OAuth, as the protocol's authorization specification describes, [below](#signing-in).

## Tools from servers

A server's tool is offered to models as `server__tool`, which follows the rule for naming [tools](tools.md#what-a-tool-is).
A tool's name is changed to fit the rule every API accepts, as [tools](tools.md#what-a-tool-is) states: characters outside it become `_`, and a name longer than 64 characters is cut and ends with a hash of the whole, so two long names don't collide.
The server keeps the name the MCP server gave, to call it by.

A template lists a server's tools by their full names, or the server's name alone for every tool it has:

```yaml
tools:
  - fetch
  - linear
  - github__create_issue
```

A template naming a server the configuration doesn't have fails to check out, like one naming a tool the server doesn't have.
A tool of a server is only known once the server lists it, which may need the user to sign in first, so a template naming a tool the server doesn't list still checks out; its agent replies without the tool, and a call to it fails saying it isn't one of its tools.

### Listing

The server asks each server an agent uses for its tools before each reply, and offers them, in the order the server lists them, after the template's built-in tools.
rmcp keeps a server's list for as long as the server's cache hints say it's good for, so the request is the same from one reply to the next and the provider's cache holds, as the [system prompt](agents.md#the-system-prompt) needs.
The servers are asked at once, each given a time limit, so one that's slow to answer holds a reply up no longer than the limit.
A server that can't be reached, or refuses the credentials the configuration gives it, offers no tools for that reply, and why is shown on the servers page; the agent replies with the rest of its tools rather than not at all.
A server that needs signing in, and that a link to sign in with can be made for, holds the reply instead, as [signing in](#signing-in) describes, since the user can fix it and the agent would otherwise reply without tools its template names; one that can't be signed in to, such as when the configuration has no address to be sent back to, is left out like one that can't be reached.

A tool's name is only cut with a hash when two would otherwise be the same, so a server adding a tool can change the name another is offered by, leaving a template naming the old one without it; grants, which name tools as the server does, are unaffected.

Snapshotting each server's list in the session, so a session's tools never change under it, was turned down.
A server changing its tools is the server's choice, the snapshot would need refreshing anyway to pick up a fix, and the list would be stored once for every session using the server.

### Calls and results

A call goes to the server by the tool's original name, with the model's arguments.
Its details record what the server returned: each block of content, its structured content if it gave any, and the server and tool it came from, so a renderer has no need to look anything up.
Text is handed to the model as it is, and other blocks are described, such as an image by its type and size, until a provider takes [images](tools.md#still-to-do); an image's data isn't kept, to keep it out of the document.
A result's text is kept up to a limit and cut after it, saying how much was left, so one large answer doesn't swell the session's document.
A result the server marks as an error is the call's failure, with its text as the error.

Every server's tools share one renderer, found for any name with `__` in it, which shows the server and tool, the arguments, and the result's text, or its structured content laid out as the generic renderer does when it gave no blocks.
Like other renderers it outlives the tool, so a session that called a server's tool shows its calls the same once the server is gone from the configuration.

A tool is idempotent, so a call cut off by a crash is run again, if the server says it is read-only or idempotent in its annotations.
Annotations are hints from the server, which the user chose to configure, so they're trusted for that but not for [grants](#grants).

Requests the protocol lets a server make of the client, such as sampling a model, listing roots or asking the user for input, aren't offered.
Sampling, roots and logging are deprecated by the 2026-07-28 revision, and a server asking for input mid-call has its call fail, saying so, until the input it asks for can be shown as a request is.

## Grants

A call to a server's tool can reach anything the server can on the user's behalf, carrying anything the agent has read, so the user decides which tools agents may call, as [grants](grants.md) describes for fetching.
The resource is a server's tool, or every tool of a server, and the action is `call`, so the user can answer for one tool or for the whole server, in the same scopes as any other grant.
The server's own annotations, such as a tool saying it only reads, aren't used to group tools for grants, since they come from the server and the user is the one judging what an agent may do with it.

The tools' descriptions, which come from the server, are part of every request to the model, so they're data from outside like a tool's results, and the preamble's rule about results covers them.

## Signing in

A server using OAuth is signed in to once, for every session, since the server has one user.
Its tokens are kept in the server's state, outside every document, so no client or agent sees them, and are refreshed when they expire.

The client is registered with the server's authorization server in one of the ways the specification allows, tried in its order:

- A client registered by hand, whose id, and secret if it has one, are in the configuration, for an authorization server that allows neither of the others.
- A client id metadata document: a JSON document at an HTTPS URL that is itself the client's id, which the authorization server fetches.
- Dynamic client registration, where the client registers itself, which the 2026-07-28 revision deprecates but many servers still offer.

The redirect back from signing in comes to the server, at a path under its API, so the configuration gives the address the user's browser reaches it at.
A metadata document must be fetched by the authorization server, but the server is meant to be reached only through a proxy that authenticates, so the server can't serve the document itself.
Instead, the user hosts it somewhere public, such as GitHub Pages, from a [template](../mcp-client.json) naming their redirect; a copy in this repository, naming a redirect every deployment could share, was turned down, since the redirect would have to be a loopback address and the user would paste the page it landed on back into a client every time they signed in.

A reply, or a call, to a server that needs signing in waits for it, as a call waits for a grant: its session shows as waiting on the user, gives up its slot, and offers the link to sign in.
The link comes from the authorization server, so only an `https` link is offered, and clients only ever show a web link as one.
The sign-in link is the same for every session waiting on the server, and signing in once lets them all carry on.
A server whose tokens are refused, and can't be refreshed, needs signing in again in the same way.

Discovering a server's authorization server follows links the server gives, so it refuses private addresses as fetching does, with the same setting allowing them for development and tests; the server's own URL is the user's choice, so it can be anywhere.

## The servers page

Both clients have a page listing the configured servers, reached beside the grants held widely, since both are about what every session can reach.
It shows each server's address, how it authenticates, whether it's signed in and with which scopes, and the tools it last listed, with their descriptions, so the user can see what agents are told about it.
From it the user can:

- sign in before any agent needs to, so a session never waits on it;
- sign out, which forgets the server's tokens, and its registration if the client registered itself, so the next call has to sign in again;
- list the server's tools again, rather than waiting for the list to expire.

Like everything else clients see, the page reads a document, kept by the server, and the user's actions are written into it for the server to act on.

## Still to do

- Local servers in the sandbox, as [above](#remote-servers-only).
- Asking the user for input a server needs mid-call, shown as a request, with an answer the server is handed when the call is retried.
- Following a server's notice that its tools have changed, rather than waiting for its list to expire.
- Resources and prompts, such as offering a server's prompts as commands.
- Images in results, once a provider takes them.
- Tasks, which a server can turn a long call into for the client to check on, rather than failing the call saying it can't follow one.
- Signing out while a call is running, whose client can still refresh and keep the tokens it had.
