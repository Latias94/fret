# fret-dockspace

Embed dockspace tabs, splits, and floating panes in a Fret surface. The kit adapts Fret text measurement and pane painting to `dockspace::host::LogicalHost` and routes input through the last presented pane map.

Supply surface metrics, pointer events, and time from your host. Settle each draw list with dockspace after presentation and retain its pane map while a replacement frame is deferred or dropped.
