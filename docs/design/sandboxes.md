# Sandboxes

Where an agent does its work, and how that work is kept apart from everything else on the machine.

Agents run commands, such as editing files, building and testing code, and using Git.
Anything they read, such as a repository, a web page, or a tool's output, can contain instructions, so every command an agent runs must be assumed hostile.
A sandbox is where those commands run, and it must not have access to:

- The server's state: other sessions' documents, the configuration, and the credentials for providers.
- The user's own files, keys, and credentials, or anything else on the machine that has not been explicitly provided to it.
- Other sessions' sandboxes, since sessions are independent, as required by the [goals](goals.md#scope).
- The network, until a policy defines what it can access.

The machine belongs to the user and serves only one user, so sharing the host's kernel is accepted for now; the design leaves room for a stronger boundary later.

## A sandbox per session

Each session gets one sandbox, shared by all its agents.
Agents in a session work on the same task, and a reviewer needs to see what the coder wrote, so per-agent sandboxes were rejected.
Because sessions are independent, their sandboxes are independent as well.

A session does not start with a sandbox.
Many types of sessions never run a command, so a sandbox is created implicitly the first time an agent in the session runs one; a session that never runs a command has none.
Anything that later features set up in a sandbox, such as repositories cloned into it, is also set up at that time, so choosing it for a session costs nothing until a command runs.

## Running commands

Every command starts a fresh sandboxed process in the session's workspace, and nothing runs in the sandbox between commands.
This matches how the server recovers, as described in [sessions](sessions.md#running-sessions): the documents are the only record of what remains to be done, and a restart stops a command where it is, just as a crash would, leaving nothing running to reconnect to or clean up.
Only what a command writes to the workspace persists between commands.

A long-lived shell in each sandbox, which would keep its working directory, variables, and background processes between commands, was rejected for now.
It would need to be reconnected after a restart, and its state would not be recorded in the documents.
It could be introduced later if the tools need something like a continuously running development server.

Running a program is the entire interface on which [tools](tools.md#what-tools-need-from-a-sandbox) build and which any different isolation mechanism would have to provide.
Its components exist for the features that will use them.
The `shell` tool requires standard error to be interleaved with standard output, as a terminal displays them.
Moving Git data in and out of a sandbox requires exact bytes on standard input and output, with standard error kept separate.
Environment variables must also be set per command, such as the agent's identity for Git.

The file tools also go through it: small programs run in the sandbox rather than the host reading and writing the workspace directly.
Anything in the workspace may have been written by a hostile command, so it may contain a symbolic link pointing elsewhere on the host or a Git configuration that runs programs.
Therefore, the server never runs anything on it outside the sandbox and never reads paths in it from the host.
Everything that leaves the sandbox does so as a command's output: bytes that the server can check.

## How commands are isolated

The server starts [bubblewrap](https://github.com/containers/bubblewrap), which uses unprivileged user namespaces to run commands.
It builds the sandbox's filesystem only from the locations it is told to bind, so nothing from the host is visible unless explicitly listed.
Commands in a sandbox cannot create user namespaces of their own, because most of the kernel's privilege escalations are accessed through one.
It requires neither a daemon nor privileges, works the same under the server's user and system instances and in the Nix build sandbox used by the tests, is packaged in Nix, and is the mechanism Flatpak relies on.

A process inherits its parent's seccomp filters across every exec, so the [system unit's](../../systemd/system/fools-bar@.service) filters also apply to everything in the sandbox.
The unit's hardening is loosened wherever it would prevent bubblewrap or the commands it runs from working; the unit's comments explain where and why.
Some distributions, such as Ubuntu through AppArmor, restrict unprivileged user namespaces; in those cases, an installation needs a profile that lets bubblewrap create them.

The base environment (the tools on every sandbox's path) is a set of Nix packages built with the server, so the sandbox needs nothing from the host except the read-only store.
The entire store is mounted because every user on the host can read it anyway.
Mounting only the closure of the base environment and of whatever later features add could be done later, so the sandbox cannot see which other store paths exist.

The other options considered were:

- Starting each sandbox as a transient systemd unit.
  This would preserve the server's own filters and give each sandbox its own cgroup for resource limits.
  However, the system instance's dynamic user would need a polkit rule to start units, the server would talk to systemd over D-Bus, and it could only be tested in a NixOS VM.
  This is the path to take if resource limits or keeping the server's own filters become more important.
- Containers using Podman or Docker were rejected because they require a daemon or a runtime of their own, and their images duplicate what Nix already provides.
- Virtual machines, rejected for now because they are slower to start and require more setup.
  They provide a boundary that does not share the host's kernel, and the interface above is simple enough for a VM, sharing the workspace and store with it, to replace bubblewrap where desired.

## Testing

Isolation is a feature, so it is tested from inside the sandbox, in the way a hostile command would test it: a command checks that it cannot see the server's state, the host's files, another session's workspace, or the network, and that it cannot write to the store.
bubblewrap can create its namespaces in the Nix build sandbox, so these tests run with the rest of the test suite, as required by [testing](testing.md#hermetic-and-deterministic).

The system unit's hardening has not yet been tested; a NixOS VM test could start the installed units and run a command through them.

## Still to do

- The rest of [repositories](repositories.md): credentials, pushing commits out, and activation of each repository's Nix devshell for the commands run in it.
- Network access, with none initially.
  A proxy run by the server could later allow a sandbox to reach chosen hosts, such as package registries and documentation sites.
  It would see all of the sandbox's traffic, which matters because any way out is also a way for what the sandbox can read to leave the sandbox.
- Resource limits on a sandbox's memory, processes, and disk, through its own cgroup, by delegation to the server's unit or the transient units above.
  Until then, a sandbox shares the server's cgroup, so a command using up its memory or processes can take the server, and every session, down with it.
- A stronger boundary, such as a VM, for agents that read a large amount of untrusted content.
- Processes that keep running between commands.
- Streaming a command's output into its result while it runs, once tools support streaming results.
- Deleting a sandbox together with its session, once [sessions](sessions.md#still-to-do) can be deleted.
