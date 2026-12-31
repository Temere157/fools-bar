# Repositories

This document explains how code gets into an agent's sandbox, how commits get back out, and how a repository's development environment is set up for commands run in it.

A [sandbox](sandboxes.md) runs commands that must be treated as hostile and keeps them isolated from the server's state, the user's files, other sessions, and the network.
Repositories are the one thing that must cross this boundary in both directions, so this plan is mostly about crossing it without weakening the boundary:

- Code enters through the server, which fetches it using credentials the sandbox never sees.
- Commits leave as data that the server checks, never as files or programs that the host runs.
- A repository's Nix devshell is evaluated where the sandbox cannot influence it, and only its result is passed in.

## Adding repositories

A repository is added to a session by its URL, along with the branch to start from, which defaults to the repository's default branch.
The user can add one from a client when creating the session or later, and an agent can add one with a tool, so working on a new repository never requires editing the configuration.
The session's list of repositories is part of its document, like its agents, so a restart or another client sees the same list.

What happens next depends on whether the repository needs a credential:

- A public repository, which the server can fetch without any credential, is added straight away.
- A private repository requires the user's approval before the server can fetch it with a credential, for that repository in that session.
  Until it is approved, the session lists it as waiting, and nothing of it is fetched or cloned in.
- Pushing to any repository also requires the user's approval, as [below](#getting-commits-to-the-user).

The server determines whether a repository is public or private by attempting an anonymous fetch first.
It asks for approval only when that fetch is refused for lack of authentication.
How approval is requested and granted depends on the tools' approvals and on [notices](participants.md#still-to-do); these approvals are meant to move onto [grants](grants.md), which would also remember one across sessions.

### Credentials

A credential belongs to an account on a forge, and a forge can have several accounts: normally a machine user's account that agents work as, and sometimes the user's own account, for a repository only they can access or a push that must come from them.
Credentials are still defined in the configuration file, but once per account rather than once per repository.
Each entry has a name and the URL prefix it covers:

```toml
[credentials.bot]
url = "https://github.com/"
token = "github-bot-token"
default = true

[credentials.me]
url = "https://github.com/"
token = "github-my-token"
```

Unless another credential is chosen, the server uses the default credential for the longest matching URL prefix.
If there is no default credential, no credential is used unless one is explicitly chosen.
For a fetch or push, any other credential must always be chosen by the user through the same approval process, which names the account it will act as.
An agent can request a credential, but requesting one does not authorize its use.
A session's repository record stores the credential with which it was approved, so later fetches and pushes in that session use the same account.

Each credential is read from a file, like a provider's API key; normally, it is a systemd credential loaded by the unit.
It therefore never appears in the configuration, environment, or a command line, and nothing in a sandbox can learn it.
It is either an HTTPS token or an SSH key, depending on what the URL requires.
Managing credentials from a client instead of in the configuration and unit may come later, but would require the server to keep secrets in its own state, which it does not yet do.

### Which hosts

Because a sandbox has no network, a URL chosen by an agent for the server to fetch is a potential way out: the host and path can carry anything the sandbox has read to a server controlled by whoever wrote the URL.
Therefore, an agent can add only public repositories on hosts in an allowlist.
The list defaults to large forges such as GitHub, GitLab, and Codeberg, where fetching a path owned by nobody reveals nothing; the configuration can change the list.
A repository on any other host requires the user's approval, just like a private repository, while a URL added by the user from a client requires none.

Until credentials and approvals are available, the server fetches only `https://` URLs and `file://` URLs for repositories on the machine.
Only a client can add the latter.

## Mirrors

The server keeps a bare mirror of each repository in its state, with one mirror per URL, shared by every session that lists the repository.
It fetches into the mirror from the external repository.
Everything else in this design reads from or writes to the mirror, so the external repository is accessed in one place, by the server's own git.
A session receives commits from a private repository's mirror only after its own fetch has been approved, so sharing a mirror does not share the approval.

The server runs git on its mirrors using its own configuration: no system or user configuration, no hooks, and object checks on every fetch.
The mirror is fetched when a session's repository is cloned and when newer commits are requested, so repositories that no one is working on are not fetched on a timer.

## A session's repositories

Listing a repository costs nothing until the sandbox exists.
On the sandbox's first command, the server fetches the mirror and clones each listed repository into a directory named for it at the top of the workspace, such as `/workspace/fools-bar`.
This ensures that paths in a conversation refer to the same location in any session working on that repository.
A repository added after the sandbox exists is cloned in by the next command, after approval if approval is required.
If a repository cannot be cloned, the reason is recorded in the session for the user to see.
It is not retried until the repository is added again, so a bad URL does not slow every command.
Two repositories with the same name receive a suffix, as does a second agent from the same template.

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

