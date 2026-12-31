# Fetching

How agents get things from the web: reading a page into their context, and downloading a file into their sandbox.

[Sandboxes](sandboxes.md) have no network, and an agent may have no sandbox at all, such as one whose only tool is reading pages.
So fetching is done by the server, as it fetches repositories into its [mirrors](repositories.md#mirrors), and what it fetched reaches the agent either as a tool's result or as bytes piped into a sandboxed command.

## The tools

- `fetch` reads a URL into the agent's context as text.
  A page longer than one result is read a page at a time, by calling `fetch` on the same URL again with the lines to read, or searched with a pattern, so an agent with no other tool can still work through a long document.
  HTML is reduced to its article and converted to Markdown, so links and headings survive and the agent can follow them; JSON is pretty-printed so its lines can be paged and searched; other text is given as it is.
  A body that isn't text, such as an image, a PDF or an archive, is described, not shown, and the result says to download it.
- `download` writes a URL's body, as it came, to a path in the sandbox's workspace, and says where it wrote it, without the content.
  Given a directory, or no path, it names the file as the server named it in `Content-Disposition`, or else by the last part of the URL, as a browser would, so an agent needn't know the name before it has the file.
  The name is cut to what follows its last slash, so a server can't name a file outside the directory, though it can name one already there, which is replaced, as a file given by path is; the result says where it wrote, and the damage stays in the sandbox.
  It's for agents with `shell`, which then use the tools in their sandbox on it, such as `jq`, or unpacking an archive.
  It is a tool of its own, rather than a parameter of `fetch`, so a template lists it only for agents that have a sandbox to put things in.

Both are idempotent: fetching again reads the cache, and writing a whole file again leaves what the first write did.

## A shared cache

Every download is kept in the server's state and shared by every session, so a page read by one agent and downloaded by another, or read again a page at a time, is fetched once.
A download is kept as fetched, under an id made from its URL and body, so refetching a page that hasn't changed finds the same download.
The URL points at its latest download, which is reused until it's older than a maximum age, a day by default, or the agent asks for it to be fetched again, and a result from the cache says when it was fetched so the agent can judge whether that's too old.
A response that wasn't a success is kept and reused just the same, since its status says what happened, and an agent that takes the failure for a passing one can ask for it to be fetched again.
A result records the download it read, so the user can see what the agent saw.
Fetches of the same URL at the same time wait for one another rather than each fetching it.
The text made from a download, such as an HTML page's Markdown, is kept beside it, so paging through it converts it once.

Bodies past a size limit are refused rather than kept in part, since a part of a file may read as the whole.
For the same reason, a file is synced to disk before it's renamed into place.

## Converting HTML on the host

The server converts HTML itself, in its own process, rather than in a sandbox, though the page is as hostile as anything an agent reads.
The conversion is in pure Rust, on [html5ever](https://github.com/servo/html5ever), the parser Servo uses, so a hostile page can do little more than use up time and memory, which a limit on the size converted bounds; the same limit applies to pretty-printing JSON, and a larger body is given as it came.
[`dom_smoothie`](https://github.com/niklak/dom_smoothie), a port of Mozilla's Readability, finds the article, and [`htmd`](https://github.com/letmutex/htmd) turns it into Markdown.
A page Readability finds no article in is converted whole.

Parsers written in C, such as those for PDFs and archives, are where a hostile file is likelier to reach the host, so the server leaves those formats to programs in sandboxes, as [below](#still-to-do).

## Reaching any URL

An agent with either tool can fetch any `http` or `https` URL, with no list of allowed hosts.
That is a way out of the sandbox: anything an agent has read can be put in a URL it fetches, so a hostile page could have an agent send the contents of its workspace elsewhere.
Any URL includes the server's own machine and network: loopback, link-local addresses such as a cloud's metadata service, and hosts on the local network, directly or through a redirect.
A server listening on TCP serves every session's conversation over HTTP without authenticating, as the [goals](goals.md#scope) leave to a proxy in front of it, so an agent fetching from the server's own address could read them.
Both are accepted for now, since the user chooses which templates have the tools, and it is the same boundary the [network proxy](sandboxes.md#still-to-do) would draw for sandboxes.
A list of the hosts each template may fetch from, or the user approving a fetch from a new host, can come later in the same place.

Requests carry no cookies or credentials, and follow redirects.

## Still to do

- Extracting other formats, such as PDFs, archives and office documents.
  Rather than more parsers in the server, an agent would hand those to another session whose agent runs commands in a sandbox with the programs for them, such as poppler, bsdtar and pandoc, downloading the file there, which costs nothing since the cache is shared.
  That needs the two things below.
- Hidden sessions that a tool call waits on, as a general way to hand work to another agent and use its answer, such as asking a small model a question about a long page, or extracting a PDF.
  The call would wait until the other session's agent ends a reply with no calls and return that reply; the session's id would be made from the call's, so a call run again after a crash would find it and keep waiting.
  Hidden sessions would be left out of the sessions list and of `list_sessions` by default, and the call would link to the session so the user can look at it.
  A waiting caller would give its slot up as it does for a session answering its message, stopping the caller would stop the session it waits on, and a message from that session to the caller would be refused, since the caller can't answer it until the session it waits on is done.
  [Messaging](messaging.md#answers-come-back-as-messages) turned down a tool that waits, for the cycles it allows; this is where that would be revisited.
- Environments for templates: a template naming a Nix package set to add to its sandbox's base environment, so an extracting agent gets its programs without every sandbox having them.
- Showing a download's progress while it runs, once tools can write their details while they run.
- Serving downloads to clients, so the user can open what an agent fetched.
- Evicting old downloads, by age or by the space they take.
- Limiting which hosts a template can fetch from, as [above](#reaching-any-url), and refusing private and loopback addresses, checked after resolving each host and at every redirect, until then.
