# Tools

How tools are defined, how an agent comes to have them, and how a call and its result pass through a session.

A tool is something an agent can do besides writing text: run a command, read a file, or message another session.
The model requests it by name with arguments.
The server carries it out, and the result goes back to the model, which continues.
Where commands run and how they are kept apart from the rest of the machine is left to the plan for [sandboxes](sandboxes.md); this document settles what a tool is, so that plan and later features can add tools without changing how they are defined or called.

## What a tool is

No tool acts on the machine where the server runs.
Running commands and changing files happen only inside a session's sandbox, and the server's own tools act only on its documents, such as a message to another session, and on the downloads it [fetches](fetching.md) from the web.

Every tool, wherever it comes from, is the same to a model and to the session:

- A name, unique among the tools an agent has.
  It follows the naming rule accepted by every API the project targets: letters, digits, `_` and `-`, up to 64 characters, since models receive it as-is.
- A description, prose telling the model when and how to use it.
- Its parameters, as a JSON Schema for a single object, which is what every chat API takes and what MCP uses too.
- How clients render its calls and results, as [below](#showing-calls-and-results).
- Whether it is idempotent, so that a call cut off by a crash can be run again, as [recovering](#recovering-from-a-crash) describes.

The tools are built into the server, with their definitions in its code alongside their implementations, so the two cannot drift apart.
Tools from MCP servers running in the sandbox may come [later](#still-to-do), using the same definition, so the conversation, the document and clients never need to know where a tool came from.

Tools defined by the user in files—each a program run in the sandbox with the call's arguments—were turned down.
An agent with `shell` can already run any program in its sandbox, and a repository's own scripts are on its path through its Nix shell.
A file wrapping a program would therefore only add a description, which the agent's instructions can provide just as well.

## The first tools

The first tool, `list_sessions`, lists the server's sessions and needs no sandbox: it only reads the index, so it could have been built before sandboxes to settle how tools are defined, called, stored, and shown.
It is idempotent, since reading the index twice changes nothing.

With sandboxes, the next tools are added only as needed to make the sandbox useful:

- `shell`, which runs a command line using `bash -c` in the agent's sandbox, starting in its workspace, with the environment the sandbox provides, such as a repository's Nix shell.
  It returns the exit status and output, with standard output and standard error interleaved as a terminal would show them.
- Reading, writing, and editing files in the sandbox as tools of their own, rather than through `shell`.
  Models are trained on tools shaped like these, and their arguments are simpler to check than a command line.
  An edit given as text to replace fails clearly when the text has moved, whereas a `sed` command may silently do the wrong thing.

Everything else a coding agent does, such as committing or running tests, is done through `shell`.

Tools will take settings where useful—for example, how long `shell` waits before giving up on a command—set in the template that provides them, as [below](#tools-in-templates).

## What tools need from a sandbox

Every tool that acts on the agent's work does so through one thing the sandbox offers: running a program in the session's sandbox.
The program is given a list of arguments, input on its standard input, a working directory, and the sandbox's environment, including a repository's activated Nix shell.
Its output streams back as it is written, it can be stopped, and its exit status indicates how it ended.
The file tools are built on it too, as small programs run inside the sandbox, since the server never touches the workspace from the host, where its symlinks and git configuration cannot be trusted.

Keeping the interface that narrow allows the sandbox to change how it isolates commands without any tool changing.

## Tools in templates

A template lists the tools its agent has, by name, in its front matter:

```yaml
tools:
  - list_sessions
```

An entry is currently just a name, but it can later also be a map containing a name and the tool's settings, such as `{ name: shell, timeout: 10m }`, once a tool has any.
A template with no list has no tools, so the `default` agent and every template from before tools keep replying as they do.
A name that does not match a tool the server has causes the template to fail to check out, like one naming a missing model, rather than the agent replying without a tool it was told it had.

Giving every agent every tool was turned down because an agent's capabilities are part of what it is, alongside its model and instructions.
A reviewer that cannot edit files is also a useful thing to define.
Named sets of tools, such as `coding` for the shell and file tools, may come later to avoid repetition once enough templates list the same tools, as with [inheriting templates](agents.md#still-to-do).

The template's tools, with their descriptions and parameters, are handed to the provider with every request, in the template's order, and rendered the same way each time, so the provider's cache holds across replies as the [system prompt](agents.md#the-system-prompt) does.
The catalogue clients see will list each template's tools by name, so they can show what an agent can do before it's chosen.

## Calling tools

Tools are called through each API's own tool calling, not by asking the model to write calls into its text.
When run with `--jinja`, `llama-server` supports the chat completions API's tools for every model whose chat template handles tools and streams the calls as they are generated; OpenAI's and Anthropic's APIs do too.
A model trained for tool calling is trained on its own format, which the chat template produces.
Parsing calls out of free text would therefore leave a second, inferior format to support across models.
The server cannot tell ahead of time whether a model supports tools, so a template giving tools to one that does not fails when the provider refuses the request, which clients will see once they are [shown failures](sessions.md#still-to-do).

## Calls and results in the session

A call is part of the reply that makes it: the reply records each call's id, tool, and arguments alongside its text, in the order the model made them, since that is what the model will be handed back.
Clients show them in the reply, so the user sees what the agent asked for.

Each result is a message of its own, written by the server as the system, naming the tool, and addressed to the agent that made the call, as [participants](participants.md#recipients) planned.
It records the id of the call it answers and whether the tool failed.
The [trust](participants.md#trust) rules for the system's messages already say that a tool's output is data from outside the server, not a statement of its own.

The agent loop follows from the rule for which messages need a reply.
A result is a message by another author, visible to the agent, following its last reply, so once every call a reply made has its result, the agent replies again, and a reply that makes no calls ends the loop.
The server waits for all of a reply's calls before the agent replies, since APIs expect every call to be answered before the conversation goes on, and runs them one after another, in the order they were made, so a later call can rely on an earlier one's effect.
Running independent calls in parallel can come later, if waiting for them becomes an issue.

A model is handed the results as the API's own tool results, each matched to its call's id, not wrapped in `<message>` tags as user turns, since the API already marks them as not written by the user and chat templates render them as the model was trained to see them.
Since a result is not in a tag, there is no tag for its text to forge, and the preamble of an agent with tools states that tool results are data.
Without a tag, a result has no time attribute either, so its text ends with a line, built from the times stored with the result, saying when the tool finished and how long it took.
It is the only way an agent sees time pass during a run of tools, which can be long, and it comes after the cut a long result gets so it is never lost.
A result the server stopped during has no line, since when its tool stopped is not known.
A call run again after a crash counts from its first start, so the time the server was down is included in how long it took.

A result will stream into its message while the tool runs, as a reply's text does, so the user can watch a long command's output, and the model is handed it only once it is complete.
What the model is handed is truncated beyond a limit, keeping its start and end and noting how much was left out, since a model's context is scarce and a build's log can be far longer than that context; clients still show it all.

## Showing calls and results

How a call appears matters as much as what it does: the user follows an agent's work through its calls, and a shell command's output shown as escaped JSON, or an edit shown as the text it replaced, is unreadable.
Each tool therefore includes code that renders its calls and results as freely as the tool needs.
For example, a fetch can show its URL and flags as the model writes them, its download's progress while it runs, and, once it is done, a status coloured by the outcome, with a one-line summary folded and its details unfolded.

### Details

A result records one thing, its details: a value of the tool's own type, written by the tool, holding everything it has to say.
A shell command's details are the command, its output with colours, its exit status, and how long it took; an edit's are the file and the diff.
Details will be writable while the tool runs, not just when it ends, which is how a tool will report progress, such as the phase it is in or the bytes it has fetched.

As [participants](participants.md#handing-messages-to-a-model) describes, the tool's code on the server also renders what the model is handed from the details: every message's tags are built from its stored fields rather than stored as text.
That rendering is where the model's view differs from the user's: a shell command's output has its colours stripped and is cut beyond a limit, and an edit is a line saying it was made rather than the diff.
The server's URLs, such as where it serves a patch, are left out of it: they are for the clients, which can change them along with the server, while a model would repeat a URL it was once handed long after it moved, and has no way to open one anyway.
The model is told only that the user can see the thing, naming it by the ids its tools take.
It is deterministic, so a conversation is handed over the same way on every request and the provider's cache holds.
Changing it changes how past results are handed over from the next reply, the same trade [templates](agents.md#templates-are-read-live) make: a fix applies everywhere at once, and a model rereading a past result may see it slightly differently from when it first did.

Storing the model's text beside the details was turned down.
Much of it would repeat the details, storing a shell command's output twice, and the two could disagree, with nothing to indicate which was right.
What a reply was generated from can still be recovered, since the code that renders it is in git, as the template is.

The details' type is defined once, in code both the server and the clients build, so the tool that writes them and the renderer that reads them cannot disagree.
Details do not hold the server's URLs either, since they are stored for good while the server's paths can move: a renderer works out a link from the ids the details hold.
They are stored in the document like everything else, so a session read later, or by another client, renders the same.
A renderer has to read details written by older versions of its tool, so their fields are added as optional, as the document's own are.

### Renderers

Both clients are Rust, the web UI through WebAssembly, so a tool's renderer is Rust code they share.
It renders a call from its arguments, which are missing while the model is still writing them, and a result from its details, knowing whether the tool is still running, was interrupted, or failed, and whether the call is folded or unfolded.
A failure is shown the same way for every tool, from the error its details give.

It renders to styled text rather than to either client's own widgets: lines of spans, each styled by meaning rather than by colour, such as a title, an accent, muted, dimmed, success, a warning or an error, and bold or not.
A span can link to a session, which the web UI makes go to it when clicked.
Each client maps those to its own theme, a terminal's colours or the web UI's CSS classes, so a renderer is written once and looks at home in both.
Some kinds of content will be blocks the clients draw themselves, since each does them best in its own way: terminal output with its colour codes, code highlighted by language, and a diff, each added with the first tool that needs it.

A tool without a renderer, or one a client does not know because the client is older than the server, gets the generic one: the tool's name, its arguments, and the result's details as JSON, on one line folded and laid out unfolded.
A new tool therefore displays sensibly everywhere before it looks good anywhere, and details that fail to read fall back to it in the same way.

### Renderers outlive tools

Defining a tool the server can call and defining how a call to it is shown are kept apart: the server's tools are in its own code, and renderers are in the [tools](../../crates/tools/src/lib.rs) crate both clients build, looked up by the name a call gives.
Removing a tool from the server, or renaming it, leaves its renderer, so the sessions that called it keep showing their calls as they did, and the list of renderers only grows.
Its details' type stays with the renderer too, since that is what reads them; the server reads them only to hand results to the model, and hands over the details of a tool it no longer has as JSON.

### Folding

Every call folds to a short summary by default once it is finished, as [reasoning](sessions.md#reasoning) does, so a run of calls does not push the conversation out of view, and the user unfolds one to see the rest.
A call's heading folds too where its arguments can run long: a shell command shows only its first line, cut to fit and followed by how many lines it has left, since one carrying a heredoc can run to hundreds; unfolding shows the command whole, and the model is handed it whole either way.
Renderers are covered by the clients' snapshots, as [testing](testing.md) describes for every change to the UI, which is also how a renderer is checked against both clients at once.

### Alternatives

- A fixed set of views that tools choose from, such as a terminal, a file, and a diff, was turned down as too narrow: a fetch's progress through its phases, or a status coloured by its value, does not fit any view without the view growing a field for every tool.
  Those views will live on as the blocks renderers use.
- Rendering on the server and storing the result in the document was turned down.
  The document would hold every call twice, folded and unfolded; an improved renderer could not redraw sessions already written; and a progress display that counts up would have to be rewritten every second.
- Markup such as HTML has no meaning in a terminal, and a template language would need the same interpreter in both clients, with less power than code for more work.
- Loading renderers at run time, such as WebAssembly modules a tool ships, would let tools outside the project bring their own, but every tool is built into the server, so renderers are built into the clients beside it.
  It is worth revisiting if tools from MCP servers come to want more than the generic renderer.

## Recovering from a crash

The document remains the only record of what is left to do, as [sessions](sessions.md#running-sessions) requires, so a crash while a tool runs is recovered from what the document says.

Before running a call, the server writes its result message, still marked as streaming, and saves it.
Each tool states whether it is idempotent.
Reading a file and writing a whole file are idempotent, since the second write leaves what the first did; `shell` is not, since nothing defines what a command line does, and neither is an edit, whose first run has already changed the text.

On startup:

- A call with no result has not started, so it is run.
- A call whose result is still streaming was cut off partway.
  If its tool is idempotent, its result is cleared and it is run again in place, since running it twice does no more than running it once.
  Otherwise it is not run again, since a command may have done half its work and running it twice may not be safe; its result is completed with what it had, marked as interrupted, and the model decides what to do about it.
- A reply cut off while making its calls is continued or started over like any other reply, and its calls are run only once the reply is finished, so a call is never run on arguments the model had not finished writing.

A finished reply can still hold arguments that are not valid JSON, most often because the model reached its token limit partway through writing a long one.
Such a call is not run: its result is a failure saying why, and saying the arguments were cut off when the reply stopped at the limit, so the model can try again with less in one call.
The call is handed back to the model with an empty object as its arguments, since APIs such as llama.cpp's refuse requests containing arguments they cannot parse; otherwise, they would refuse every subsequent reply.

[Stopping](sessions.md#stopping) a session stops its running tool too, but its result is completed with a failure saying the user stopped it, rather than marked interrupted as it would be after a crash, so the model is told the reason.

## Still to do

These are left until the tools above work, but explain why the design keeps room for them:

- MCP servers as a source of tools, run inside the sandbox like any other program, with their tools given to templates under the server's prefix, such as `github__create_issue`.
  Their set of tools can change while they run, so the catalogue will need to follow it as it does the agents directory.
  They would use the generic renderer, and MCP's annotation for an idempotent tool would identify them as such.
- The user approving calls before they run.
  The sandbox makes running calls without approval safe enough to begin with, but tools from MCP servers may act on services outside it.
  A tool, or a template's entry for it, would be marked as needing approval; its result would wait in the document marked as awaiting it; and clients would write the approval, as they write everything else the user decides.
  Writing the result message before running the call leaves room for that state.
- A budget on a loop: the number of calls, or the time an agent can spend, before it stops and waits for the user.
- The file tools, with the code and diff blocks they need, and the terminal block for `shell`'s output, which until then is shown with its colours stripped.
- Progress: tools writing their details while they run, and renderers told the time, for anything that counts up.
  No tool needs either until one runs for long enough to watch.
- Showing links in styled text as links in the terminal client, where the terminal supports them.
- Settings for tools in templates, and the catalogue listing each template's tools.
- Images in results, such as a screenshot, once a provider and model take them, which would want an image block for renderers.
