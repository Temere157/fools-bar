# Testing

Because the project is developed mostly by agents, tests show that a change works and let the agent that made it verify what it did.

## Feature tests over unit tests

Every feature is tested end to end through the same interface that a user's client uses.
If a test needs to go beyond that interface, that is a sign the interface is missing something.

Unit tests are reserved for code with too many or too fine-grained cases to reach from outside, such as a parser.

## Seeing the UI

The UI is tested with snapshots.
Its rendered output is committed as text, so a diff shows the agent and reviewer what changed on screen.
The terminal client's snapshots capture its screen, while the web UI's snapshots capture its components rendered to HTML.
Behaviour visible only in a browser, such as the WebAssembly bundle loading and the page reconnecting, is covered by a browser test that drives the built UI in headless Chromium.
A changed snapshot is reviewed like any other change, rather than accepted blindly.

## Hermetic and deterministic

Tests run in the Nix sandbox as part of `nix flake check`, which has no network access.
Models are faked in tests, with each test scripting the responses it needs.
Tests can supply time, identifiers, and randomness, ensuring that output is the same on every run and snapshots remain stable.
