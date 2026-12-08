# fret-dockspace

Embed dockspace tabs, splits, grids, edge drawers, and floating panes in a Fret surface. The kit adapts Fret text measurement, tab-strip chrome (`dockspace_chrome`), back-to-front pane painting, and synchronous pointer/gesture routing to `dockspace::Dockspace` (v0.3.0).

Supply surface bounds, layout metrics, pointer events, and monotonic time from your host. Retain each committed `SolvedSurface` for hit-testing and accessibility while uncommitted candidate frames are dropped.
