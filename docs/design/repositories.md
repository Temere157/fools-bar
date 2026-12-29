# Repositories

How the code an agent works on gets into its sandbox, how the commits it makes get back out, and how a repository's own development environment is set up for the commands run in it.

A [sandbox](sandboxes.md) runs commands that have to be assumed hostile, and keeps them from the server's state, the user's files, other sessions and the network.
Repositories are the one thing that has to cross that boundary in both directions, so this plan is mostly about doing that without weakening it:

- Code comes in through the server, which fetches it with credentials the sandbox never sees.
- Commits go out as data the server checks, never as files or programs the host runs.
- A repository's Nix devshell is worked out where the sandbox can't influence it, and only its result is handed in.

## Adding repositories

A repository is added to a session by its URL, with the branch to start from, defaulting to the repository's default branch.
The user can add one from a client, when creating the session or later, and an agent can add one with a tool, so working on a new repository never means editing the configuration.
The session's list of repositories is part of its document, like its agents, so a restart or another client sees the same thing.

What happens next depends on whether the repository needs a credential:

- A public repository, one the server can fetch without any credential, is added straight away.
- A private repository needs the user's approval before the server fetches it with a credential, for that repository in that session.
  Until it's approved, the session lists it as waiting, and nothing of it is fetched or cloned in.
- Pushing to any repository needs the user's approval too, as [below](#getting-commits-to-the-user).

The server finds out which a repository is by fetching it anonymously first, and only asks for approval when that's refused for want of authentication.
How approval is asked for and given waits on the tools' approvals and on [notices](participants.md#still-to-do); remembering an approval for a repository across sessions may come later.

### Credentials

A credential belongs to an account on a forge, and a forge can have several: normally a machine user's account that agents work as, and sometimes the user's own, for a repository only they can reach or a push that has to come from them.
Credentials are still set up in the configuration file, but once for each account rather than for each repository, each under a name, with the URL prefix it covers:

```toml
[credentials.bot]
url = "https://github.com/"
token = "github-bot-token"
default = true

[credentials.me]
url = "https://github.com/"
token = "github-my-token"
```

The default credential for the longest matching prefix is the one used unless another is chosen; with no default, nothing is used without choosing.
Using any other credential, for a fetch or a push, is always chosen by the user, through the same approval, which names the account it'll act as; an agent can ask for one, but never use one by asking.
A session's repository records which credential it was approved with, so later fetches and pushes in that session use the same account.

Each is read from a file like a provider's API key, normally a systemd credential the unit loads, so it's never in the configuration, the environment or a command line, and nothing in a sandbox learns it.
It's an HTTPS token or an SSH key, whichever the URL needs.
Managing credentials from a client, rather than in the configuration and the unit, may come later, but would mean the server keeping secrets in its own state, which it doesn't yet.

### Which hosts

A sandbox has no network, so a URL an agent chooses for the server to fetch is a way out: the host, and the path, can carry anything the sandbox has read, to a server whoever wrote it controls.
So an agent can only add public repositories on hosts in a list, defaulting to the large forges such as GitHub, GitLab and Codeberg, where a fetch of a path nobody owns tells nobody anything; the configuration can change the list.
A repository on any other host needs the user's approval like a private one, and a URL the user adds from a client needs none.

Until credentials and approvals exist, the server fetches only `https://` URLs, and `file://` ones for repositories on the machine, which only a client can add.

## Mirrors

The server keeps a bare mirror of each repository in its state, one for each URL, shared by every session that lists it, and fetches into it from the external repository.
Everything else here reads from or writes to the mirror, so the external repository is reached in one place, by the server's own git.
A session only gets commits from a private repository's mirror once its own fetch has been approved, so sharing the mirror doesn't share the approval.

The server runs git on its mirrors with a configuration of its own: no system or user configuration, no hooks, and objects checked on every fetch.
A mirror is fetched when a session's repository is cloned in, and when newer commits are asked for, so a repository nobody is working on isn't fetched on a timer.

## A session's repositories

Listing a repository costs nothing until the sandbox exists.
On the sandbox's first command, the server fetches the mirror and clones each listed repository into a directory named for it at the top of the workspace, such as `/workspace/fools-bar`, so paths in a conversation mean the same in any session working on that repository.
A repository added after the sandbox exists is cloned in by the next command, once it's approved if it needs that.
One that can't be cloned records why in the session, for the user to see, and isn't tried again until it's added again, so a bad URL doesn't slow every command.
Two repositories with the same name get a suffix, as a second agent from the same template does.

### Telling agents

