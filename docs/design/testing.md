# Testing

The project is developed mostly by agents, so tests are how a change is known to work, and how the agent making it sees what it did.

## Feature tests over unit tests

Behaviour is tested end to end, through the same interface a user's client uses, with every feature covered.
A test that needs to reach past that interface is a sign the interface is missing something.

Unit tests are kept to code whose cases are too many or too fine to reach from outside, such as a parser.

## Seeing the UI

The UI is tested with snapshots: its rendered output is committed as text, so a diff shows the agent and the reviewer what changed on screen.
The terminal client's snapshots are its screen, and the web UI's are its components rendered to HTML.
What only a browser shows, such as the WebAssembly bundle loading and the page reconnecting, is covered by a browser test that drives the built UI in headless Chromium.
A changed snapshot is reviewed like any other change, not accepted blindly.

## Hermetic and deterministic

Tests run in the Nix sandbox as part of `nix flake check`, which has no network.
Models are faked in tests, scripted by each test for the responses it needs.
Time, identifiers and randomness can be supplied by a test, so output is the same on every run and snapshots stay stable.
