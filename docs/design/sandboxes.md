# Sandboxes

Where an agent does its work, and how that work is kept apart from everything else on the machine.

Agents run commands: editing files, building and testing code, using git.
What they read, such as a repository, a web page or a tool's output, can carry instructions, so any command an agent runs has to be assumed hostile.
A sandbox is the place those commands run, and it must not reach:

- The server's state: other sessions' documents, the configuration, and the credentials for providers.
- The user's own files, keys and credentials, or anything else on the machine that isn't handed to it.
- Other sessions' sandboxes, since sessions are independent, as the [goals](goals.md#scope) require.
- The network, until a policy says what it may reach.

The machine is the user's own and serves one user, so sharing the host's kernel is accepted for now; the design keeps room for a stronger boundary later.

## A sandbox per session

Each session gets one sandbox, shared by all its agents.
Agents in a session work on the same thing, and a reviewer needs to see what the coder wrote, so sandboxes per agent were turned down.
Sessions are independent, so their sandboxes are too.

A session doesn't start with a sandbox.
Many kinds of session never run a command, so a sandbox is created implicitly the first time one of the session's agents does, and a session that never does has none.
Anything later features set up in a sandbox, such as repositories cloned into it, happens then too, so choosing it for a session costs nothing until a command runs.

## Running commands

Every command starts a fresh sandboxed process over the session's workspace, and nothing runs in the sandbox between commands.
That matches how the server recovers, as [sessions](sessions.md#running-sessions) describes: the documents are the only record of what is left to do, and a restart stops a command where it is, exactly as a crash would, with nothing left running to reconnect to or clean up.
What lasts between commands is what a command writes to the workspace.

A long-lived shell in each sandbox, keeping its working directory, variables and background processes between commands, was turned down for now.
It would need reconnecting after a restart, and its state would be something the documents don't record.
It can come later, if the tools want something like a development server that keeps running.

Running a program is the whole interface [tools](tools.md#what-tools-need-from-a-sandbox) build on, and the one a different isolation mechanism would have to provide.
Its parts are there for the features that will use them: the `shell` tool wants standard error interleaved with standard output, as a terminal shows them, while moving git data in and out of a sandbox wants exact bytes on standard input and output, with standard error kept apart, and environment variables set per command, such as the agent's identity for git.

The file tools go through it too, as small programs run in the sandbox, rather than reading and writing the workspace from the host.
Anything in the workspace may have been written by a hostile command, such as a symbolic link pointing elsewhere on the host, or a git configuration that runs programs, so the server never runs anything on it outside the sandbox, and never reads paths in it from the host.
Whatever leaves the sandbox does so as a command's output, as bytes the server can check.

## How commands are isolated

Commands are run under [bubblewrap](https://github.com/containers/bubblewrap), started by the server, which uses unprivileged user namespaces.
It builds the sandbox's filesystem only from what it's told to bind, so nothing of the host is visible unless listed.
Commands in a sandbox can't create user namespaces of their own, since most of the kernel's privilege escalations are reached from one.
It needs no daemon and no privileges, works the same under the user and system instances of the server and in the Nix build sandbox the tests run in, is packaged in Nix, and is what Flatpak relies on.

A process inherits its parent's seccomp filters across every exec, so the [system unit's](../../systemd/system/fools-bar@.service) filters bind everything in the sandbox too, and its hardening is loosened where it would stop bubblewrap or the commands it runs; the unit's comments say where and why.
Some distributions restrict unprivileged user namespaces, such as Ubuntu through AppArmor, and there an install needs a profile that lets bubblewrap create them.

The base environment, the tools on every sandbox's path, is a set of Nix packages built with the server, so the sandbox needs nothing from the host but the read-only store.
The whole store is mounted because every user on the host can read it anyway.
Mounting just the closure of the base environment, and of whatever later features add, could come later, so the sandbox can't see what other store paths exist.

The other choices considered:

- Starting each sandbox as a transient systemd unit.
  It would keep the server's own filters, and give each sandbox its own cgroup for resource limits, but the system instance's dynamic user would need a polkit rule to start units, the server would talk to systemd over D-Bus, and it could only be tested in a NixOS VM.
  It is the path to take if resource limits, or keeping the server's own filters, come to matter more.
- Containers through Podman or Docker, turned down because they bring a daemon or a runtime of their own, and their images duplicate what Nix already provides.
- Virtual machines, turned down for now as slower to start and more to set up.
  They give a boundary that doesn't share the host's kernel, and the interface above is small enough for a VM, sharing the workspace and the store into it, to replace bubblewrap where that's wanted.

## Testing

Isolation is a feature, so it's tested from inside the sandbox, the way a hostile command would try it: a command checks that it can't see the server's state, the host's files, another session's workspace or the network, and that it can't write to the store.
bubblewrap can create its namespaces in the Nix build sandbox, so these tests run with everything else, as [testing](testing.md#hermetic-and-deterministic) requires.

The system unit's hardening isn't tested yet; a NixOS VM test could start the installed units and run a command through them.

## Still to do

- Repositories cloned into a sandbox, and commits pulled out of it, with each repository's Nix devshell activated for the commands run in it, which need planning of their own.
- Network access, with none at first.
  A proxy run by the server could later let a sandbox reach chosen hosts, such as package registries and documentation, and would see all of the sandbox's traffic, which matters because any way out is a way for what the sandbox can read to leave too.
- Resource limits on a sandbox's memory, processes and disk, through a cgroup of its own, by delegation to the server's unit or the transient units above.
  Until then a sandbox shares the server's cgroup, so a command using up its memory or processes can take the server, and every session, down with it.
- A stronger boundary, such as a VM, for agents that read a lot of untrusted content.
- Processes that keep running between commands.
- Streaming a command's output into its result while it runs, once tools' results stream.
- Deleting a sandbox with its session, once [sessions](sessions.md#still-to-do) can be deleted.
