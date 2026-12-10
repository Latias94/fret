# Compare a Fret Skin with Figma

Use one Figma frame or component and one Fret entry per comparison. Record the frame's node ID, dimensions, variant, variable mode, and relevant states alongside the Fret entry, fixture, and component name.

1. **Capture intent.** Ask Figma MCP for the frame screenshot, design context, and variable definitions (`get_screenshot`, `get_design_context`, `get_variable_defs` where exposed). Collect semantic colors, typography, spacing, radii, constraints, and Auto Layout rules. Inspect hover, press, focus, disabled, and open variants where present. Separate theme-mode tokens from local component choices.
2. **Author the `@fret(1)` skin.** Map variables to typed `export tokens ... as <alias>` tables and derived `export theme <mode> for ...` overrides (`$alias.surface.panel`, `$alias.text.primary`, `$alias.border.focus`). Use the 6 flat layout topologies (`row`, `col`, `flow`, `grid`, `stack`, `frame`), single-slot `w`/`h` (`1fr`, `.fit`, `.fill`, `clamp(...)`), typed tracks (`minmax(...)`, `1fr`), and logical edges (`pad_start`/`pad_end`). Choose the headless controller via `wraps headless::<Control>` (`fret docs <tag>`), publish only deliberate `as export part <name>: Skin<...>` surfaces, express states with pure-static `skin` + single-node `when` predicates, and switch palettes via `@theme(apply: ...)`. Treat Figma's layer bounds and generated code as reference evidence for authoring `.fret`.
3. **Render a matched fixture.** Validate frozen `@fret(1)` modules with `fret-compiler` (Wave 4 cuts `fret fmt`, `fret check`, `fret preview`, and `fret mcp` over to `fret-compiler`), then render with the same content, size, density, direction, and palette as the Figma frame:

   ```sh
   fret fmt screen.fret
   fret check screen.fret --builtin --entry Screen --deny-warnings
   fret preview screen.fret --builtin --entry Screen --data fixture.json --size 960x640 --theme dark --scale 1 --backend cpu --check --format json --out screen.png
   ```

   Adjust the entry name and dimensions to match the frame, and use `--data` when the entry reads host `extern` values. For an MCP loop, start `fret mcp --workspace <project-dir>`, discover tools with `tools/list`, and pair `check` and `preview_check` carefully: note that `check` reads on-disk source while `preview_check` evaluates the active `patch_sandbox` draft when one is open. Always record which source revision (disk vs. `patch_sandbox` draft) produced each diagnostic report and preview PNG so comparisons never mix two revisions.

4. **Compare and iterate.** Compare alignment, spacing, concentric radius clearance, line wrapping, focus rings, and contrast at the matched size. Check narrow widths, RTL, and 2× text scale (`rem` + `RatioScale`). Replay interaction and focus paths in a host when static preview reports limited coverage. Keep the final references alongside the fixture and document any intentional differences.

[Syntax quick reference](ebnf-quickref.md) | [Complete recipes](recipes.md)
