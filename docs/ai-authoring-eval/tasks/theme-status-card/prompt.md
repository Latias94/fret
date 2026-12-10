Export `ServiceStatus(use_light: Bool = false)` and read `service.status: String` from a read-only extern. Declare a `StatusTokens` schema with the alias `status_ui` and typed `surface.base` and `text.primary` slots with readable defaults. Define `dark`, `light`, and `high_contrast` with `theme ... for` over that schema.

Apply the palette to the card's `col` with lexical `@theme`. When `$env.prefers_high_contrast` is true, apply `high_contrast` after the selected palette. Read the background and inherited text colors through the token alias.
