# ADR-0003: One Declarative KDL v2 Source Model

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- Authored panels and skins need to ship as assets that hosts can load independently of the executable.
- Editors, validators, and runtime mounts need to agree on the meaning of tags, bindings, and module declarations.
- Reuse across packages requires explicit visibility and namespacing.

## Decision Outcome

Use KDL v2 `.fret` modules as the declarative source for authored UI. Modules
describe nodes, templates and slots, conditional and keyed composition, styles,
and bindings. The [language specification](../fret-language-spec.md) owns their syntax.

Imports compose modules; aliases qualify imported names. Templates and styles
are file-private by default and cross file boundaries through explicit exports.
Authors can declare host paths and actions with `extern` and `action`.

`fret-data` compiles and validates modules against the same schema used for
mounting. Tooling uses that schema and the module's declared host interface.
Built-in controls enter through `CONTROL_TAGS` and attach behavior through
`BaseRuntime`; custom tags extend the same model through registration.

The mounted blueprint owns its authored structure and bound properties. Hosts
update bound values through `DataStore` and attach Rust-owned content through
dedicated containers. See [Core Contracts](../contracts.md) for mount ownership.

## Consequences & Trade-offs

- **Gains**: One meaning for a module across authoring, validation, and deployment. Assets can be changed independently of host code.
- **Costs**: Authors learn a Fret-specific schema. New declarative capabilities must be represented consistently in that schema and its tooling.

## Considered Options

- **KDL v2 modules (Chosen)**: A single data model supports source distribution, validation, and retained mounting.
- **Rust builders or RSX as the primary source (Rejected)**: They integrate with Rust types directly but tie routine content changes to compiling host code.
- **HTML and CSS compatibility frontend (Rejected)**: Familiar syntax would introduce a second semantic model whose behavior would have to be reconciled with Fret's runtime.
