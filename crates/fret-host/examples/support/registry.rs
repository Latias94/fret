use fret_data::asset::{AssetBytes, AssetProvider, AssetStatus, MemoryAssetProvider};
use fret_ui_assets::BuiltinAssetProvider;

/// Uses bundled skins, upgrading the affected controls while the registry migration is in flight.
pub(super) fn sources() -> (MemoryAssetProvider, BuiltinAssetProvider) {
    let mut builtin = BuiltinAssetProvider::new();
    let mut sources = MemoryAssetProvider::new(builtin.package_roots().clone());
    for (uri, upgrade) in [
        (
            "@fret-ui/app/components/checkbox.fret",
            checkbox as fn(&str) -> String,
        ),
        ("@fret-ui/app/components/switch.fret", switch),
        ("@fret-ui/app/components/select.fret", select),
        ("@fret-ui/studio/components/context_menu.fret", menu),
        ("@fret-ui/studio/components/log_console.fret", console),
        (
            "@fret-ui/studio/components/toggle_button.fret",
            toggle_button,
        ),
        ("@fret-ui/studio/components/split_panel.fret", split_panel),
        ("@fret-ui/studio/gallery.fret", studio_gallery),
        (
            "@fret-ui/studio/components/tree_outliner.fret",
            tree_outliner,
        ),
        (
            "@fret-ui/studio/components/asset_picker_popover.fret",
            asset_picker,
        ),
    ] {
        let AssetStatus::Ready { bytes, .. } = builtin.fetch(uri) else {
            continue;
        };
        let source = std::str::from_utf8(bytes.as_ref()).expect("built-in registry is UTF-8");
        let updated = upgrade(source);
        if updated != source {
            sources
                .insert(uri, AssetBytes::Shared(updated.into_bytes().into()))
                .expect("built-in package URI");
        }
    }
    (sources, builtin)
}

fn checkbox(source: &str) -> String {
    wrap_toggle(
        source,
        "toggle id=checkbox part=control",
        "checkbox",
        "control",
        "checked",
    )
}

fn switch(source: &str) -> String {
    wrap_toggle(
        source,
        "toggle id=switch part=control",
        "switch",
        "control",
        "checked",
    )
}

fn toggle_button(source: &str) -> String {
    wrap_toggle(
        source,
        "toggle id=toggle-button part=button",
        "toggle",
        "button",
        "checked",
    )
}

fn console(source: &str) -> String {
    let source = wrap_toggle(
        source,
        "toggle id=severity-toggle part=filter",
        "toggle",
        "filter",
        "checked",
    );
    wrap_toggle(
        &source,
        "toggle id=collapse part=collapse",
        "toggle",
        "collapse",
        "collapse",
    )
}

fn wrap_toggle(source: &str, legacy: &str, tag: &str, part: &str, value: &str) -> String {
    let Some(start) = source.find(legacy) else {
        return source.to_owned();
    };
    let indent = start - source[..start].rfind('\n').map_or(0, |index| index + 1);
    let end_line = format!("\n{indent:width$}}}", indent = "", width = indent);
    let end = start
        + source[start..]
            .find(&end_line)
            .expect("end of registry toggle")
        + end_line.len();
    let binding = format!(" bind:checked=\"{{{value}}}\"");
    let id = legacy
        .split_whitespace()
        .nth(1)
        .unwrap()
        .trim_start_matches("id=");
    let trigger = source[start + legacy.len()..end]
        .replace(&binding, "")
        .replace(" ...rest", "")
        .replace(" role=checkbox", "")
        .replace(" role=switch", "")
        .replace("$self.checked", value);
    let rest = if source[start..end].contains(" ...rest") {
        " ...rest"
    } else {
        ""
    };
    let spaces = " ".repeat(indent);
    format!(
        "{}{tag} id={id}-control part={part} bind:value=\"{{{value}}}\"{rest} {{\n{spaces}    box id={id} part=trigger{trigger}\n{spaces}}}{}",
        &source[..start],
        &source[end..]
    )
}

fn menu(source: &str) -> String {
    source
        .replace(
            "box id=context-panel part=popup class=studio-context-panel aria-label=",
            "box id=context-panel part=content class=studio-context-panel aria-label=",
        )
        .replace(
            "part=option class=studio-context-option item-key=",
            "part=item class=studio-context-option item-key=",
        )
        .replace(
            "part=check class=studio-context-option item-key=",
            "part=item class=studio-context-option item-key=",
        )
        .replace(
            "checked=\"{item.checked}\" on-change=",
            "checked=\"{item.checked}\" on-select=",
        )
}

