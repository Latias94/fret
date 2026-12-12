//! Authored node properties and payloads from the v1 primitive and controller contracts.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::{
    expr,
    structure::{Cardinality, branches},
    types::{base, nullable, optional},
    *,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum RootController {
    Native(Controller),
    Host,
}

impl RootController {
    pub(crate) fn declared(component: &ast::Component) -> Option<Self> {
        let controller = name(&component.wraps()?.controller()?);
        Some(Controller::for_tag(&controller).map_or(Self::Host, Self::Native))
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct NodeProperties {
    element: &'static [&'static str],
    pub(super) controller: Option<Controller>,
    pub(super) closed: bool,
}

impl NodeProperties {
    pub(super) fn for_node(tag: &str, wrapped: Option<RootController>) -> Self {
        let element = element_properties(tag);
        let controller = match wrapped {
            Some(RootController::Native(controller)) => Some(controller),
            Some(RootController::Host) | None => Controller::for_tag(tag),
        };
        Self {
            element: element.unwrap_or_default(),
            controller,
            closed: match wrapped {
                Some(RootController::Host) => controller.is_some(),
                _ => element.is_some() || controller.is_some(),
            },
        }
    }

    pub(super) const STYLES: Self = Self {
        element: &[
            "fit",
            "sampling",
            "fill",
            "stroke_width",
            "caret_color",
            "selection_color",
            "placeholder_color",
            "cols",
            "rows",
        ],
        controller: None,
        closed: true,
    };

    pub(super) fn accepts(self, name: &str) -> bool {
        if let Some(control) = self.controller {
            if control.property(name).is_some() {
                return true;
            }
            if control == Controller::ScrollBar && matches!(name, "min" | "max") {
                return false;
            }
        }
        common_property(name) || self.element.contains(&name)
    }
}

const TEXT: &[&str] = &["text", "value", "content", "selectable"];
const RICH_TEXT: &[&str] = &[
    "rich_text",
    "rich",
    "text",
    "value",
    "content",
    "selectable",
];
const SCROLL_VIEW: &[&str] = &["axis", "ensure_visible_key", "cols", "rows"];
const SPRITE: &[&str] = &[
    "texture",
    "uv",
    "fit",
    "fallback_texture",
    "fallback_color",
    "nine_slice",
    "inset_scale",
    "nine_slice_x",
    "nine_slice_y",
    "omit_center",
    "radial_fill",
    "radial_start_angle",
    "radial_clockwise",
    "sampling",
];
const ICON: &[&str] = &[
    "icon",
    "path",
    "view_box",
    "fill",
    "stroke_width",
    "fill_rule",
    "stroke_linecap",
    "stroke_linejoin",
    "fit",
    "sampling",
];
const VIEWPORT: &[&str] = &[
    "texture",
    "uv",
    "interactive",
    "stretch_shrink",
    "fit",
    "fallback_texture",
    "fallback_color",
    "sampling",
];

/// Closed built-in element-specific property sets accepted by `@fret(1)`.
pub const ELEMENT_PROPERTIES: &[(&str, &[&str])] = &[
    ("flow", &["dir", "axis", "reverse"]),
    ("grid", &["cols", "rows"]),
    ("hud_layer", &["safe_area"]),
    ("scroll_view", SCROLL_VIEW),
    ("spacer", &["len"]),
    ("text", TEXT),
    ("rich_text", RICH_TEXT),
    ("image", &["src", "image", "fit", "sampling"]),
    ("icon", ICON),
    ("sprite", SPRITE),
    ("nine_slice", SPRITE),
    ("viewport", VIEWPORT),
    ("render_slot", &["id"]),
    ("host_slot", &["key"]),
];

fn element_properties(tag: &str) -> Option<&'static [&'static str]> {
    Some(match tag {
        "box" | "row" | "col" | "stack" | "frame" | "divider" => &[],
        "flow" => &["dir", "axis", "reverse"],
        "grid" => &["cols", "rows"],
        "hud_layer" => &["safe_area"],
        "scroll" | "scroll_view" | "scroll-view" => SCROLL_VIEW,
        "spacer" => &["len"],
        "text" => TEXT,
        "button" | "TextInput" | "text_input" | "text-input" | "TextArea" | "text_area"
        | "text-area" => &[],
        "rich" | "rich_text" => RICH_TEXT,
        "image" => &["src", "image", "fit", "sampling"],
        "icon" => ICON,
        "sprite" | "nine_slice" => SPRITE,
        "viewport" => VIEWPORT,
        "canvas" | "render_slot" | "render-slot" => &["id"],
        "host_slot" => &["key"],
        _ => return None,
    })
}

/// Closed built-in property set accepted on all native `@fret(1)` nodes.
pub const COMMON_PROPERTIES: &[&str] = &[
    // Layout and geometry.
    "w",
    "h",
    "size",
    "min",
    "max",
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
    // Paint, compositing and transforms.
    "skin",
    "bg",
    "bg_clip",
    "bg_image",
    "outline",
    "opacity",
    "pixel_snap",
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
    "border_start_color",
    "border_end_color",
    "border_left_color",
    "border_right_color",
    "border_top_color",
    "border_bottom_color",
    "radius",
    "radius_top_start",
    "radius_top_end",
    "radius_bottom_start",
    "radius_bottom_end",
    "backdrop_blur",
    "backdrop_saturation",
    "box_shadow",
    "clip_path",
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
    // Inherited typography and text leaf styling.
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
    // Accessibility, interaction and controller part metadata.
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
    "aria_expanded",
    "aria_required",
    "aria_errormessage",
    "aria_keyshortcuts",
    "aria_valuetext",
    "aria_valuenow",
    "aria_valuemin",
    "aria_valuemax",
    "aria_live",
    "aria_orientation",
    "aria_sort",
    "aria_current",
    "aria_roledescription",
    "hit",
    "hit_slop",
    "cursor",
    "focusable",
    "focus_mode",
    "autofocus",
    "forward_focus",
    "clear_text",
    "stop_propagation",
    "touch_action",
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
];