The server writes a [git bundle](https://git-scm.com/docs/git-bundle) of the starting branch from the mirror, passes it to a sandboxed git on standard input to clone from, and records the cloned commit as the session's base for that repository.
A bundle contains only objects and refs, so neither the mirror's configuration nor other sessions' commits are included.
Mounting the mirror into the sandbox was rejected because it contains every session's pulled commits.

The clone's remote is named `origin`, and its URL identifies the repository but points to a location the sandbox cannot reach.
A fetch or push attempted by the agent therefore fails plainly rather than hanging.
When the user or a tool requests newer commits, they arrive in the same way: the server fetches the mirror, writes a bundle of changes since the base, and a sandboxed `git fetch` reads it into `origin`'s branches.
Merging or rebasing onto them is left to the agent, just as it would be for a person.

### Authorship

Each agent commits under its own identity.
For every command an agent runs, the server sets the author and committer through git's environment variables.
It uses configuration templates filled in with the agent's ID within its session and the session's ID; [participants](participants.md#agents-and-their-ids) names these IDs.
This makes commits in a shared clone distinguishable.
By default, the name is the agent's ID and the address is under a reserved domain naming the session.
A template can instead place them under the machine user's address, so the forge credits the commits to it.
Templates for trailers, such as one naming the session, are added to every commit by a hook defined in git's configuration through the command's environment.
The hook runs alongside the repository's own hooks rather than replacing them.
This is a convenience, not proof: anything in the sandbox can set any author it likes.
What can be trusted is which session a commit was pulled from, which the server records, as described below.

## Pulling commits out

To pull commits out, a sandboxed `git bundle create` writes the desired branches to standard output, containing only commits after the base.
The server treats that output as bytes, subject to a size limit, and fetches from it into the mirror, with git checking every object.
Only the requested branch is fetched into a ref belonging to the session, never into the mirror's own branches.
Branch names are checked as git would check them before being used in a ref.

Only a pack of objects and a list of refs cross the boundary, and git checks them as it would for any fetch from a stranger.
The server's git runs in the mirror with the server's configuration, so no hook, filter, attribute, or setting written by the agent runs on the host.
Running git on the host in the workspace, or reading the workspace's repository from the host, was rejected for that reason: a repository's configuration can name programs to run, and its files can be symbolic links to anywhere.

Commits are pulled out when requested: by the user opening a branch's patch, and by an agent [exporting](#exports) a branch when it has work to hand over.
Pulling after every command was rejected: most commands do not commit, and an agent's half-finished history is not worth keeping.

Sessions working on the same repository share the mirror's objects.
A sandbox that knows a commit's ID could check whether another session's commit is there, or pull it out as its own.
Because IDs cannot be guessed, this is accepted rather than keeping a mirror for each session.

Commits pulled out remain the agent's work, so nothing on the host checks them out, builds them, or evaluates them.

## Getting commits to the user

### Patches

The simplest way to see a session's work is a patch.
The server serves each branch of a session's repository as a `.patch` file, containing the commits after the session's base as `git format-patch` writes them.
It serves these over the HTTP it already uses to serve clients.
Opening it first pulls the branch out of the sandbox, so it is always the sandbox's latest, and clients link to the patch of the branch checked out.
The user can read it in a browser or client, or apply it to their own checkout with `git am`.
It requires no credential and no write access anywhere.
The server's git creates it in the mirror from objects it has already checked, using its own configuration, so nothing written by the agent, such as an attribute naming a diff driver, runs on the host.
It remains available as a view of any branch once pushing exists.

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

The user reviews pulled commits by pushing them from the mirror to a repository on the forge and opening a pull request there, as they would for anyone else's work.
An agent requests a push with a tool, or the user starts one from a client.
Every push waits for the user's approval, which shows the commits, their destination, and the account pushing them.
An agent is never allowed to push without asking, at least at first.

Each of a session's repositories has one of the following push targets:

- A fork, which is how most repositories take contributions.
  It is normally the machine user's fork, with its URL supplied when the repository is added or at the first push, along with the account that owns it.
  Branches go under the session's name, such as `<session>/<branch>`, so sessions sharing a fork do not overwrite each other.
- The upstream itself, for repositories the account can push to, with branches under an agent prefix such as `agents/<session>/<branch>`.
  The prefix keeps agents off the branches people work on, and the forge's branch protection or rulesets can enforce it too.

The push target is part of the session's list, so the approval that sets it is requested once, and later pushes to the same place show only their commits.
A fork shares its upstream's mirror as another remote in it, whose branches are kept under refs of their own.
A session can therefore also start from a branch in the fork, such as one with an open pull request, and pushing to it sends only what the fork lacks.
Creating a fork and opening the pull request require the forge's own API rather than git, so they are left to the user initially and may come later as tools for each forge.

Other ways considered for getting the commits themselves:

- The user fetching from the mirror on disk.
  It needs no write credential, but a system instance keeps its state where only root can read it, and a path into the server's state becomes part of how it is used.
- The server serving its mirrors read-only over git's HTTP protocol, on the socket it already listens on.
  It keeps unreviewed work off the external repository, at the cost of a git server inside fools-bar, and may come later for repositories the user cannot push to.

## Devshells

When a repository's flake has a devshell, every command run in that repository's directory runs in it, as direnv does for the user, so an agent has the repository's own tools without being told how to obtain them.

The server calculates the devshell's environment outside the sandbox, using `nix print-dev-env` on the mirror at the session's base commit and the host's Nix daemon to build or substitute what it needs.
The result is a script that sets the environment.
The server keeps it for that repository, commit, and system, and runs it at the start of each command whose working directory is inside the repository.
Its store paths are already visible in the sandbox through the store, and the devshell's `shellHook`, being part of the script, runs in the sandbox, not on the host.

Evaluating the devshell inside the sandbox was rejected.
It would require the daemon's socket, which lets the sandbox add to the store and build fixed-output derivations.
Those builds have network access, providing a way out for anything the sandbox can read.

For the same reason, the server evaluates only commits that came from the external repository, never one written by an agent, and only for a repository the user added or approved.
A public repository added by an agent could have been written by anyone, so its devshell waits for the user's approval, given with the same question that adding a private repository would ask.
If an agent changes the devshell, it keeps the old one until the change is in the external repository and the session's base moves past it, or the user approves evaluating its commit.
How that approval is requested depends on the tools and on [notices](participants.md#still-to-do).
Until then, a command in a repository whose flake differs from the base's says so in its output, so the agent knows why its new tool is not there.

A repository's `.envrc` is never run, since it is a script that would run on the host.
Only the flake's devshell for the host's system is used, and `shell.nix` can follow if a repository needs it.
The server must be allowed to use the daemon, so the system instance's dynamic user must be among Nix's allowed users, though never its trusted users.

## What repositories need from sandboxes

Everything above goes through the sandbox's single interface, running a command, but it relies on parts of it that a shell tool alone would not:

- Standard input and standard output as exact bytes, kept separate from standard error, with a size limit chosen by the caller, since bundles go both ways through them.
  What the [tools](tools.md#what-tools-need-from-a-sandbox) plan cuts down for the model is the shell tool's view of the output, not the sandbox's.
- Environment variables set per command, for each agent's git identity.
- A script run before the command, chosen by the command's working directory, for the devshell.
- A hook when the sandbox is first created, so the repositories are cloned in before the command that created it runs.

## What repositories need from tools

- A tool for an agent to add a repository to its session by URL, which runs in the server.
- Tools for an agent to export its commits and import another session's, which run in the server and use the sandbox, unlike the shell and file tools that run in it.
- A tool, or a client action, to bring newer commits in.
- A tool for an agent to ask for a push.
- Approvals, on which fetching a private repository, fetching from a host outside the list, pushing, and evaluating a devshell added or changed by an agent all depend.
  Until they exist, those happen only when the user starts them from a client.

## Order of work

Each step comes after the [sandbox](sandboxes.md) itself and lands with its feature tests:

A first cut, working with public repositories and requiring no credentials, has been built: repositories are added by URL from a client, cloned in by the next command, each branch is pulled out as a patch, and branches are exported by agents and imported into other sessions.
What's left:

1. Credentials in the configuration, private repositories added by the user from a client, and user-started pushes of pulled commits to a fork or to the upstream under the agents' prefix.
2. Activating devshells.
3. Bringing newer commits into a sandbox.
4. The tool for agents to add repositories, and approvals for operations that need them, once the tools have their own approvals.

## Testing

The external repository in a test is a local bare repository reached by a `file://` URL, so the tests stay hermetic as [testing](testing.md#hermetic-and-deterministic) requires.
Pulling commits out is tested the way a hostile agent would try it: a sandboxed command writes hooks, a git configuration naming programs, attributes with filters, symbolic links out of the workspace, then commits, and its commits are pulled out.
The test checks that nothing ran on the host and that nothing outside the session's refs changed.
Adding a repository is tested against a local server that refuses anonymous fetches, checking that a private repository waits for approval and that an agent cannot reach a host outside the list.
A pulled branch's `.patch` is checked to apply with `git am` onto the base and produce the same tree.
An export's patch is checked to stay the same after the branch is rewritten, and an import to bring the commits, with their ids, into sessions that started from the export's base, from a newer one, and from one that already has them.
A bundle that is too big or contains a corrupt object is rejected as a whole, and any refs in it other than the requested branch are left out.
Devshells are tested with a small flake whose devshell puts a marker on the path.
The test checks that it is there for commands in the repository and not outside it, and that a commit changing the flake does not change it.

## Still to do

- Submodules and Git LFS, which would require the server to fetch more than the repository itself.
- Repositories that aren't git.
- Creating forks and opening pull requests through each forge's API.
- Managing credentials from a client.
- Remembering approvals across sessions, for a repository or an owner.
- Pruning mirrors that no session lists any more, and collecting the objects only a [deleted](sessions.md#deleting) session's refs held.