An agent can't work on a repository it doesn't know is there, and finding out by listing the workspace only works once a command has cloned it in, so the server tells the session's agents as each repository's state changes: when it's added, when it's cloned, and when it can't be.
Each is a notice from the server, posted once the server next looks at the session, so a clone's comes after the result of the command it was cloned for, saying the repository's name, URL and branch, the directory it is or will be in, and the commit it was cloned at or why it couldn't be, so an agent never needs an earlier notice to make sense of a later one.
They only inform, so they're marked as asking for no reply, and a repository the user adds to an idle session doesn't start the agent working; it's handed them with the rest of the conversation when something else does.
The state last told is recorded on the repository by the server, in the same change that posts the notice, so a notice is never posted twice and one added again is told afresh.
Sessions from before the notices record nothing told, so each is told once how every repository it has stands when a server with them first starts, which asks for no reply and so costs nothing.

A tool listing the session's repositories was turned down: the notices already put everything in the conversation where the agent will see it, without it having to think to ask, and a tool would only repeat them.
Putting the repositories in the system prompt was too, since they change during a session, which would change the prompt and lose the provider's cache.

### Passing them on

An agent handing a task to a session it creates usually wants that session working on the same code, so `create_session` can be asked to give the new session every repository of the caller's, from the same URL and branch and under the same names, beside any it's given by URL.
They're added as new repositories of the new session, cloned from the mirror by its own first command, so they start from their branch as it is then, not from the caller's base or its commits, which reach another session only as [exports](#exports).
A repository the caller couldn't clone is left out, since it would only fail again.
Inheriting gives the agent nothing it couldn't name by URL already, and each session's approvals, once they exist, stay its own, so a private repository the caller was approved to fetch waits for approval again in the new session.

### Cloning in

The server writes a [git bundle](https://git-scm.com/docs/git-bundle) of the starting branch from the mirror, hands it to a sandboxed git on its standard input to clone from, and records the commit it cloned as the session's base for that repository.
A bundle holds only objects and refs, so nothing of the mirror's configuration or of other sessions' commits goes in with it.
Mounting the mirror into the sandbox was turned down, since it holds every session's pulled commits.

The clone's remote is named `origin`, and its URL names the repository but leads nowhere the sandbox can reach, so a fetch or push the agent tries fails plainly rather than hanging.
Newer commits come in the same way when the user or a tool asks: the server fetches the mirror, writes a bundle of what's new since the base, and a sandboxed `git fetch` reads it into `origin`'s branches.
Merging or rebasing onto them is left to the agent, as it would be for a person.

### Authorship

Each agent commits as itself.
The server sets the author and committer for every command an agent runs, through git's environment variables, from templates in the configuration filled in with the agent's id within its session, as [participants](participants.md#agents-and-their-ids) names them, and the session's, so commits in a shared clone can be told apart.
By default the name is the agent's id and the address is under a reserved domain naming the session; a template can put them under the machine user's address instead, so a forge credits the commits to it.
Templates for trailers, such as one naming the session, are added to every commit by a hook defined in git's configuration through the command's environment, which runs beside the repository's own hooks rather than replacing them.
That's a convenience, not proof: anything in the sandbox can write any author it likes.
What can be trusted is which session a commit was pulled out of, which the server records, below.

## Pulling commits out

To pull commits out, a sandboxed `git bundle create` writes the branches wanted to its standard output, holding only the commits after the base.
The server takes that output as bytes, under a size limit, and fetches from it into the mirror, with git checking every object, and only the branch asked for, into a ref of the session's own, never the mirror's own branches.
Branch names are checked as git would check them before they're used in a ref.

Only a pack of objects and a list of refs cross the boundary, and git checks them as it would any fetch from a stranger.
The server's git runs in the mirror, with the server's configuration, so no hook, filter, attribute or setting the agent wrote runs on the host.
Running git on the host in the workspace, or reading the workspace's repository from the host, was turned down for that reason: a repository's configuration can name programs to run, and its files can be symbolic links to anywhere.

Commits are pulled out when asked for: by the user opening a branch's patch, and by an agent [exporting](#exports) a branch when it has work to hand over.
Pulling after every command was turned down: most commands don't commit, and an agent's half-finished history isn't worth keeping.

Sessions working on the same repository share its mirror's objects, so a sandbox that knows a commit's id could check whether another session's commit is there, or pull it out as its own; with ids that can't be guessed, that's accepted rather than keeping a mirror for each session.

Commits pulled out are still the agent's work, so nothing on the host checks them out, builds them or evaluates them.

## Getting commits to the user

### Patches

The simplest way to see a session's work is a patch: the server serves each branch of a session's repository as a `.patch` file, the commits after the session's base as `git format-patch` writes them, over the HTTP it already serves clients on.
Opening it pulls the branch out of the sandbox first, so it's always the sandbox's latest, and clients link to the patch of the branch checked out.
The user can read it in a browser or a client, or apply it to their own checkout with `git am`, and it needs no credential and no write access anywhere.
It's made by the server's git in the mirror, from objects it has already checked, with its own configuration, so nothing the agent wrote, such as an attribute naming a diff driver, runs on the host.
It stays available as a view of any branch once pushing exists.

### Exports

A branch's patch is always the sandbox's latest, which is what the user wants while watching the work, but not what anyone wants once the work is handed over: a link in a message would show whatever the agent did after sending it.
So an agent hands work on by exporting a branch, with a tool, which pulls it out and keeps its commits after the session's base under refs of the export's own in the mirror, the base beside the tip, so neither the branch moving nor the session's base moving later changes what it holds.
The session records each export, with the repository and branch it came from, its commits and a line from the agent saying what they do, and the server serves it as a patch of its own, which is the same every time it's opened.
Clients link that patch from the export's call, so the user can read or apply exactly what was handed over.

An export is named from the call that made it, like a message `send_message` posts, and its refs are only ever created, never moved, so a call run again after a crash, or an id a provider gives twice, finds the export it first made and keeps what that held.
A branch with nothing after the base isn't exported, since there'd be nothing to hand over.

An agent in another session brings an export in with another tool, naming the session and the export, as it names a session to message.
The server writes a bundle from the mirror of everything the export's tip needs that the importing session's base doesn't have, which a sandboxed `git fetch` reads into a ref under `refs/imports`, named for the session and the export, so exports from different sessions never share one.
So the commits keep their ids, the importing session needn't have started from the export's base, and an export of its own built on them later doesn't carry them twice.
Bringing them onto a branch is left to the agent, by cherry-picking or merging, as it is for newer commits from upstream; the tool's result says how.
Running it again fetches the same commits to the same ref, so it's idempotent too.

Applying the patch with `git am` was turned down for importing: it gives the commits new ids, and fails where a fetch can't, when the importing session's files have moved on.

An export can only be brought into a session with a repository cloned from the same URL, so the commits come from the mirror that session already reads from, and a private repository's commits only reach a session approved to fetch it.
A fork shares its upstream's mirror, as [pushing](#pushing) plans, so once forks are added the same way an export will cross between a fork and its upstream.
Any agent with the tool can bring in any session's export, as [messaging](messaging.md#which-sessions-can-be-reached) lets any agent reach any session; its commits are a peer's work, and bringing them in changes none of the session's branches or files.

### Pushing

The user reviews pulled commits by pushing them from the mirror to a repository on the forge, and opening a pull request there as they would for anyone's work.
An agent asks for a push with a tool, or the user starts one from a client, and every push waits for the user's approval, which shows the commits, where they're going and the account pushing them; pushing without asking is never given to an agent, at least at first.

Each of a session's repositories has a push target, one of:

- A fork, which is how most repositories take contributions.
  It's normally the machine user's fork, given by its URL when the repository is added or at the first push, with the account that owns it; branches go under the session's name, such as `<session>/<branch>`, so sessions sharing a fork don't overwrite each other.
- The upstream itself, for repositories the account can push to, with branches under a prefix for agents such as `agents/<session>/<branch>`.
  The prefix keeps agents off the branches people work on, and the forge's branch protection or rulesets can enforce it too.

The push target is part of the session's list, so the approval that sets it is asked once, and later pushes to the same place show only their commits.
A fork shares its upstream's mirror, as another remote in it whose branches are kept under refs of their own, so a session can also start from a branch in the fork, such as one with an open pull request, and pushing to it sends only what the fork lacks.
Creating a fork, and opening the pull request, need the forge's own API rather than git, so they're left to the user at first, and may come later as tools for each forge.

The other ways considered for getting the commits themselves:

- The user fetching from the mirror on disk.
  It needs no write credential, but a system instance keeps its state where only root can read it, and a path into the server's state becomes part of how it's used.
- The server serving its mirrors read-only over git's HTTP protocol, on the socket it already listens on.
  It keeps unreviewed work off the external repository, at the cost of a git server inside fools-bar, and may come later for repositories the user can't push to.

## Devshells

When a repository's flake has a devshell, every command run in that repository's directory runs in it, as direnv does for the user, so an agent has the repository's own tools without being told how to get them.

The server works out the devshell's environment outside the sandbox, with `nix print-dev-env` on the mirror at the session's base commit, using the host's Nix daemon to build or substitute what it needs.
The result is a script that sets the environment, which the server keeps for that repository, commit and system, and runs at the start of each command whose working directory is inside the repository.
Its store paths are already visible in the sandbox through the store, and the devshell's `shellHook`, being part of the script, runs in the sandbox, not on the host.

Evaluating the devshell inside the sandbox was turned down.
It would need the daemon's socket, which lets the sandbox add to the store and build fixed-output derivations, and those builds have network access, a way out for anything the sandbox can read.

For the same reason, the server evaluates only commits that came from the external repository, never one an agent wrote, and only for a repository the user added or approved.
A public repository an agent added could have been written by anyone, so its devshell waits for the user's approval, given with the same question as adding a private one would ask.
An agent that changes the devshell keeps the old one until its change is in the external repository and the session's base moves past it, or the user approves evaluating its commit; how that approval is asked for waits on the tools and on [notices](participants.md#still-to-do).
Until then, a command in a repository whose flake differs from the base's says so in its output, so the agent knows why its new tool isn't there.

A repository's `.envrc` is never run, since it's a script that would run on the host; only the flake's devshell for the host's system is used, and `shell.nix` can follow if a repository needs it.
The server needs to be allowed to use the daemon, so the system instance's dynamic user has to be among Nix's allowed users, though never its trusted users.

## What repositories need from sandboxes

Everything above goes through the sandbox's one interface, running a command, but it leans on parts of it that a shell tool alone wouldn't:

- Standard input and standard output as exact bytes, kept apart from standard error, with a size limit the caller chooses, since bundles go both ways through them.
  What the [tools](tools.md#what-tools-need-from-a-sandbox) plan cuts down for the model is the shell tool's view of the output, not the sandbox's.
- Environment variables set per command, for each agent's git identity.
- A script run before the command, chosen by the command's working directory, for the devshell.
- A hook when the sandbox is first created, so the repositories are cloned in before the command that created it runs.

## What repositories need from tools

- A tool for an agent to add a repository to its session by URL, which runs in the server.
- Tools for an agent to export its commits and import another session's, which run in the server and use the sandbox, unlike the shell and file tools that run in it.
- A tool, or a client action, to bring newer commits in.
- A tool for an agent to ask for a push.
- Approvals, which fetching a private repository, fetching from a host outside the list, pushing, and evaluating a devshell an agent added or changed all wait on.
  Until they exist, those happen only when the user starts them from a client.

## Order of work

Each step comes after the [sandbox](sandboxes.md) itself, and lands with its feature tests:

A first cut, working with public repositories and needing no credentials, is built: repositories added by URL from a client, cloned in by the next command, each branch pulled out as a patch, and branches exported by agents and imported into other sessions.
What's left:

1. Credentials in the configuration, private repositories the user adds from a client, and pushing pulled commits to a fork or to the upstream under the agents' prefix, started by the user.
2. Activating devshells.
3. Bringing newer commits into a sandbox.
4. The tool for agents to add repositories, and approvals for what needs them, once the tools have approvals.

## Testing

The external repository in a test is a local bare repository reached by a `file://` URL, so the tests stay hermetic as [testing](testing.md#hermetic-and-deterministic) requires.
Pulling commits out is tested the way a hostile agent would try it: a sandboxed command writes hooks, a git configuration naming programs, attributes with filters and symbolic links out of the workspace, commits, and is pulled out, and the test checks nothing ran on the host and nothing outside the session's refs changed.
Adding a repository is tested against a local server that refuses anonymous fetches, checking a private repository waits for approval and an agent can't reach a host outside the list.
A pulled branch's `.patch` is checked to apply with `git am` onto the base and give the same tree.
An export's patch is checked to stay the same after the branch is rewritten, and an import to bring the commits, with their ids, into sessions that started from the export's base, from a newer one, and from one that already has them.
A bundle that's too big, or holds a corrupt object, is turned away whole, and any refs in it but the branch asked for are left out.
Devshells are tested with a small flake whose devshell puts a marker on the path, checking it's there for commands in the repository and not outside it, and that a commit changing the flake doesn't change it.

## Still to do

- Submodules and Git LFS, which would need the server to fetch more than the repository itself.
- Repositories that aren't git.
- Creating forks and opening pull requests through each forge's API.
- Managing credentials from a client.
- Remembering approvals across sessions, for a repository or an owner.
- Deleting a session's refs in the mirrors with the session, once [sessions](sessions.md#still-to-do) can be deleted.
- Pruning mirrors no session lists any more.
