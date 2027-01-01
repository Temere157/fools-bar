# Grants

How the user decides what agents may do beyond their sandboxes, starting with which hosts they may fetch from, without being asked about every call.

An agent that fetches can carry anything it has read out of the sandbox in a URL, as [fetching](fetching.md#reaching-hosts) describes, so the user has to be the one who decides where it may reach.
Asking about every call would bury the user in prompts they would approve without reading, so the user answers about a resource and an action, such as fetching from `docs.rs`, and the answer holds for every call after it within the reach they choose.
Fetching is the first action to need this, and the model is meant to take others, such as pushing to a repository or calling a service, as kinds of resource and names of action, without changing how grants are stored, decided or shown.

## What a grant says

A grant is an effect on an action on a resource, held in a scope:

- The resource is of a kind: a domain, which is one host or a host and its subdomains; any public address, which matches every host; or an [MCP](mcp.md) server's tool, or every tool of a server.
  Further kinds, such as a repository or an account, are added as actions need them; a client shows a grant of a kind it doesn't know by its kind's name, so an older client can still list and remove it.
- The action is a name, such as `fetch`, so the same domain can be allowed for one action and not another.
- The effect is allow, deny, or ask.
  Denials are grants like any other, held in the same scopes, so the user can see and remove them in the same place.
  Ask exists so a narrower scope can undo a wider denial: without it, a session under an agent-wide denial could never ask the user again.
- The scope is one session, every agent of a template, or everywhere.
  A template's grants are for its agents wherever they are rather than for its sessions, since a session will be able to have several agents of different templates.

There is no configuration file of grants and no defaults: a new server asks about every fetch, and everything it knows comes from the user's answers.
A file of grants would be a second place to look for why something was allowed, and the answers the user gives already say the same thing.

## Deciding a call

The narrowest scope that has a grant matching the call decides it, so a session's own grants beat its agent's, which beat everyone's.
Within that scope, the most specific resource wins: the domain with the most labels, then a host before a host with its subdomains, and any public address last.
A tool of a server likewise wins over every tool of the server.
If two grants are as specific as each other, deny beats ask, which beats allow.
With no matching grant, or a winning grant of ask, the user is asked.

Whatever the grants say, fetches don't reach a private address, such as loopback, the local network or a cloud's metadata service, checked after resolving each host and on every redirect, since no answer the user gives about a name should reach the server's own machine through it.
Only a setting in the server's configuration lets them, for development against servers on the same machine, as [fetching](fetching.md#reaching-hosts) describes.

## Asking

A call that needs an answer writes a request into the grants document and waits, and the session shows as waiting for the user and gives up its [slot](sessions.md#sharing-a-providers-slots) until it is answered.
A request's id is made from its session, call and host, so a call run again after a crash finds its request rather than asking twice.
A redirect to another host is asked about as its own request, from the same call, while one back to a host already allowed in the call isn't asked about again.
Waiting on the user never holds up another session fetching the same URL.

Each request is answered with a choice of resource, an effect, and how far the answer reaches: just this once, this session, every agent like the one asking, or everywhere.
Once only answers the request; any other reach writes a grant in that scope, which settles the request and every other waiting on the same thing.
Requests are removed once settled, when their call finishes or is stopped, and when their session is deleted, along with its grants.

The client works out the choices, so the user picks rather than types:

- the host asked for, the host and its subdomains, and the registrable domain and its subdomains when that's different, so answering for `api.github.com` can cover `github.com` too;
- widening an existing grant, when the host is under a domain already allowed or denied without its subdomains, so the user changes the rule they have rather than adding another beside it;
- any public address.

Requests waiting on the same action and resource in several sessions are shown together, and one answer covers all of them.

### Asking ahead

The `request_access` tool lets an agent ask for several hosts at once, with a reason, before it needs them, so the user answers once at the start of a task rather than each time a fetch reaches a new host.
Its requests can't be answered just once, since there is no call for a one-off answer to cover, so an answer of once holds for the session.

## Seeing and changing grants

Both clients show a waiting request in the session it came from, with its choices, and list every waiting request together, so the user can answer them without opening each session.
A session's grants are summed up with its other details, and shown in full on their own screen, with the grants it inherits from wider scopes, each of which can be overridden in the session with any effect.
Grants held for a template's agents or everywhere have a separate screen, since changing one changes every session it covers, reached with the waiting requests from outside any session.
A fetch refused by a wider grant shows a button to ask again in that session, which writes an ask over it; one refused by the session's own grant doesn't, as that was the user's answer in the session, and is changed among the session's grants instead.

## Alternatives

- Asking about each call was turned down, as above: the prompts would come too often to be read.
- Grants as configuration, with a default list of allowed hosts, was turned down, as above.
- Approving tools rather than resources, as tools once planned, would ask once per tool and then allow it everything, or once per call; a resource is what the user can judge.

## Still to do

- Running a call again once the user asks to be asked again in its session, rather than leaving the agent to try again.
- Moving the [repositories](repositories.md#adding-repositories) approvals for private repositories, other hosts and pushing onto grants, as resources of their own kinds.
- Fetches through an HTTP proxy resolve hosts at the proxy, so the private address check sees only the URL's host there, not what it resolves to.
- Expiring grants, such as one allowing a host for an hour.
- A notification for a waiting request, for a user away from the client.
