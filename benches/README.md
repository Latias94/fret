# Fret Benchmarks

Frozen performance gates (see [`../docs/development-plan.md`](../docs/development-plan.md)):

- **Phase 1 (`P1-U5`) — `local_update_10k`**:
  - Workload: 10,000 visible nodes + 2,000 text nodes; mutate 1 bound value (`DataStore::set`).
  - Gate: CPU total (flush + layout + extract + `prepare`) **< 0.5 ms**, GPU draw calls **< 10**, steady-frame heap allocations **= 0**.
- **Phase 2 (`P2-U1`) — `selector_fanout_10k`**:
  - Workload: move `selected_id` in a 10,000-row list.
  - Gate: strictly **2 nodes dirtied** via O(1) value-indexed selector fanout.
- **Phase 2 (`P2-U2`) — `hot_reload_latency`**:
  - Workload: parse + in-place diff/patch of a 500-node `.fret` blueprint.
  - Gate: **< 16 ms** with preserved `NodeId` focus, scroll offset, and input draft.
