use fret_data::UiBlueprint;

use super::{Result, package};

pub(super) fn compile(
    entry: &str,
    modules: &[(&str, &str)],
    registries: &[(&str, &str)],
) -> Result<UiBlueprint> {
    package::compile_with_sources(entry, modules, registries, |files| {
        for (path, bytes) in files {
            let source = if let Some(component) = path.strip_prefix("registries/fret-ui-app/src/components/") {
                match component {
                    // These content parts are presented by the headless controller.
                    // A second, lexical presentation cancels in-flight pointer presses.
                    "confirm_dialog.fret" | "dialog.fret" | "command_palette.fret"
                    | "select.fret" | "combobox.fret" | "tooltip.fret" | "popover.fret"
                    | "edge_overlays.fret" => {
                        std::str::from_utf8(bytes)?
                            .replace("@portal(to: &host)", "")
                            .replace("@anchor_to(&trigger, placement: .bottom_start, collision: .flip_shift)", "")
                            .replace("@anchor_to(&input, placement: .bottom_start, collision: .flip_shift)", "")
                            .replace("@anchor_to(&trigger, placement: .top_start, collision: .flip_shift)", "")
                    }
                    "toast.fret" => std::str::from_utf8(bytes)?.replace(
                        "gap: $AppTokens.space.xs) @portal(to: &host) {",
                        "gap: $AppTokens.space.xs) @portal(to: &host) @anchor_to(&host, placement: .top_end, collision: .shift) {",
                    ),
                    "data_table.fret" => std::str::from_utf8(bytes)?
                        .replace(" key: column.id,", " key: f\"{column.id}\",")
                        .replace(
                            "key: \"data_table_columns\",",
                            "key: \"data_table_columns\",\n            h: columns == null ? .fit : row_height * 1px,",
                        ),
                    "switch.fret" => std::str::from_utf8(bytes)?
                        .replace("    row &trigger(", "    col(w: .fit, value <=>? checked) {\n    row &trigger(")
                        .replace("        value <=>? checked,\n", "")
                        + "}\n",
                    _ => continue,
                }
            } else if path == "registries/fret-ui-studio/src/components/tree_outliner.fret" {
                std::str::from_utf8(bytes)?.replace("selection_mode: .multiple", "selection_mode: \"multiple\"")
            } else {
                continue;
            };
            *bytes = source.into_bytes();
        }
        Ok(())
    })
}