fn select(source: &str) -> String {
    source
        .replace("dropdown id=select", "select id=select")
        .replace("part=popup class=\"app-select-options", "part=content class=\"app-select-options")
        .replace("text id=select-value part=label", "text id=select-value part=value-label")
        .replace("text id=select-option-label class=", "text id=select-option-label part=option-label class=")
        .replace("use ScrollArea id=select-scroll part=options-scroll label=\"{label}\" visibility=hover overscroll=contain", "scroll_view id=scroll-area-viewport width=\"100%\" height=\"100%\" min-height=0 flex-direction=column focusable=#false scroll-axis=vertical overscroll-behavior=contain aria-label=\"{label}\"")
}

fn split_panel(source: &str) -> String {
    source
        .replace("id=first part=pane", "id=first part=first")
        .replace("id=second part=pane", "id=second part=second")
        .replace("id=divider part=divider", "id=divider part=handle")
}

fn studio_gallery(source: &str) -> String {
    source
        .replace(
            "id=property-heading part=pane",
            "id=property-heading part=first",
        )
        .replace("id=value-heading part=pane", "id=value-heading part=second")
        .replace(
            "id=label-divider part=divider",
            "id=label-divider part=handle",
        )
}

fn tree_outliner(source: &str) -> String {
    if !source.contains("part=style-prototype") {
        return source.to_owned();
    }
    let (styles, _) = source
        .split_once("export template")
        .expect("outliner template");
    let styles = styles
        .replace(
            ".studio-outliner-row.selected.hovered",
            ".studio-outliner-row:selected:hover",
        )
        .replace(
            ".studio-outliner-row.selected",
            ".studio-outliner-row:selected",
        )
        .replace(".studio-outliner-row.hovered", ".studio-outliner-row:hover")
        .replace(
            ".studio-outliner-focus-ring",
            ".studio-outliner-row:focus-visible",
        );
    styles
        + r##"export template "TreeOutliner" {
    param label "Outliner"
    param selection
    param rows #null
    param expanded #null
    param selection_mode "multiple"
    param view_height 120
    param fill: bool = "{view_height == pct(100) || view_height == '100%'}"
    param drag_kind #null
    param on_select #null
    param on_expand #null
    param on_activate #null
    param on_rename #null
    param on_delete #null
    param on_drop #null

    box id=outliner part=outliner class=studio-outliner \
        height="{fill ? px(0) : null}" flex-grow="{fill ? 1 : 0}" ...rest {
        box id=header part=header class=studio-panel-header {
            text id=title part=title class=studio-panel-title value="{label}"
            slot tools id=slot-tools
        }
        tree_view id=outline part=outline class=studio-outline-branch labelled-by="#title" \
            height="{fill ? px(0) : view_height}" flex-grow="{fill ? 1 : 0}" min-height=0 \
            row-height=$density.row indentation="{$space.xl + $space.sm}" drag-kind="{drag_kind}" \
            selection-mode="{selection_mode}" bind:value="{selection}" \
            on-select="{on_select}" on-expand="{on_expand}" on-activate="{on_activate}" \
            on-rename="{on_rename}" on-delete="{on_delete}" on-drop="{on_drop}" {
            scroll_view id=rows part=viewport class=studio-outline-scroll height="100%" focusable=#false {
                host_slot id=outliner-content part=content width="100%" flex-direction=column
            }
        }
    }
}

export template TreeOutlinerRow {
    state row_key ""
    state label ""

    box width="100%" height=$density.row {
        box id=row part=item class=studio-outliner-row {
            box id=fold class=studio-outliner-fold {
                box part=trigger class=studio-outliner-toggle aria-label="Expand or collapse" {
                    use "icons::Icon" id=chevron path=$icons::icon.chevron-right size=14 color=$text.secondary
                }
            }
            text id=label class=studio-outliner-label value="{label}" pointer-filter=ignore-tree
        }
    }
}
"##
}

fn asset_picker(source: &str) -> String {
    if !source.contains("id=asset-picker-results part=results width=\"100%\" model=") {
        return source.to_owned();
    }
    let (header, _) = source
        .split_once("            scroll_view id=asset-picker-viewport")
        .expect("asset picker viewport");
    header.to_owned()
        + r#"            tree_view id=asset-picker-results part=results width="100%" row-height=24 \
                indentation=0 selection-mode=single aria-label="Matching assets" \
                activate-on-click=#true on-activate="{on_pick}" {
                scroll_view id=asset-picker-viewport part=viewport width="100%" height=168 focusable=#false \
                    flex-direction=column overscroll-behavior=contain {
                    if "{rows == null || len(rows) == 0}" id=asset-picker-is-empty {
                        text "No matching assets" id=asset-picker-empty part=empty class=studio-asset-picker-empty
                    }
                    host_slot id=asset-picker-content part=content width="100%" flex-direction=column
                }
            }
        }
    }
}
"#
}