pub(crate) fn common_property(name: &str) -> bool {
    // Keep this a closed list. The host's general schema also contains legacy CSS names.
    COMMON_PROPERTIES.contains(&name)
}

const ALIGN_ITEMS_CASES: &[&str] = &["start", "end", "center", "stretch", "baseline"];
const DISTRIBUTE_CASES: &[&str] = &[
    "start",
    "end",
    "center",
    "space_between",
    "space_around",
    "space_evenly",
];
const ALIGN_AXIS_CASES: &[&str] = &[
    "start",
    "end",
    "center",
    "stretch",
    "baseline",
    "space_between",
    "space_around",
    "space_evenly",
];
const SELF_ALIGN_CASES: &[&str] = &["auto", "start", "end", "center", "stretch", "baseline"];
const OVERFLOW_CASES: &[&str] = &["visible", "clip", "scroll", "auto"];
const ANCHOR_CASES: &[&str] = &[
    "top_start",
    "top",
    "top_center",
    "top_end",
    "start",
    "center",
    "end",
    "bottom_start",
    "bottom",
    "bottom_center",
    "bottom_end",
    "fill",
    "top_left",
    "top_right",
    "bottom_left",
    "bottom_right",
    "left",
    "right",
];
const ROLE_CASES: &[&str] = &[
    "auto",
    "box",
    "text",
    "textbox",
    "textarea",
    "button",
    "img",
    "viewport",
    "custom",
    "scroll_view",
    "checkbox",
    "combobox",
    "switch",
    "slider",
    "separator",
    "splitter",
    "scrollbar",
    "radio",
    "radiogroup",
    "radio_group",
    "listbox",
    "option",
    "menu",
    "menubar",
    "menu_bar",
    "menuitem",
    "menu_item",
    "menuitemcheckbox",
    "menu_item_checkbox",
    "menuitemradio",
    "menu_item_radio",
    "toolbar",
    "tooltip",
    "meter",
    "form",
    "heading",
    "link",
    "list",
    "listitem",
    "list_item",
    "grid",
    "gridcell",
    "grid_cell",
    "navigation",
    "main",
    "region",
    "group",
    "tree",
    "treeitem",
    "tree_item",
    "tablist",
    "tab_list",
    "tab",
    "tabpanel",
    "tab_panel",
    "spinbutton",
    "spin_button",
    "dialog",
    "alertdialog",
    "alert_dialog",
    "progressbar",
    "progress_bar",
    "table",
    "row",
    "cell",
    "columnheader",
    "column_header",
    "alert",
    "status",
];
const CURSOR_CASES: &[&str] = &[
    "auto",
    "default",
    "none",
    "pointer",
    "text",
    "crosshair",
    "grab",
    "grabbing",
    "ew_resize",
    "ns_resize",
    "nesw_resize",
    "nwse_resize",
    "col_resize",
    "row_resize",
    "nw_resize",
    "ne_resize",
    "sw_resize",
    "se_resize",
    "n_resize",
    "s_resize",
    "e_resize",
    "w_resize",
    "move",
    "not_allowed",
    "wait",
    "progress",
    "help",
    "cell",
    "alias",
    "copy",
    "no_drop",
    "context_menu",
    "all_scroll",
    "zoom_in",
    "zoom_out",
];

/// Closed dot-enum domains for built-in style, layout, media, and semantics properties.
pub const BUILTIN_PROPERTY_KEYWORDS: &[(&str, &[&str])] = &[
    ("display", &["auto", "none", "contents"]),
    ("bg_clip", &["border_box", "padding_box"]),
    ("border_style", &["solid", "dashed"]),
    ("direction", &["inherit", "ltr", "rtl"]),
    ("overflow", OVERFLOW_CASES),
    ("overflow_x", OVERFLOW_CASES),
    ("overflow_y", OVERFLOW_CASES),
    ("overscroll", &["contain", "propagate"]),
    ("dir", &["row", "col", "column", "x", "y"]),
    ("axis", &["x", "y", "both", "row", "col", "column"]),
    ("align", ALIGN_ITEMS_CASES),
    ("align_x", ALIGN_AXIS_CASES),
    ("align_y", ALIGN_AXIS_CASES),
    ("distribute", DISTRIBUTE_CASES),
    ("self_align", SELF_ALIGN_CASES),
    ("self_align_x", SELF_ALIGN_CASES),
    ("self_align_y", SELF_ALIGN_CASES),
    ("self_cross_align", SELF_ALIGN_CASES),
    ("anchor", ANCHOR_CASES),
    (
        "blend_mode",
        &[
            "normal", "multiply", "screen", "additive", "darken", "lighten", "subtract", "dst_in",
        ],
    ),
    ("isolation", &["auto", "isolate"]),
    (
        "text_align",
        &["start", "end", "left", "right", "center", "justify"],
    ),
    ("font_style", &["normal", "italic"]),
    ("font_numeric", &["proportional", "tabular"]),
    ("overflow_wrap", &["normal", "anywhere"]),
    ("typography_boundary", &["inherit", "reset"]),
    ("visible_chars_mode", &["after_shaping", "before_shaping"]),
    ("hit", &["auto", "opaque", "force", "passthrough", "none"]),
    ("focus_mode", &["none", "click", "all", "accessibility"]),
    ("focusable", &["none", "click", "all", "accessibility"]),
    (
        "fit",
        &["contain", "cover", "fill", "stretch", "scale_down"],
    ),
    ("sampling", &["linear", "nearest"]),
    ("nine_slice_x", &["stretch", "tile", "tile_fit"]),
    ("nine_slice_y", &["stretch", "tile", "tile_fit"]),
    ("a11y", &["decorative", "auto"]),
    ("role", ROLE_CASES),
    ("a11y_role", ROLE_CASES),
    ("a11y_live", &["off", "polite", "assertive"]),
    ("aria_live", &["off", "polite", "assertive"]),
    ("aria_orientation", &["horizontal", "vertical"]),
    ("aria_sort", &["none", "ascending", "descending", "other"]),
    (
        "aria_current",
        &["page", "step", "location", "date", "time"],
    ),
    ("cursor", CURSOR_CASES),
    (
        "ime_purpose",
        &[
            "normal", "password", "number", "decimal", "email", "url", "phone", "search",
        ],
    ),
    (
        "input_mode",
        &[
            "text", "numeric", "decimal", "search", "email", "url", "none",
        ],
    ),
    (
        "enter_key_hint",
        &["enter", "done", "go", "next", "search", "send"],
    ),
    ("drag_effect", &["move", "copy", "link"]),
    (
        "drop_zones",
        &[
            "inside",
            "horizontal",
            "vertical",
            "vertical_split",
            "vertical_inset",
        ],
    ),
    (
        "touch_action",
        &["auto", "none", "pan_x", "pan_y", "manipulation"],
    ),
    (
        "layer",
        &[
            "persistent",
            "modal",
            "popover",
            "tooltip",
            "hover_card",
            "menu",
        ],
    ),
    ("safe_area", &["title", "action", "none"]),
    ("fill_rule", &["evenodd", "nonzero"]),
    ("stroke_linecap", &["butt", "round", "square"]),
    ("stroke_linejoin", &["miter", "round", "bevel"]),
    ("truncate", &["ellipsis"]),
];

