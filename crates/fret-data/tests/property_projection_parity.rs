//! Exhaustive parity ratchet between `fret-compiler` accepted properties/keywords
//! and `fret-core` / `fret-data` runtime projection.
//!
//! Any new built-in property or dot-enum keyword added to `fret-compiler` MUST be
//! explicitly accounted for here so properties can never silently become runtime no-ops.

use std::collections::BTreeSet;

use fret_compiler::contract::{
    BUILTIN_PROPERTY_KEYWORDS, COMMON_PROPERTIES, CONTROLLER_KEYWORDS, ELEMENT_PROPERTIES,
};
use fret_core::{
    CursorIcon,
    input::TouchAction,
    semantics::SemanticsRole,
    text::{EnterKeyHint, InputMode},
};

/// Properties projected directly into `NodeStyle`, `ComputedLengths`, transforms, typography,
/// semantics, media (`Sprite`/`Viewport`/`BgImage`/`ColorMatrix`), text editor config,
/// drag config, overlay directives, or the headless controller property bus (`BaseRuntime`),
/// or consumed at compile time (`skin`, `key`, `item_key`, `test_id`, etc.).
const PROJECTED_OR_STRUCTURAL_COMMON: &[&str] = &[
    // Layout & geometry (`style.rs::project_layout_and_paint` & `ComputedLengths`)
    "w",
    "h",
    "size",
    "display",
    "aspect_ratio",
    "overflow",
    "overflow_x",
    "overflow_y",
    "overscroll",
    "direction",
    "wrap",
    "z_index",
    "align",
    "align_x",
    "align_y",
    "distribute",
    "cross_stretch",
    "self_align",
    "self_align_x",
    "self_align_y",
    "self_cross_align",
    "anchor",
    "offset_x",
    "offset_y",
    "grid_col",
    "grid_row",
    "col_span",
    "row_span",
    "split_scope",
    "pad",
    "padding",
    "pad_x",
    "pad_y",
    "pad_start",
    "pad_end",
    "pad_top",
    "pad_bottom",
    "margin",
    "margin_x",
    "margin_y",
    "margin_start",
    "margin_end",
    "margin_top",
    "margin_bottom",
    "inset",
    "inset_start",
    "inset_end",
    "inset_top",
    "inset_bottom",
    "gap",
    "gap_x",
    "gap_y",
    "row_gap",
    "column_gap",
    // Paint, compositing & transforms (`style.rs`, `paint.rs`, `motion.rs`)
    "skin",
    "bg",
    "bg_clip",
    "bg_image",
    "outline",
    "box_shadow",
    "clip_path",
    "opacity",
    "tint",
    "visible",
    "border",
    "border_start",
    "border_end",
    "border_top",
    "border_bottom",
    "border_color",
    "border_style",
    "border_width",
    "border_x_width",
    "border_y_width",
    "border_start_width",
    "border_end_width",
    "border_left_width",
    "border_right_width",
    "border_top_width",
    "border_bottom_width",
    "radius",
    "radius_top_start",
    "radius_top_end",
    "radius_bottom_start",
    "radius_bottom_end",
    "backdrop_blur",
    "backdrop_saturation",
    "blend_mode",
    "isolation",
    "color_matrix",
    "filter",
    "transform",
    "x",
    "y",
    "rotate",
    "scale",
    "scale_x",
    "scale_y",
    "pivot",
    "origin_x",
    "origin_y",
    "mirror_rtl",
    // Typography & text reveal (`typography.rs`, `style.rs`)
    "color",
    "font_family",
    "font_size",
    "font_weight",
    "line_height",
    "text_align",
    "font_style",
    "font_numeric",
    "letter_spacing",
    "lang",
    "overflow_wrap",
    "text_style",
    "max_lines",
    "truncate",
    "text_outline",
    "text_shadow",
    "typography_boundary",
    "visible_ratio",
    "visible_chars",
    "visible_chars_mode",
    "text_effect",
    // Semantics (`style.rs`)
    "a11y",
    "a11y_label",
    "a11y_role",
    "a11y_live",
    "a11y_invalid",
    "a11y_description",
    "a11y_keyshortcuts",
    "role",
    "tab_index",
    "labelled_by",
    "described_by",
    "description",
    "aria_label",
    "aria_labelled_by",
    "aria_described_by",
    "aria_labelledby",
    "aria_describedby",
    "aria_hidden",
    "aria_invalid",
    "aria_busy",
    "aria_keyshortcuts",
    "aria_valuetext",
    "aria_valuenow",
    "aria_valuemin",
    "aria_valuemax",
    "aria_live",
    "aria_expanded",
    "aria_required",
    "aria_errormessage",
    "aria_orientation",
    "aria_sort",
    "aria_current",
    "aria_roledescription",
    // Interaction, overlays, drag, and headless controller metadata (`style.rs`, `overlay.rs`, `BaseRuntime`)
    "hit",
    "hit_slop",
    "touch_action",
    "cursor",
    "focusable",
    "focus_mode",
    "autofocus",
    "forward_focus",
    "clear_text",
    "stop_propagation",
    "disabled",
    "read_only",
    "readonly",
    "key",
    "item_key",
    "test_id",
    "label",
    "placeholder",
    "inspector_row",
    "open",
    "selected",
    "checked",
    "closable",
    "dirty",
    "expanded",
    "layer",
    "dismiss_on_escape",
    "dismiss_on_backdrop",
    "dismiss_on_blur",
    "dismiss_on_wheel",
    "draggable",
    "drag_kind",
    "drag_handle",
    "drag_effect",
    "drag_preview",
    "drop_kinds",
    "drop_zones",
    "drop_allow_ui_descendant",
    // Controller-consumed range bounds forwarded via control property bus
    "min",
    "max",
];

