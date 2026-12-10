Export a `SquadOrders` component and a `SquadOrder` struct with `id: String`, `label: String`, and `disabled: Bool`. Read the list from read-only `hud.orders: List<SquadOrder>`.

Wrap `headless::RadialMenu` with a center deadzone and lay out its `item` parts around the ring. Preserve the order ID as the loop key and the part's item key when the host reorders the list. Keep disabled orders visible and ineligible. Narrow the controller's nullable selection before forwarding a confirmed ID to `hud.command_order` as a positional `String`.