/// Closed dot-enum domains for built-in headless controller keyword properties.
pub const CONTROLLER_KEYWORDS: &[(&str, &[&str])] = &[
    ("orientation", &["horizontal", "vertical"]),
    ("collision", &["none", "push", "swap"]),
    ("activation", &["automatic", "manual"]),
    ("visibility", &["always", "hover", "scrolling"]),
    ("pattern", &["numeric", "alphanumeric", "any"]),
    ("selection_fallback", &["adjacent", "recent"]),
    ("keep_lifecycle", &["keep", "release", "destroy"]),
    ("indicator_space", &["layout", "transformed"]),
    (
        "cue_haptic",
        &[
            "none",
            "light",
            "medium",
            "heavy",
            "selection",
            "success",
            "warning",
            "error",
        ],
    ),
    ("side", &["top", "right", "bottom", "left"]),
    ("align", &["start", "center", "end"]),
    ("swipe_direction", &["left", "right", "up", "down"]),
    ("selection_mode", &["single", "multiple"]),
];

pub(crate) fn builtin_property_keywords(name: &str) -> Option<&'static [&'static str]> {
    BUILTIN_PROPERTY_KEYWORDS
        .iter()
        .find_map(|&(prop, cases)| (prop == name).then_some(cases))
}

/// Legacy or misspelled controller configuration names commonly authored as `out` ports.
pub(crate) fn controller_stale_config_alias(
    control: Controller,
    name: &str,
) -> Option<&'static str> {
    match (control, name) {
        (Controller::HoldButton, "cancel_distance") => Some("cancel_threshold"),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Controller {
    Button,
    HoldButton,
    TextEdit,
    Toggle,
    Switch,
    Checkbox,
    CheckboxGroup,
    RadioGroup,
    ToggleGroup,
    Toolbar,
    Field,
    Fieldset,
    Form,
    PinInput,
    Slider,
    DragNumber,
    Meter,
    ScrollBar,
    ScrollArea,
    SplitPane,
    Listbox,
    Select,
    Combobox,
    Autocomplete,
    CommandPalette,
    Collapsible,
    Accordion,
    Tabs,
    Menu,
    MenuBar,
    MenuItem,
    MenuItemCheckbox,
    MenuItemRadio,
    RadialMenu,
    Overlay,
    ToastViewport,
    TreeView,
    Carousel,
    Typewriter,
    SlotTransfer,
    InputCapture,
}

impl Controller {
    pub(crate) fn for_tag(tag: &str) -> Option<Self> {
        use Controller::*;
        let explicit = tag.starts_with("headless::");
        let tag = tag.strip_prefix("headless::").unwrap_or(tag);
        Some(match tag {
            "Button" | "button" | "base_button" => Button,
            "HoldButton" | "hold_button" => HoldButton,
            "TextInput" | "text_input" | "text-input" | "TextArea" | "text_area" | "text-area" => {
                TextEdit
            }
            "Toggle" | "toggle" => Toggle,
            "Switch" | "switch" => Switch,
            "Checkbox" | "checkbox" => Checkbox,
            "CheckboxGroup" | "checkbox_group" => CheckboxGroup,
            "RadioGroup" | "radio_group" => RadioGroup,
            "ToggleGroup" | "toggle_group" => ToggleGroup,
            "Toolbar" | "toolbar" => Toolbar,
            "Field" | "field" => Field,
            "Fieldset" | "fieldset" => Fieldset,
            "Form" | "form" => Form,
            "PinInput" | "pin_input" => PinInput,
            "Slider" | "slider" => Slider,
            "DragNumber" | "drag_number" => DragNumber,
            "Meter" if explicit => Meter,
            "ScrollBar" | "scroll_bar" => ScrollBar,
            "ScrollArea" | "scroll_area" => ScrollArea,
            "SplitPane" | "split_pane" => SplitPane,
            "Listbox" | "listbox" => Listbox,
            "Select" | "select" => Select,
            "Combobox" | "combobox" => Combobox,
            "Autocomplete" | "autocomplete" => Autocomplete,
            "CommandPalette" | "command_palette" => CommandPalette,
            "Collapsible" | "collapsible" => Collapsible,
            "Accordion" | "accordion" => Accordion,
            "Tabs" | "tabs" => Tabs,
            "Menu" | "menu" | "ContextMenu" | "context_menu" => Menu,
            "MenuBar" | "menu_bar" => MenuBar,
            "MenuItem" | "menu_item" => MenuItem,
            "MenuItemCheckbox" | "menu_item_checkbox" => MenuItemCheckbox,
            "MenuItemRadio" | "menu_item_radio" => MenuItemRadio,
            "RadialMenu" | "radial_menu" => RadialMenu,
            "Dialog" | "dialog" | "AlertDialog" | "alert_dialog" | "Sheet" | "sheet" | "Drawer"
            | "drawer" | "Popover" | "popover" | "Tooltip" | "tooltip" | "HoverCard"
            | "hover_card" => Overlay,
            "ToastViewport" | "toast_viewport" => ToastViewport,
            "TreeView" | "tree_view" => TreeView,
            "Carousel" | "carousel" => Carousel,
            "Typewriter" | "typewriter" => Typewriter,
            "SlotTransfer" | "slot_transfer" => SlotTransfer,
            "InputCapture" | "input_capture" => InputCapture,
            _ => return None,
        })
    }

    pub(crate) fn output_type(self, name: &str) -> Option<Ty> {
        use Controller::*;
        Some(match (self, name) {
            (Toggle | Switch | MenuItemCheckbox | MenuItemRadio, "value")
            | (
                Collapsible | Menu | Overlay | Select | Combobox | Autocomplete | CommandPalette,
                "open",
            )
            | (ToastViewport, "expanded") => TY_BOOL_ID,
            (Field | PinInput | InputCapture | RadialMenu, "value") => nullable(TY_STRING_ID),
            (Carousel, "page") => nullable(TY_INT_ID),
            (Meter | ScrollBar | SplitPane | DragNumber, "value") => TY_NUMBER_ID,
            _ => return None,
        })
    }

    pub(crate) fn property(self, property: &str) -> Option<NativeProperty> {
        // Authored types for the Base control descriptors. Unit-bearing forms
        // follow the authoring coercions applied before the controller reads them.
        use Controller::*;
        use NativeProperty::{Any, Exact, Keyword, Scalar, ScalarOr, Style};
        Some(match (self, property) {
            (
                Slider | Checkbox | CheckboxGroup | RadioGroup | ToggleGroup | Listbox | Select
                | Combobox | Autocomplete | Accordion | Tabs | TreeView,
                "value" | "default_value",
            )
            | (Carousel, "page" | "default_page")
            | (Menu, "placement_point") => Any,
            (
                RadioGroup | ToggleGroup | Toolbar | Slider | ScrollBar | SplitPane | Collapsible
                | Accordion | Tabs | Carousel,
                "orientation",
            ) => Keyword(&["horizontal", "vertical"]),
            (Slider, "collision") => Keyword(&["none", "push", "swap"]),
            (RadioGroup | Tabs, "activation") => Keyword(&["automatic", "manual"]),
            (ScrollBar | ScrollArea, "visibility") => Keyword(&["always", "hover", "scrolling"]),
            (PinInput, "pattern") => Keyword(&["numeric", "alphanumeric", "any"]),
            (Tabs, "selection_fallback") => Keyword(&["adjacent", "recent"]),
            (Tabs, "keep_lifecycle") => Keyword(&["keep", "release", "destroy"]),
            (Tabs, "indicator_space") => Keyword(&["layout", "transformed"]),
            (Button | HoldButton | Form | RadialMenu, "cue_asset") => Exact(TY_ASSET_CUE_ID),
            (Button | HoldButton | Form | RadialMenu, "cue_haptic") => Keyword(&[
                "none",
                "light",
                "medium",
                "heavy",
                "selection",
                "success",
                "warning",
                "error",
            ]),
            (Overlay, "side") => Keyword(&["top", "right", "bottom", "left"]),
            (Overlay, "align") => Keyword(&["start", "center", "end"]),
            (ToastViewport, "swipe_direction") => Keyword(&["left", "right", "up", "down"]),
            (TreeView, "selection_mode") => Keyword(&["single", "multiple"]),
            (DragNumber, "precision")
            | (PinInput, "length")
            | (TreeView, "row_capacity" | "row_overscan" | "drag_kind") => Exact(TY_INT_ID),
            (TextEdit, "value" | "text" | "content" | "default_value")
            | (Field | PinInput | InputCapture | RadialMenu, "value" | "default_value")
            | (HoldButton, "hold_key")
            | (Field, "required_message" | "error" | "error_code")
            | (DragNumber, "scrub_group" | "unit")
            | (Meter, "invalid_reading" | "value_text")
            | (CommandPalette, "query" | "presentation")
            | (Menu, "menu_group")
            | (MenuItemRadio, "group")
            | (Overlay, "warm_group")
            | (TreeView, "row_template")
            | (Typewriter, "text") => Exact(TY_STRING_ID),
            (Toggle | Switch | MenuItemCheckbox | MenuItemRadio, "value" | "default_value")
            | (Button | HoldButton | Combobox, "loading")
            | (Switch | RadioGroup, "enter_activates")
            | (Field, "required" | "valid")
            | (PinInput, "mask")
            | (
                DragNumber,
                "integer"
                | "log_scale"
                | "relative"
                | "hide_scrub_cursor"
                | "allow_empty"
                | "scrub_input"
                | "proportional"
                | "wrap_around"
                | "wheel_adjust"
                | "wheel_focus_required",
            )
            | (Listbox | Select | Combobox | ToggleGroup | Accordion, "multiple")
            | (ToggleGroup, "allow_empty")
            | (Combobox, "local_filter")
            | (
                Select | Combobox | MenuItem | MenuItemCheckbox | MenuItemRadio,
                "close_on_select",
            )
            | (
                Select | Combobox | Autocomplete | CommandPalette | Menu | Overlay | Collapsible,
                "open",
            )
            | (Menu | Overlay | Collapsible, "default_open")
            | (CommandPalette, "authored_results")
            | (Collapsible, "atomic_change")
            | (Accordion, "collapsible")
            | (Tabs, "dirty" | "lock_close_width")
            | (MenuItemRadio, "host_owned_group")
            | (RadialMenu, "drag_through")
            | (
                Overlay,
                "allow_alert_backdrop"
                | "sloppy_outside_press"
                | "interactive"
                | "follow_cursor"
                | "only_when_truncated"
                | "swipe"
                | "delegate_open"
                | "delegate_close"
                | "delegate_dismiss"
                | "trigger_wrapper"
                | "modal"
                | "auto_focus"
                | "dismiss_on_escape"
                | "dismiss_on_backdrop"
                | "dismiss_on_blur"
                | "dismiss_on_wheel",
            )
            | (ToastViewport, "expanded" | "default_expanded" | "swipe_motion")
            | (TreeView, "activate_on_click" | "swipe_toggle")
            | (Carousel, "loop" | "swipe")
            | (Typewriter, "paused" | "reduced_motion")
            | (SlotTransfer, "enabled" | "preview_rejected" | "drop_rejected")
            | (InputCapture, "allow_modifiers")
            | (TextEdit, "multiline" | "secret") => Exact(TY_BOOL_ID),
            (Slider | DragNumber | Meter, "min" | "max" | "minimum" | "maximum")
            | (Slider | DragNumber | ScrollBar | ScrollArea | SplitPane, "step")
            | (DragNumber | Meter | ScrollBar | SplitPane, "value" | "default_value")
            | (HoldButton, "hold_ms" | "decay_rate")
            | (Slider, "large_step" | "min_steps_between_values")
            | (DragNumber, "drag_speed" | "soft_min" | "soft_max" | "snap_step")
            | (Meter, "low" | "high" | "optimum")
            | (ScrollBar | ScrollArea, "min_thumb_length")
            | (ScrollBar, "content_size" | "viewport_size")
            | (
                SplitPane,
                "min_first" | "min_second" | "max_first" | "max_second" | "reset_ratio",
            )
            | (Select | Combobox | Autocomplete | Overlay, "placement_gap")
            | (Overlay, "placement_margin")
            | (Accordion, "heading_level")
            | (Overlay | ToastViewport | Carousel, "swipe_threshold")
            | (ToastViewport, "queue_capacity" | "visible_count" | "peek_size")
            | (Carousel, "slides_per_page" | "autoplay")
            | (Typewriter, "speed" | "punctuation_pause") => Scalar,
            (HoldButton, "cancel_threshold")
            | (TreeView, "row_height" | "indentation")
            | (RadialMenu, "deadzone" | "confirm_radius")
            | (Overlay, "scrim_blur") => ScalarOr(TY_LENGTH_ID),
            (RadialMenu, "start_angle") => ScalarOr(TY_ANGLE_ID),
            (Collapsible | Accordion, "reveal_duration")
            | (Tabs, "indicator_duration")
            | (Overlay, "delay_ms" | "close_delay" | "spring_load_delay") => {
                ScalarOr(TY_DURATION_ID)
            }
            (HoldButton, "hold_duration") | (Overlay, "delay") => Exact(TY_DURATION_ID),
            (CommandPalette, "placement_inset" | "backdrop_blur") => Exact(TY_LENGTH_ID),
            (Overlay | CommandPalette, "scrim_color")
            | (TextEdit, "placeholder_color" | "caret_color" | "selection_color") => {
                Exact(TY_COLOR_ID)
            }
            (
                TextEdit,
                "max_length"
                | "caret_blink_ms"
                | "commit"
                | "primary_enter_submit"
                | "clear_on_escape"
                | "select_all_on_focus"
                | "deselect_on_focus_loss"
                | "middle_mouse_paste"
                | "selectable"
                | "input_mode"
                | "enter_key_hint"
                | "ime_purpose",
            ) => Style,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum NativeProperty {
    Any,
    Style,
    Exact(Ty),
    Scalar,
    ScalarOr(Ty),
    Keyword(&'static [&'static str]),
}

impl NativeProperty {
    pub(super) fn hint(self) -> Option<Ty> {
        if let Self::Exact(ty @ (TY_LENGTH_ID | TY_DURATION_ID)) = self {
            Some(nullable(ty))
        } else {
            None
        }
    }
}

impl Checker<'_> {
    pub(super) fn validate_native_property(
        &mut self,
        site: Site,
        node: &SyntaxNode,
        name: &str,
        property: NativeProperty,
        value: &Expr,
    ) -> bool {
        let ty = base(value.ty);
        let scalar = matches!(ty, TY_INT_ID | TY_NUMBER_ID | TY_RATIO_ID);
        let valid = value.ty == TY_NULL_LITERAL
            || match property {
                NativeProperty::Any | NativeProperty::Style => true,
                NativeProperty::Exact(expected) => ty == expected,
                NativeProperty::Scalar => scalar,
                NativeProperty::ScalarOr(unit) => scalar || ty == unit,
                NativeProperty::Keyword(names) => {
                    let analysis = self.static_values();
                    matches!(ty, TY_STRING_ID | TY_U64_ID)
                        && !analysis.origins(value).flatten().any(|origin| {
                            expr::text(origin).is_some_and(|text| !names.contains(&text))
                                || base(origin.ty) == TY_U64_ID
                                    && analysis.scalar_origin(origin).is_some_and(|bits| {
                                        !names.iter().any(|name| bits == blake3_64(name.as_bytes()))
                                    })
                        })
                }
            };
        if !valid {
            let domain = match property {
                NativeProperty::Keyword(names) => names.join(", "),
                NativeProperty::Exact(ty) => match ty {
                    TY_INT_ID => "Int",
                    TY_BOOL_ID => "Bool",
                    TY_STRING_ID => "String",
                    TY_COLOR_ID => "Color",
                    TY_DURATION_ID => "Duration",
                    TY_LENGTH_ID => "Length",
                    _ => "the declared type",
                }
                .to_owned(),
                _ => "a scalar of the declared type".to_owned(),
            };
            self.error(site, node, "E205", format!("`{name}` expects {domain}"));
        }
        valid
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct NativeInputs(BTreeMap<String, Option<NativeInput>>);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct NativeInput {
    ty: Ty,
    mode: Option<bool>,
}

impl NativeInputs {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn apply(&mut self, checker: &Checker<'_>, name: &str, value: Option<&Expr>) {
        let mode_props = matches!(
            name,
            "multiple" | "integer" | "allow_empty" | "selection_mode"
        );
        if mode_props || matches!(name, "value" | "default_value" | "key" | "item_key") {
            let input = value.map(|value| NativeInput {
                ty: value.ty,
                mode: if name == "selection_mode" {
                    let analysis = checker.static_values();
                    analysis.known(value, |origin| {
                        expr::text(origin)
                            .map(|mode| mode == "multiple")
                            .or_else(|| {
                                analysis
                                    .scalar_origin(origin)
                                    .map(|bits| bits == blake3_64(b"multiple"))
                            })
                    })
                } else if mode_props {
                    checker.static_values().scalar(value).map(|bits| bits != 0)
                } else {
                    None
                },
            });
            self.0.insert(name.to_owned(), input);
        }
    }

    pub(super) fn spread(&mut self, inputs: &Self) {
        self.0
            .extend(inputs.0.iter().map(|(name, input)| (name.clone(), *input)));
    }

    fn mode(&self, key: &str, default: bool) -> Option<bool> {
        match self.0.get(key) {
            None
            | Some(Some(NativeInput {
                ty: TY_NULL_LITERAL,
                ..
            })) => Some(default),
            Some(input) => input.and_then(|input| input.mode),
        }
    }

    fn key_domain(&self) -> KeyDomain {
        let fallback = match self.0.get("key") {
            Some(Some(input)) if base(input.ty) == TY_STRING_ID => KeyDomain::Exact(TY_STRING_ID),
            Some(None) => KeyDomain::Unknown,
            _ => KeyDomain::Unspecified,
        };
        match self.0.get("item_key") {
            Some(Some(input)) if input.ty != TY_NULL_LITERAL => {
                let key = KeyDomain::of(input.ty);
                if optional(input.ty) {
                    key.merge(fallback)
                } else {
                    key
                }
            }
            Some(None) => KeyDomain::Unknown,
            _ => fallback,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
enum KeyDomain {
    #[default]
    Unspecified,
    Exact(Ty),
    Unknown,
}

impl KeyDomain {
    fn of(ty: Ty) -> Self {
        match base(ty) {
            ty @ (TY_STRING_ID | TY_INT_ID | TY_U64_ID) => Self::Exact(ty),
            _ => Self::Unknown,
        }
    }

    fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Unspecified, other) | (other, Self::Unspecified) => other,
            (Self::Exact(left), Self::Exact(right)) if left == right => self,
            _ => Self::Unknown,
        }
    }

    fn ty(self) -> Option<Ty> {
        if let Self::Exact(ty) = self {
            Some(ty)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Parts {
    count: Cardinality,
    key: KeyDomain,
}

impl Parts {
    const NONE: Self = Self {
        count: Cardinality::ZERO,
        key: KeyDomain::Unspecified,
    };

    fn add(self, other: Self) -> Self {
        Self {
            count: self.count.add(other.count),
            key: self.key.merge(other.key),
        }
    }

    fn either(self, other: Self) -> Self {
        Self {
            count: self.count.either(other.count),
            key: self.key.merge(other.key),
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct NativeEvents {
    controller: Option<Controller>,
    value: Option<Ty>,
    row_key: Option<Ty>,
    slider_list: Option<bool>,
    multiple: Option<bool>,
    integer: Option<bool>,
    allow_empty: bool,
}

impl Checker<'_> {
    fn native_part_key(&self, mut site: (u16, u32)) -> KeyDomain {
        // A part attached to a component lands on its resolved native root.
        while let Some(&callee) = self.checked.component_calls.get(&site) {
            let Some(root) = self
                .checked
                .owners
                .get(usize::from(callee))
                .and_then(|owner| {
                    self.checked
                        .structure
                        .verified_roots
                        .get(&(owner.module, owner.node.range().start))
                })
            else {
                return KeyDomain::Unknown;
            };
            site = (callee, root.syntax().range().start);
        }
        self.native_node_inputs
            .get(&site)
            .map_or(KeyDomain::Unspecified, NativeInputs::key_domain)
    }

    fn part_shapes(
        &self,
        owner: u16,
        syntax: &SyntaxNode,
        names: &[&str],
        exported: bool,
    ) -> Parts {
        match syntax.kind() {
            K::IfNode | K::MatchNode => branches(syntax)
                .map(|body| {
                    body.map_or(Parts::NONE, |body| {
                        self.part_shapes(owner, &body, names, exported)
                    })
                })
                .reduce(Parts::either)
                .unwrap_or(Parts::NONE),
            K::ForNode => {
                let mut parts = ast::ForNode::cast(syntax.clone())
                    .and_then(|node| node.body())
                    .map_or(Parts::NONE, |body| {
                        self.part_shapes(owner, body.syntax(), names, exported)
                    });
                if parts.count != Cardinality::ZERO {
                    parts.count = Cardinality::ANY;
                }
                parts
            }
            K::Slot if !exported && names.contains(&"thumb") => Parts {
                count: Cardinality::ANY,
                key: KeyDomain::Unspecified,
            },
            K::Node => {
                let Some(node) = ast::Node::cast(syntax.clone()) else {
                    return Parts::NONE;
                };
                let id = (owner, syntax.range().start);
                let call = self.checked.component_calls.get(&id).copied();
                let template = call.and_then(|id| self.checked.owners.get(usize::from(id)));
                let forward = |inner: &str| {
                    template.zip(call).map_or(Parts::NONE, |(template, owner)| {
                        self.part_shapes(owner, &template.node, &[inner], true)
                    })
                };
                let mut parts = Parts::NONE;
                for part in node.parts().filter(|part| !exported || part.is_exported()) {
                    if part
                        .name()
                        .is_some_and(|label| names.contains(&key(&label).as_str()))
                    {
                        let shape = if let Some(inner) = part.inner_part() {
                            forward(&key(&inner))
                        } else {
                            Parts {
                                count: Cardinality::ONE,
                                key: self.native_part_key(id),
                            }
                        };
                        parts = parts.add(shape);
                    }
                }
                for part in node
                    .items()
                    .filter_map(|item| ast::ExportPart::cast(item.syntax().clone()))
                {
                    if part
                        .name()
                        .is_some_and(|label| names.contains(&key(&label).as_str()))
                        && let Some(inner) = part.inner_part()
                    {
                        parts = parts.add(forward(&key(&inner)));
                    }
                }
                if !exported
                    && template.is_some_and(|template| {
                        ast::Component::cast(template.node.clone())
                            .is_some_and(|component| component.wraps().is_some())
                    })
                {
                    return parts;
                }
                node.body().map_or(parts, |body| {
                    parts.add(self.part_shapes(owner, body.syntax(), names, exported))
                })
            }
            K::Component | K::ComponentBody | K::Body | K::NodeBody | K::FillSlot | K::Slot => {
                syntax.children().fold(Parts::NONE, |parts, child| {
                    parts.add(self.part_shapes(owner, &child, names, exported))
                })
            }
            _ => Parts::NONE,
        }
    }

    pub(super) fn native_events(
        &self,
        owner: u16,
        controller: Controller,
        properties: &NativeInputs,
        body: &SyntaxNode,
    ) -> NativeEvents {
        use Controller::*;
        let values = ["value", "default_value"].map(|name| properties.0.get(name).copied());
        let value = values
            .into_iter()
            .flatten()
            .flatten()
            .map(|input| input.ty)
            .find(|&ty| ty != TY_NULL_LITERAL);
        let parts = match controller {
            Slider => &["thumb"][..],
            Tabs => &["tab"],
            TreeView | CheckboxGroup | ToggleGroup | RadioGroup | Menu | MenuItem | MenuBar => {
                &["item"]
            }
            Listbox | Select | Combobox | CommandPalette => &["option"],
            SlotTransfer => &["slot"],
            _ => &[],
        };
        let parts = if parts.is_empty() {
            Parts::NONE
        } else {
            self.part_shapes(owner, body, parts, false)
        };
        let row_key = values
            .into_iter()
            .flatten()
            .fold(parts.key, |keys, input| {
                keys.merge(match input {
                    Some(input) if input.ty == TY_NULL_LITERAL => KeyDomain::Unspecified,
                    Some(input) => {
                        KeyDomain::of(self.checked.types.list_elem(input.ty).unwrap_or(input.ty))
                    }
                    None => KeyDomain::Unknown,
                })
            })
            .ty();
        NativeEvents {
            controller: Some(controller),
            value,
            row_key,
            slider_list: (controller == Slider)
                .then(|| self.slider_list(parts.count, values.into_iter().flatten()))
                .flatten(),
            multiple: if controller == TreeView {
                properties.mode("selection_mode", false)
            } else {
                properties.mode("multiple", false)
            },
            integer: properties.mode("integer", false),
            allow_empty: properties.mode("allow_empty", controller == ToggleGroup) != Some(false)
                || values
                    .into_iter()
                    .flatten()
                    .any(|input| input.is_none_or(|input| optional(input.ty))),
        }
    }

    fn slider_list(
        &self,
        thumbs: Cardinality,
        values: impl Iterator<Item = Option<NativeInput>>,
    ) -> Option<bool> {
        if thumbs.min >= 2 {
            return Some(true);
        }
        let mut list = false;
        let mut scalar = false;
        let mut may_be_absent = true;
        for input in values {
            let ty = input?.ty;
            if ty == TY_NULL_LITERAL {
                continue;
            }
            if self.checked.types.list_elem(ty).is_some() {
                list = true;
            } else if matches!(base(ty), TY_INT_ID | TY_NUMBER_ID | TY_RATIO_ID) {
                scalar = true;
            } else {
                return None;
            }
            if !optional(ty) {
                may_be_absent = false;
                break;
            }
        }
        scalar |= may_be_absent;
        list |= scalar && thumbs.max >= 2;
        match (scalar, list) {
            (true, false) => Some(false),
            (false, true) => Some(true),
            _ => None,
        }
    }

    pub(super) fn native_event_arguments(
        &mut self,
        site: Site,
        handler: &ast::On,
        context: NativeEvents,
        event: &str,
    ) -> Result<Option<PortArguments>, ()> {
        use Controller::*;
        let Some(controller) = context.controller else {
            return Ok(None);
        };
        let fields = || {
            handler
                .binding_fields()
                .take_while(|field| !field.is_rest())
        };
        let value = |default| context.value.unwrap_or(default);
        let node = handler.syntax();
        let list = |this: &mut Self, element| {
            let ty = this.checked.types.list(element);
            this.type_result(ty, site, node).ok_or(())
        };
        let dynamic = |this: &mut Self, mode| {
            if fields().any(|field| {
                field
                    .binder()
                    .is_some_and(|binder| binder.identifier().is_some())
            }) {
                this.error(
                    site,
                    node,
                    "E205",
                    format!("cannot bind `{event}` payload with dynamic `{mode}`"),
                );
                Err(())
            } else {
                Ok(None)
            }
        };
        let needs_key = matches!(
            (controller, event),
            (Tabs, "change" | "close")
                | (
                    TreeView,
                    "rename"
                        | "activate"
                        | "expand"
                        | "toggle"
                        | "delete"
                        | "drop"
                        | "change"
                        | "select"
                )
                | (
                    Listbox | Select | Combobox | ToggleGroup,
                    "change" | "select"
                )
                | (Accordion, "change")
                | (CheckboxGroup | RadioGroup, "change")
                | (Menu | MenuItem | MenuBar | CommandPalette, "select")
                | (SlotTransfer, "pickup" | "cancel" | "transfer" | "preview")
        );
        if matches!(
            (controller, event),
            (
                TreeView | Listbox | Select | Combobox | ToggleGroup,
                "change" | "select"
            )
        ) && context.multiple.is_none()
        {
            return dynamic(
                self,
                if controller == TreeView {
                    "selection_mode"
                } else {
                    "multiple"
                },
            );
        }
        let row_key = match context.row_key {
            Some(ty) => ty,
            None if needs_key && !(controller == Accordion && context.value.is_some()) => {
                return dynamic(self, "RowKey type");
            }
            None => TY_NULL_LITERAL,
        };
        let optional_key = nullable(row_key);
        let selected_key = if context.value == Some(row_key) {
            row_key
        } else {
            optional_key
        };
        let arguments: &[(&str, Ty)] = match (controller, event) {
            (Tabs, "close") => &[("key", row_key)],
            (TreeView, "rename") => &[("key", row_key), ("label", TY_STRING_ID)],
            (TreeView, "activate") => &[("key", row_key)],
            (TreeView, "expand") => &[("key", row_key), ("expanded", TY_BOOL_ID)],
            (TreeView, "toggle") => &[("key", row_key), ("checked", TY_BOOL_ID)],
            (TreeView, "delete") => &[("keys", list(self, row_key)?)],
            // Native dispatch reads object fields by name. Shared fields work
            // for either shape, and each variant has its own positional order.
            (TreeView, "drop")
                if fields().count() > 3
                    || fields().any(|field| {
                        field.key().is_some_and(|field| {
                            matches!(
                                key(&field).as_str(),
                                "external" | "kind" | "handles" | "text"
                            )
                        })
                    }) =>
            {
                &[
                    ("external", TY_BOOL_ID),
                    ("kind", TY_U64_ID),
                    ("handles", list(self, TY_U64_ID)?),
                    ("text", nullable(TY_STRING_ID)),
                    ("target", row_key),
                    ("zone", TY_STRING_ID),
                ]
            }
            (TreeView, "drop") => &[
                ("sources", list(self, row_key)?),
                ("target", row_key),
                ("zone", TY_STRING_ID),
            ],
            (TreeView | Listbox | Select | Combobox | ToggleGroup, "change" | "select") => {
                match context.multiple {
                    Some(true) => &[("keys", list(self, row_key)?)],
                    Some(false) if controller == ToggleGroup && context.allow_empty => {
                        &[("key", optional_key)]
                    }
                    Some(false) => &[("key", selected_key)],
                    None => {
                        return dynamic(
                            self,
                            if controller == TreeView {
                                "selection_mode"
                            } else {
                                "multiple"
                            },
                        );
                    }
                }
            }
            (Accordion, "change") => {
                if let Some(value) = context.value {
                    &[("value", value)]
                } else {
                    match context.multiple {
                        Some(true) => &[("keys", list(self, row_key)?)],
                        Some(false) => &[("key", optional_key)],
                        None => return dynamic(self, "multiple"),
                    }
                }
            }
            (CheckboxGroup, "change") => &[("keys", list(self, row_key)?)],
            (Tabs | RadioGroup, "change") => &[("key", selected_key)],
            (Menu | MenuItem | MenuBar | CommandPalette, "select") => &[("key", optional_key)],
            (SlotTransfer, "pickup" | "cancel") => &[("key", row_key)],
            (SlotTransfer, "transfer" | "preview") => &[("from", row_key), ("to", row_key)],
            (Overlay | Menu | CommandPalette, "dismiss")
            | (InputCapture, "cancel")
            | (Form, "submit") => &[],
            (
                Overlay | Menu | Collapsible | Select | Combobox | Autocomplete | CommandPalette,
                "open_change",
            ) => &[("open", TY_BOOL_ID)],
            (Toggle | Checkbox | MenuItemCheckbox | MenuItemRadio, "change") => {
                &[("value", value(nullable(TY_BOOL_ID)))]
            }
            (Switch, "change") => &[("value", TY_BOOL_ID)],
            (TextEdit | PinInput | RadialMenu | InputCapture, "change") => {
                &[("value", TY_STRING_ID)]
            }
            (Autocomplete | Field, "change") => &[("value", value(TY_STRING_ID))],
            (PinInput, "complete") | (Combobox, "create") => &[("value", TY_STRING_ID)],
            (Slider, "change") => &[(
                "value",
                match context.slider_list {
                    Some(true) => list(self, TY_NUMBER_ID)?,
                    Some(false) => TY_NUMBER_ID,
                    None => return dynamic(self, "Slider value shape"),
                },
            )],
            (DragNumber, "change") => {
                let ty = match context.integer {
                    Some(true) => TY_INT_ID,
                    Some(false) => TY_NUMBER_ID,
                    None => return dynamic(self, "integer"),
                };
                let ty = if context.allow_empty {
                    nullable(ty)
                } else {
                    ty
                };
                &[("value", ty)]
            }
            (ScrollBar | SplitPane, "change") => &[("value", TY_NUMBER_ID)],
            (Carousel, "change") => &[("page", TY_INT_ID)],
            (ToastViewport, "expanded_change") => &[("expanded", TY_BOOL_ID)],
            _ => return Ok(None),
        };
        Ok(Some(
            arguments
                .iter()
                .map(|&(key, ty)| (Some(key.to_owned()), ty))
                .collect(),
        ))
    }
}
