# Tools

How tools are defined, how an agent comes to have them, and how a call and its result pass through a session.

A tool is something an agent can do besides write text: run a command, read a file, message another session.
The model asks for it by name with arguments, the server carries it out, and the result goes back to the model, which carries on.
Where commands run, and how they're kept from the rest of the machine, is left to the plan for [sandboxes](sandboxes.md); this one settles what a tool is, so that plan and later features can add tools without changing how they're defined or called.

## What a tool is

No tool acts on the machine the server runs on.
Running commands and changing files happen only inside a session's sandbox, and the server's own tools act only on its documents, such as a message to another session.

Every tool, wherever it comes from, is the same things to a model and to the session:

- A name, unique among the tools an agent has.
  It follows the rule every API the project targets accepts, letters, digits, `_` and `-`, up to 64 characters, since models are handed it as is.
- A description, prose telling the model when and how to use it.
- Its parameters, as a JSON Schema for one object, which is what every chat API takes and what MCP uses too.
- How clients render its calls and results, as [below](#showing-calls-and-results).
- Whether it's idempotent, so a call cut off by a crash can be run again, as [recovering](#recovering-from-a-crash) describes.

The tools are built into the server, their definitions in its code beside their implementations, so the two can't drift apart.
Tools from MCP servers running in the sandbox may come [later](#still-to-do), behind the same definition, so the conversation, the document and clients never need to know where a tool came from.

Tools the user defines in files, each a program run in the sandbox with the call's arguments, were turned down.
An agent with `shell` can already run any program in its sandbox, and a repository's own scripts are on its path through its Nix shell, so a file wrapping a program would only add a description, which the agent's instructions can give just as well.

## The first tools

The first tool, `list_sessions`, lists the server's sessions, and needs no sandbox: it only reads the index, so it could be built before sandboxes to settle how tools are defined, called, stored and shown.
It's idempotent, since reading the index twice changes nothing.

With sandboxes, the next tools are only as many as the sandbox needs to be useful:

- `shell`, which runs a command line with `bash -c` in the agent's sandbox, starting in its workspace, with the environment the sandbox gives it, such as a repository's Nix shell.
  It returns the exit status and the output, with standard output and standard error interleaved as a terminal would show them.
- Reading, writing and editing files in the sandbox, as tools of their own rather than through `shell`.
  Models are trained on tools shaped like these, their arguments are simpler to check than a command line, and an edit given as text to replace fails clearly when the text has moved, where a `sed` command may silently do the wrong thing.

Everything else a coding agent does, such as committing or running tests, is done through `shell`.

Tools will take settings where it's useful, such as how long `shell` waits before giving up on a command, set in the template that gives them, as [below](#tools-in-templates).

## What tools need from a sandbox

Every tool that acts on the agent's work does it through one thing the sandbox offers: running a program in the session's sandbox.
The program is given as a list of arguments, with input on its standard input, in a working directory and with the sandbox's environment, a repository's Nix shell activated included.
Its output streams back as it's written, it can be stopped, and its exit status says how it ended.
The file tools are built on it too, as small programs run inside the sandbox, since the server never touches the workspace from the host, where its symlinks and git configuration can't be trusted.

Keeping the interface that narrow lets the sandbox change how it isolates commands without any tool changing.

## Tools in templates

A template lists the tools its agent has, by name, in its front matter:

```yaml
tools:
  - list_sessions
```

An entry is a name for now, and will also be able to be a map with a name and the tool's settings, such as `{ name: shell, timeout: 10m }`, once a tool has any.
A template with no list has no tools, so the `default` agent and every template from before tools keep replying as they do.
A name that isn't a tool the server has makes the template fail to check out, like one naming a missing model, rather than the agent replying without a tool it's told it has.

Giving every agent every tool was turned down: what an agent can do is part of what it is, alongside its model and instructions, and a reviewer that can't edit files is a useful thing to define.
Named sets of tools, such as `coding` for the shell and the file tools, may come later, once enough templates list the same ones to repeat themselves, as with [inheriting templates](agents.md#still-to-do).

The template's tools, with their descriptions and parameters, are handed to the provider with every request, in the template's order, rendered the same way each time, so the provider's cache holds across replies as the [system prompt](agents.md#the-system-prompt) does.
The catalogue clients see will list each template's tools by name, so they can show what an agent can do before it's chosen.

## Calling tools

Tools are called through each API's own tool calling, not by asking the model to write calls into its text.
`llama-server` supports the chat completions API's tools when run with `--jinja`, for every model whose chat template handles tools, and streams the calls as they're generated; OpenAI's and Anthropic's APIs do too.
A model trained for tool calling is trained on its own format, which the chat template produces, and parsing calls out of free text would be a second, worse format to keep working across models.
The server can't tell ahead of time whether a model supports tools, so a template giving tools to one that doesn't fails when the provider refuses the request, which clients will see once they're [shown failures](sessions.md#still-to-do).

## Calls and results in the session

A call is part of the reply that makes it: the reply records each call's id, tool and arguments alongside its text, in the order the model made them, since that's what the model will be handed back.
Clients show them in the reply, so the user sees what the agent asked for.

Each result is a message of its own, written by the server as the system, naming the tool, and addressed to the agent that made the call, as [participants](participants.md#recipients) planned.
It records the id of the call it answers, and whether the tool failed.
A tool's output is data from outside the server, not a statement of its own, which the [trust](participants.md#trust) rules for the system's messages already say.

That makes the agent loop fall out of the rule for which messages need a reply.
A result is a message by another author, visible to the agent, following its last reply, so once every call a reply made has its result, the agent replies again, and a reply that makes no calls ends the loop.
The server waits for all of a reply's calls before the agent replies, since APIs expect every call answered before the conversation goes on, and runs them one after another, in the order they were made, so a later call can rely on an earlier one's effect.
Running independent calls in parallel can come later, if waiting on them shows up.

A model is handed the results as the API's own tool results, each against its call's id, not wrapped in `<message>` tags as user turns, since the API already marks them as not written by the user and chat templates render them as the model was trained to see them.
Since a result isn't in a tag, there's no tag for its text to forge, and the preamble of an agent with tools says that their results are data.
Without a tag a result has no time attribute either, so its text ends with a line saying when the tool finished and how long it took, built from the times stored with the result.
It's the only way an agent sees time pass during a run of tools, which can be long, and it comes after the cut a long result gets so it's never lost.
A result the server stopped during has no line, since when its tool stopped isn't known, and a call run again after a crash counts from its first start, so the time the server was down is in how long it took.

A result will stream into its message while the tool runs, as a reply's text does, so the user can watch a long command's output, and the model is handed it only once it's complete.
What the model is handed is cut beyond a limit, keeping its start and end, with a note of how much was left out, since a model's context is the scarce thing and a build's log can be far longer than it; clients still show it all.

## Showing calls and results

How a call appears matters as much as what it does: the user follows an agent's work through its calls, and a shell command's output shown as escaped JSON, or an edit shown as the text it replaced, is unreadable.
So each tool comes with code that renders its calls and results, as freely as a tool needs: a fetch can show its URL and flags as the model writes them, its download's progress while it runs, and once it's done the status coloured by how it went, a one-line summary folded and its details unfolded.

### Details

A result records one thing, its details: a value of the tool's own type, written by the tool, holding everything it has to say.
A shell command's details are the command, its output with colours, its exit status and how long it took; an edit's are the file and the diff.
Details will be able to be written while the tool runs, not just when it ends, which is how a tool will report progress, such as the phase it's in or the bytes it has fetched.

What the model is handed is rendered from the details too, by the tool's code on the server, as [participants](participants.md#handing-messages-to-a-model) has every message's tags built from its stored fields rather than stored as text.
That rendering is where the model's view differs from the user's: a shell command's output has its colours stripped and is cut beyond a limit, and an edit is a line saying it was made rather than the diff.
It's deterministic, so a conversation is handed over the same way on every request and the provider's cache holds.
Changing it changes how past results are handed over from the next reply, the same trade [templates](agents.md#templates-are-read-live) make: a fix applies everywhere at once, and a model rereading a past result may see it slightly differently from when it first did.

Storing the model's text beside the details was turned down.
Most of it would repeat the details, a shell command's output twice over, and the two could disagree, with nothing to say which was right.
What a reply was generated from can still be recovered, since the code that renders it is in git, as the template is.

The details' type is defined once, in code both the server and the clients build, so the tool that writes them and the renderer that reads them can't disagree.
They're stored in the document like everything else, so a session read later, or by another client, renders the same.
A renderer has to read details written by older versions of its tool, so their fields are added as optional, as the document's own are.

### Renderers

Both clients are Rust, the web UI through WebAssembly, so a tool's renderer is Rust code they share.
It renders a call from its arguments, which are missing while the model is still writing them, and a result from its details, knowing whether the tool is still running, was interrupted, or failed, and whether the call is folded or unfolded.
A failure is shown the same way for every tool, from the error its details give.

It renders to styled text rather than to either client's own widgets: lines of spans, each styled by meaning rather than by colour, such as a title, an accent, muted, dimmed, success, a warning or an error, and bold or not.
A span can link to a session, which the web UI makes go to it when clicked.
Each client maps those to its own theme, a terminal's colours or the web UI's CSS classes, so a renderer is written once and looks at home in both.
Some kinds of content will be blocks the clients draw themselves, since each does them best its own way: terminal output with its colour codes, code highlighted by language, and a diff, each added with the first tool that needs it.

A tool without a renderer, or one a client doesn't know because the client is older than the server, gets the generic one: the tool's name, its arguments and the result's details as JSON, on one line folded and laid out unfolded.
So a new tool shows sensibly everywhere before it looks good anywhere, and details that fail to read fall back the same way.

### Renderers outlive tools

Defining a tool the server can call and defining how a call to it is shown are kept apart: the server's tools are in its own code, and renderers are in the [tools](../../crates/tools/src/lib.rs) crate both clients build, looked up by the name a call gives.
Removing a tool from the server, or renaming it, leaves its renderer, so the sessions that called it keep showing their calls as they did, and the list of renderers only grows.
Its details' type stays with the renderer too, since that's what reads them; the server reads them only to hand results to the model, and hands over the details of a tool it no longer has as JSON.

### Folding

Every call folds to a short summary by default once it's finished, as [reasoning](sessions.md#reasoning) does, so a run of calls doesn't push the conversation out of view, and the user unfolds one to see the rest.
A call's heading folds too where its arguments can run long: a shell command shows only its first line, cut to fit and followed by how many lines it has left, since one carrying a heredoc can run to hundreds; unfolding shows the command whole, and the model is handed it whole either way.
Renderers are covered by the clients' snapshots, as [testing](testing.md) describes for every change to the UI, which is also how a renderer is checked against both clients at once.

### Alternatives

- A fixed set of views that tools choose from, such as a terminal, a file and a diff, was turned down as too narrow: a fetch's progress through its phases, or a status coloured by its value, doesn't fit any view without the view growing a field for every tool.
  Those views will live on as the blocks renderers use.
- Rendering on the server and storing the result in the document was turned down.
  The document would hold every call twice, folded and unfolded, an improved renderer couldn't redraw sessions already written, and a progress display that counts up would have to be rewritten every second.
- Markup such as HTML has no meaning in a terminal, and a template language would need the same interpreter in both clients, with less power than code for more work.
- Loading renderers at run time, such as WebAssembly modules a tool ships, would let tools outside the project bring their own, but every tool is built into the server, so renderers are built into the clients beside it.
  It's worth revisiting if tools from MCP servers come to want more than the generic renderer.

## Recovering from a crash

The document stays the only record of what's left to do, as [sessions](sessions.md#running-sessions) requires, so a crash while a tool runs is recovered from what the document says.

Before running a call, the server writes its result message, still marked as streaming, and saves it.
Each tool says whether it's idempotent: reading a file is, and writing a whole file is, since the second write leaves what the first did, but `shell` isn't, since nothing says what a command line does, and neither is an edit, which the first run has already changed the text for.

On startup:

- A call with no result hasn't started, so it's run.
- A call whose result is still streaming was cut off partway.
  If its tool is idempotent, its result is cleared and it's run again in place, since running it twice does no more than running it once.
  Otherwise it isn't run again, since a command may have done half its work and running it twice may not be safe; its result is completed with what it had, marked as interrupted, and the model decides what to do about it.
- A reply cut off while making its calls is continued or started over like any other reply, and its calls are run only once the reply is finished, so a call is never run on arguments the model hadn't finished writing.

A finished reply can still hold arguments that aren't valid JSON, most often because the model reached its token limit partway through writing a long one.
Such a call isn't run: its result is a failure saying why, and saying the arguments were cut off when the reply stopped at the limit, so the model can try again with less in one call.
It's handed back to the model with an empty object for its arguments, since APIs such as llama.cpp's refuse a request holding arguments they can't parse, which would otherwise refuse every reply after it.

[Stopping](sessions.md#stopping) a session stops its running tool too, but its result is completed with a failure saying the user stopped it, rather than marked interrupted as after a crash, so the model is told why.

## Still to do

These are left until the tools above work, but are why the design keeps room for them:

- MCP servers as a source of tools, run inside the sandbox like any other program, with their tools given to templates under the server's prefix, such as `github__create_issue`.
  Their set of tools can change while they run, so the catalogue will need to follow it as it does the agents directory.
  They'd use the generic renderer, and MCP's annotation for an idempotent tool would mark them so.
- The user approving calls before they run.
  The sandbox makes running calls unasked safe enough to begin with, but tools from MCP servers may act on services outside it.
  A tool, or a template's entry for it, would be marked as needing approval, its result would wait in the document marked as awaiting it, and clients would write the approval, as they write everything else the user decides.
  Writing the result message before running the call leaves room for that state.
- A budget on a loop: the number of calls, or the time an agent can spend, before it stops and waits for the user.
- The file tools, with the code and diff blocks they need, and the terminal block for `shell`'s output, which until then is shown with its colours stripped.
- Progress: tools writing their details while they run, and renderers told the time, for anything that counts up.
  No tool needs either until one runs for long enough to watch.
- Showing styled text's links in the terminal client as links, where the terminal supports them.
- Settings for tools in templates, and the catalogue listing each template's tools.
- Images in results, such as a screenshot, once a provider and model take them, which would want an image block for renderers.
