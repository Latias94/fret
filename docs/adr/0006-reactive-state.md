# ADR-0006: Settle Typed Bindings with Explicit Ownership and Secret Taint

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- Shared host values, mount-local state and component-owned drafts have different writers and lifetimes.
- Binding updates should follow declared dependencies so idle views remain idle.
- Optional controlled inputs and private values need precise, statically checked semantics.

## Decision Outcome

The frozen v1 component contract distinguishes `inout! value: T` (a required
writable connection), `inout value: T = default` (a controlled connection with
component-owned fallback storage), and `inout value: T` (an unbacked optional
relay). `<=>` binds a writable place. `<=>?` forwards optional channel
availability, and `is_provided(value)` establishes presence before an unbacked
read. A write intent follows its declared channel to the owning host or
component. [Host settlement ADR](0011-host-settled-edits.md)

Expressions and structural readers subscribe to their declared dependencies.
Settling changed values in dependency order stops propagation when a value is
unchanged. Host state and permissions belong to the host binding contract.
Component state and uncontrolled fallback slots live with their owning
instance. In the current runtime API, shared paths live in the host-owned
`DataStore`. A store flush settles changed computed paths and their readers.
A mount flush targets one mounted UI. Declarative event operations stage
local state changes before host actions are dispatched. See the frozen
[language specification](../fret-language-spec.md) for binding, flow and
lifecycle rules and [Core Contracts](../contracts.md) for current runtime
ownership.

An outer `Secret<T>` hides both its value and discriminant. `ContainsSecret(τ)`
retains public structure with tainted fields or elements. Branchless
projections and comparisons retain taint. Public branches, iteration, geometry,
localization, action occurrence, and writes use public data. The compiler
checks generic instantiations after type substitution, and the loader checks
binary types and taint independently. Secret text has proven extrinsic width,
a constant height bound, and clipping on both axes.

The typed compiler checks and the existing store and mount APIs are available.
Compiled-bundle settlement remains part of the runtime cutover. [Cutover plan](../plans/23-fret-v1-cutover.md)

## Consequences & Trade-offs

| Gains | Costs |
| --- | --- |
| Writers and lifetimes are explicit, dependency work is targeted, and secret-bearing values retain their information-flow boundary. | Optional relays require explicit presence checks, and hosts must settle writes addressed to host-owned state. |

## Considered Options

| Option | Outcome | Reason |
| --- | --- | --- |
| Typed channels and dependency-directed settlement | Chosen | Ownership, writability and privacy are represented in the type and binding contracts. |
| Unrestricted write-through bindings | Rejected | Multiple views could silently compete to mutate shared application state. |
| Poll all expressions each frame | Rejected | Unchanged and idle bindings would incur work without a dependency change. |