/// Tracked debt list of compiler-accepted common properties whose `MountedBundle` runtime
/// projection is scheduled to be wired next (immediately after Wave 4B-3 merges `style.rs`).
/// This list MUST ONLY SHRINK — never add new properties here.
const PENDING_COMMON_RUNTIME_PROJECTION: &[&str] = &[
    "pixel_snap",
    "border_start_color",
    "border_end_color",
    "border_left_color",
    "border_right_color",
    "border_top_color",
    "border_bottom_color",
];

const PROJECTED_OR_STRUCTURAL_ELEMENT: &[&str] = &[
    "dir",
    "axis",
    "reverse",
    "safe_area",
    "cols",
    "rows",
    "len",
    "text",
    "value",
    "content",
    "selectable",
    "rich_text",
    "rich",
    "src",
    "image",
    "icon",
    "path",
    "view_box",
    "fill",
    "stroke_width",
    "fill_rule",
    "stroke_linecap",
    "stroke_linejoin",
    "fit",
    "texture",
    "fallback_texture",
    "fallback_color",
    "uv",
    "nine_slice",
    "inset_scale",
    "nine_slice_x",
    "nine_slice_y",
    "omit_center",
    "radial_fill",
    "radial_start_angle",
    "radial_clockwise",
    "interactive",
    "stretch_shrink",
    "id",
    "key",
];

/// Tracked debt list of compiler-accepted element-specific properties whose runtime projection
/// is scheduled to be wired next. Must only shrink.
const PENDING_ELEMENT_RUNTIME_PROJECTION: &[&str] = &["ensure_visible_key", "sampling"];

#[test]
fn every_compiler_common_property_is_accounted_for_in_runtime_projection() {
    let projected: BTreeSet<&str> = PROJECTED_OR_STRUCTURAL_COMMON.iter().copied().collect();
    let pending: BTreeSet<&str> = PENDING_COMMON_RUNTIME_PROJECTION.iter().copied().collect();
    let compiler: BTreeSet<&str> = COMMON_PROPERTIES.iter().copied().collect();

    let overlap: Vec<_> = projected.intersection(&pending).copied().collect();
    assert!(
        overlap.is_empty(),
        "properties cannot be both projected and pending: {overlap:?}"
    );

    let known: BTreeSet<&str> = projected.union(&pending).copied().collect();
    let uncategorized: Vec<_> = compiler.difference(&known).copied().collect();
    assert!(
        uncategorized.is_empty(),
        "compiler accepts common properties missing runtime projection accounting: {uncategorized:?}"
    );

    let stale: Vec<_> = known.difference(&compiler).copied().collect();
    assert!(
        stale.is_empty(),
        "runtime parity table lists properties no longer in COMMON_PROPERTIES: {stale:?}"
    );
}

