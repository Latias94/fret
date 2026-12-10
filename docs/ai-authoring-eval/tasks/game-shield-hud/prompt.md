Export `ShieldHud` for a team game. The host supplies read-only `hud.shield: Number` and `hud.shield_max: Number`. Show the shield as a meter named “Shield” with a 0–100 accessibility range and a readable current/maximum caption. Use the same clamped fraction for the accessible value and the fill's `transform.scale_x`. A zero maximum leaves an empty meter without a division fault.

Include a separate button that emits `hud.shield_details` with no payload on press.
