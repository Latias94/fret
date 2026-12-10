# Compare a Fret skin with Figma

Use one Figma frame or component and one Fret entry per comparison. Record the frame's node ID, dimensions, variant, variable mode and relevant states alongside the Fret entry, fixture and template name.

1. **Capture intent.** Ask Figma MCP for the frame screenshot, design context and variable definitions. Use `get_screenshot`, `get_design_context` and `get_variable_defs` where the connected server exposes them. Collect semantic colors, typography, spacing, radii, constraints and Auto Layout rules. Inspect variants for hover, press, focus, disabled and open where present. Record which values belong to a theme mode and which are local component decisions.
2. **Author the skin.** Map variables to semantic `@tokens` such as `surface.panel`, `text.primary` and `border.focus`. Use `row`, `col` or `grid`, `Size = auto`, typed tracks and logical edges for the layout. Choose the headless control through `fret docs <tag>` and place its private `@part` attachments on the correct interaction owners. Add semantic roles, names, relations and value projections. Publish only deliberate `export @part(...)` endpoints. Keep component styles scoped to one node and use theme layers for palette and density. Treat Figma's layer bounds and generated code as reference evidence for authoring the `.fret` source.
3. **Render a matched fixture.** Format and check against the project's pinned descriptors. Provide the same content, size, density, direction and palette as the selected frame. Read layout, semantic and pixel findings in the preview report, then compare the PNG beside the Figma screenshot.

   ```sh
   fret fmt screen.fret
   fret check screen.fret --builtin --entry Screen --deny-warnings
   fret preview screen.fret --builtin --entry Screen --data fixture.json --size 960x640 --theme dark --scale 1 --backend cpu --check --format json --out screen.png
   ```

   Adjust the entry name and dimensions to the frame. Use `--data` when the entry reads host values. For an MCP loop, start `fret mcp --workspace <project-dir>`, discover tools with `tools/list`, and run `check` followed by `preview_check` on the same entry. `preview_check` evaluates the active `patch_sandbox` draft when present and returns its report. Use `fret preview --out` on the matching source revision for the comparison image.

4. **Compare and iterate.** Compare alignment, spacing, radius clearance, line wrapping, focus and contrast at the matched size. Adjust semantic tokens, layout constraints or a scoped style and repeat. Check a narrow size, RTL and preference variants that apply. Replay interaction and focus paths in a host if preview reports limited coverage. Keep the final references with the fixture and describe the intended visual and semantic differences.

[Syntax quick reference](ebnf-quickref.md) | [Complete recipes](recipes.md)