#[test]
fn every_compiler_element_property_is_accounted_for_in_runtime_projection() {
    let projected: BTreeSet<&str> = PROJECTED_OR_STRUCTURAL_ELEMENT.iter().copied().collect();
    let pending: BTreeSet<&str> = PENDING_ELEMENT_RUNTIME_PROJECTION.iter().copied().collect();
    let compiler: BTreeSet<&str> = ELEMENT_PROPERTIES
        .iter()
        .flat_map(|(_, props)| props.iter().copied())
        .collect();

    let overlap: Vec<_> = projected.intersection(&pending).copied().collect();
    assert!(
        overlap.is_empty(),
        "element properties cannot be both projected and pending: {overlap:?}"
    );

    let known: BTreeSet<&str> = projected.union(&pending).copied().collect();
    let uncategorized: Vec<_> = compiler.difference(&known).copied().collect();
    assert!(
        uncategorized.is_empty(),
        "compiler accepts element properties missing runtime projection accounting: {uncategorized:?}"
    );

    let stale: Vec<_> = known.difference(&compiler).copied().collect();
    assert!(
        stale.is_empty(),
        "runtime parity table lists element properties no longer in ELEMENT_PROPERTIES: {stale:?}"
    );
}

#[test]
fn core_authored_enum_tables_match_compiler_closed_keyword_domains() {
    let keywords = |name: &str| -> BTreeSet<&str> {
        BUILTIN_PROPERTY_KEYWORDS
            .iter()
            .find_map(|&(prop, cases)| (prop == name).then_some(cases))
            .unwrap_or_else(|| panic!("missing BUILTIN_PROPERTY_KEYWORDS entry for `{name}`"))
            .iter()
            .copied()
            .collect()
    };

    for (prop, core_names) in [
        ("role", SemanticsRole::AUTHORED_NAMES),
        ("a11y_role", SemanticsRole::AUTHORED_NAMES),
        ("cursor", CursorIcon::AUTHORED_NAMES),
        ("input_mode", InputMode::AUTHORED_NAMES),
        ("enter_key_hint", EnterKeyHint::AUTHORED_NAMES),
        ("touch_action", TouchAction::AUTHORED_NAMES),
    ] {
        let allowed = keywords(prop);
        for &authored in core_names {
            let snake = authored.replace('-', "_");
            assert!(
                allowed.contains(snake.as_str()),
                "`fret-core` authored name `{authored}` (snake `{snake}`) is missing from compiler closed keyword table for `{prop}`"
            );
        }
    }
}

#[test]
fn controller_keyword_contract_stays_in_sync_with_runtime_decoder() {
    // Every controller keyword table in `fret-compiler` must be non-empty and
    // contain only valid snake_case identifiers matching `style.rs::control_keyword_value`.
    let expected_keys: BTreeSet<&str> = [
        "orientation",
        "collision",
        "activation",
        "visibility",
        "pattern",
        "selection_fallback",
        "keep_lifecycle",
        "indicator_space",
        "cue_haptic",
        "side",
        "align",
        "swipe_direction",
        "selection_mode",
    ]
    .into_iter()
    .collect();
    let actual_keys: BTreeSet<&str> = CONTROLLER_KEYWORDS.iter().map(|&(k, _)| k).collect();
    assert_eq!(actual_keys, expected_keys);
    for &(prop, cases) in CONTROLLER_KEYWORDS {
        assert!(!cases.is_empty(), "empty keyword list for `{prop}`");
        for &case in cases {
            assert!(
                !case.contains('-'),
                "controller keyword `{prop}` case `{case}` must be snake_case"
            );
        }
    }
}
