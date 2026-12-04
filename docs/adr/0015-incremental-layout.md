# ADR-0015: Solve Incremental Layout Directly on the Retained Tree

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- Layout reads retained topology, resolved styles, intrinsic measurements, and
  host-supplied constraints. Those inputs may change independently.
- Paint, input, and semantics need consistent logical geometry, and a local
  change should incur work proportional to the dependencies it affects.

## Decision Outcome

Solve with Taffy against the retained tree's topology and layout inputs. The tree
owns the authoritative layout state and logical geometry for each retained node.
Layout results serve paint, hit testing, and semantic geometry.

The built-in `row`, `col`, `grid` and `spacer` tags supply defaults on one box.
A static `display: "contents"` group preserves its logical owner and splices
children into layout order. Only its children contribute boxes and hit geometry.
Resolve mixed-unit `Length::Calc` values against the property's layout basis.

Invalidate affected layout dependencies when structure, style, intrinsic size,
or constraints change; reuse valid results for unaffected work. Verify the
incremental solve against a clean-cache full solve for the same retained inputs
after representative mutations.

Reuse the geometry when projecting the same layout to multiple surfaces. Use
independent trees for simultaneous interactive views that need different layouts;
their mounts can still share host data. See [Core Contracts](../contracts.md) for
tree ownership and surface mapping.

## Consequences & Trade-offs

- **Gains**: One topology and one geometry owner eliminate synchronization with
  a separate solver tree; unchanged dependencies can reuse prior work.
- **Costs**: The retained-tree adapter must uphold solver traversal and
  invalidation rules, and distinct layouts require distinct retained trees.

## Considered Options

- **Solve incrementally on the retained tree (Chosen)**: The solver and geometry
  consumers use the same source of structure and identity.
- **Maintain a mirrored Taffy tree (Rejected)**: Structural edits and reloads
  would need to synchronize two topologies and their identities.
- **Solve the entire tree every frame (Rejected)**: This makes idle and local
  updates pay for geometry that remains valid.
