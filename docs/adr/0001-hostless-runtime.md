# ADR-0001: Host-Owned Platform Services

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- Fret serves native windows, engine-owned surfaces, and headless tests with the same retained UI.
- The caller already owns the event loop, the application model, and the timing of input and presentation.
- Replaying an interaction requires explicit frame times and inputs, including the results of platform services.

## Decision Outcome

The host owns clocks, asset I/O, windows, event loops, clipboard services, and native
accessibility adapters. `fret-host` is an optional implementation of that boundary;
an engine or test harness can supply the same inputs through the public runtime APIs.
Dependencies point from hosts and adapters toward the hostless runtime.

The runtime owns retained UI state and consumes routed input, surface metrics, and
service results supplied by the caller. It emits actions and cues for the host to
handle and exposes retained semantics for platform adapters to project.

The host supplies frame time and advances motion once per `UiTree` per frame.
Presenting roots on the same tree share that tick; independent trees each receive
their own. Backends consume extracted draw data using caller-owned targets.
See [Core Contracts](../contracts.md) for frame scheduling and ownership.

## Consequences & Trade-offs

- **Gains**: Embedded, native, and headless hosts share UI behavior. Tests can replay frames using controlled time, input, and assets.
- **Costs**: Hosts coordinate input, frame order, service results, and output delivery. Native integration belongs in the shell or the embedding application.

## Considered Options

- **Injected runtime (Chosen)**: A shared runtime consumes explicit platform inputs while each host keeps its own presentation lifecycle.
- **Runtime-owned clock and I/O (Rejected)**: Ambient time and file access simplify initial setup but make replay and embeddable asset loading depend on the execution environment.
- **Engine plug-in as the runtime owner (Rejected)**: One engine could provide convenient defaults, but other hosts would inherit its lifecycle and dependencies.
