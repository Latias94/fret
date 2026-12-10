Export `AbilityCooldown`, a hotbar tile for a chargeable ability. Read `hud.ability_id: u64`, `hud.cooldown_left: Number`, and `hud.cooldown_total: Number` as read-only externs. Show remaining seconds or “Ready”. Derive a clamped fraction with an empty fallback for zero total. Use that fraction for a paint transform and for a progress bar's 0–100 accessible value.

Disable activation while the cooldown is positive. On an eligible press, emit `hud.activate_ability` with the ability ID as a positional `u64`.
