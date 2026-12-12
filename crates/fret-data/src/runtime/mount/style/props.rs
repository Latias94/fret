//! Maps authored properties to layout, paint, semantics, and controller inputs.

use crate::UiValue;
use fret_core::{
    NodeId, NodeKind, NodeStyle, PseudoState, UiTree,
    layout::{
        ContainerQueryLayout, ContainerTopology, DisplayMode, EdgeInsets, LayoutDirection, Length,
        Overflow,
    },
    semantics::{AriaCurrent as Current, Orientation, SemanticsRole, SortDirection},
    text::{EnterKeyHint, ImePurpose, InputMode, TextEditConfig},
};
use fret_loader::{
    MountProfile, TAINT_PUBLIC, blake3_64,
    schema::{
        AnchorKeyword, BorderStyleKeyword, BuiltinProp, PixelSnapKeyword, SamplingKeyword,
        ScrollAxisKeyword, border_edge_record, insets_record, split_scope_record,
    },
};

use super::super::{
    Binding, BundleError, FretBundle, Retained, motion, mount_error, paint, rom, tree_error, vm,
};
use super::{
    Inputs, Projection,
    computed::{axis, computed_length, grid_tracks, simple_sizing},
    text_reveal::TextReveal,
};

pub(in crate::runtime::mount) fn primitive(symbol: &str, flags: u16) -> (NodeKind, NodeStyle) {
    let mut style = NodeStyle::default();
    style.topology = Some(match symbol {
        "row" | "menu_bar" => ContainerTopology::Row,
        "col" | "scroll" | "scroll_view" | "toast_viewport" => ContainerTopology::Col,
        "flow" => ContainerTopology::Flow,
        "grid" => ContainerTopology::Grid,
        "stack" | "hud_layer" => ContainerTopology::Stack,
        _ => ContainerTopology::Frame,
    });
    if matches!(symbol, "scroll" | "scroll_view") {
        style.overflow_y = Overflow::Scroll;
        style.overscroll_behavior = fret_core::layout::OverscrollBehavior::Contain;
    }
    if matches!(
        symbol,
        "text" | "rich" | "rich_text" | "icon" | "image" | "spacer" | "divider"
    ) {
        style.pointer_filter = fret_core::PointerFilter::IgnoreSelf;
    }
    if flags & rom::NODE_SECRET != 0 {
        style.overflow_x = Overflow::Clip;
        style.overflow_y = Overflow::Clip;
    }
    if symbol == "hud_layer" {
        style.w = Some(fret_core::layout::AxisSizing::Fr(1.0));
        style.h = style.w;
        style.pointer_filter = fret_core::PointerFilter::IgnoreSelf;
    }
    let editor = text_editor_config(symbol);
    if editor.is_some() || symbol == "button" {
        style.focus_mode = fret_core::FocusMode::All;
    }
    if symbol == "render_slot" {
        style.pointer_filter = fret_core::PointerFilter::IgnoreSelf;
    }
    if symbol == "host_slot" {
        style.pointer_filter = fret_core::PointerFilter::Stop;
    }
    let kind = if flags & rom::NODE_TEXT != 0
        || editor.is_some()
        || matches!(symbol, "text" | "rich" | "rich_text")
    {
        NodeKind::Text(Default::default())
    } else if matches!(symbol, "canvas" | "render_slot") {
        NodeKind::RenderSlot { id: 0 }
    } else if matches!(symbol, "sprite" | "nine_slice") {
        NodeKind::Sprite {
            texture: fret_render::TextureId(0),
            uv: fret_render::UvRect::FULL,
            nine_slice: None,
        }
    } else if symbol == "viewport" {
        NodeKind::viewport(None, fret_render::UvRect::FULL, false)
    } else {
        NodeKind::Box
    };
    (kind, style)
}

pub(in crate::runtime::mount) fn text_editor_config(symbol: &str) -> Option<TextEditConfig> {
    let multiline = match symbol {
        "text_input" | "TextInput" => false,
        "text_area" | "TextArea" => true,
        _ => return None,
    };
    Some(TextEditConfig::default().with(|config| config.multiline = multiline))
}

pub(super) fn project_editor_config(
    config: &mut TextEditConfig,
    name: &str,
    value: vm::ValueRef<'_>,
) {
    match name {
        "multiline" => config.multiline = value.as_bool().unwrap_or(config.multiline),
        "select_all_on_focus" => config.select_all_on_focus = value.as_bool().unwrap_or_default(),
        "deselect_on_focus_loss" => {
            config.deselect_on_focus_loss =
                value.as_bool().unwrap_or(config.deselect_on_focus_loss);
        }
        "middle_mouse_paste" => config.middle_mouse_paste = value.as_bool().unwrap_or_default(),
        "primary_enter_submit" => {
            config.submit_on_primary_enter = value.as_bool().unwrap_or_default()
        }
        "clear_on_escape" => config.clear_on_escape = value.as_bool().unwrap_or_default(),
        "max_length" => config.max_length = value.as_i64().and_then(|n| usize::try_from(n).ok()),
        "caret_blink_ms" => {
            config.caret_blink_interval_ms = value.as_i64().and_then(|n| u32::try_from(n).ok());
        }
        "ime_purpose" => {
            config.ime_purpose = enum_value(
                value,
                &[
                    ("normal", ImePurpose::Normal),
                    ("password", ImePurpose::Password),
                    ("number", ImePurpose::Number),
                    ("decimal", ImePurpose::Decimal),
                    ("email", ImePurpose::Email),
                    ("url", ImePurpose::Url),
                    ("phone", ImePurpose::Phone),
                    ("search", ImePurpose::Search),
                ],
            )
            .unwrap_or(config.ime_purpose);
        }
        "input_mode" => {
            config.input_mode = InputMode::AUTHORED_NAMES
                .iter()
                .copied()
                .find(|name| variant(value, name))
                .and_then(InputMode::named);
        }
        "enter_key_hint" => {
            config.enter_key_hint = EnterKeyHint::AUTHORED_NAMES
                .iter()
                .copied()
                .find(|name| variant(value, name))
                .and_then(EnterKeyHint::named);
        }
        _ => {}
    }
}

pub(in crate::runtime::mount) fn property_key(tag: &str, name: &str) -> smol_str::SmolStr {
    if !name.contains('_') {
        return crate::schema::canonical_property(tag, name).into();
    }
    let mut normalized = smol_str::SmolStrBuilder::new();
    for (index, segment) in name.split('_').enumerate() {
        if index != 0 {
            normalized.push('-');
        }
        normalized.push_str(segment);
    }
    let normalized = normalized.finish();
    let canonical = crate::schema::canonical_property(tag, &normalized);
    if canonical == normalized.as_str() {
        normalized
    } else {
        canonical.into()
    }
}

pub(in crate::runtime::mount) fn property_matches(tag: &str, name: &str, key: &str) -> bool {
    let name = match name {
        "color_matrix" => "color-matrix",
        "focus_mode" => "focus-mode",
        _ => name,
    };
    crate::schema::canonical_property(tag, name)
        .bytes()
        .map(|byte| if byte == b'_' { b'-' } else { byte })
        .eq(key.bytes())
}

pub(super) fn authored_state(prop: BuiltinProp) -> Option<PseudoState> {
    use BuiltinProp::*;
    Some(match prop {
        Disabled => PseudoState::DISABLED,
        ReadOnly | Readonly => PseudoState::READ_ONLY,
        Selected => PseudoState::SELECTED,
        Checked => PseudoState::CHECKED,
        AriaInvalid | A11yInvalid => PseudoState::INVALID,
        _ => return None,
    })
}

impl Projection<'_> {
    pub(super) fn project_pseudo(&mut self, flag: PseudoState, enabled: Option<bool>) {
        if let Some(enabled) = enabled {
            self.local_pseudo_mask.insert(flag);
            self.local_pseudo_bits.set(flag, enabled);
        }
    }

    pub(super) fn apply_builtin(
        &mut self,
        prop: BuiltinProp,
        binding: Binding,
        input: &Inputs<'_>,
        node: &Retained,
        value: vm::ValueRef<'_>,
        tree: &mut vm::Scratch<'_>,
    ) -> Result<(), BundleError> {
        use BuiltinProp::*;
        use fret_core::layout::{FlexDirection, GridPlacement, Line};

        let (bundle, _) = input.image();
        let defaults = &node.defaults.style;
        let density = self.units.density;
        let null = value.is_null() == Ok(true);
        match prop {
            Key => {
                if node.parent.is_none() {
                    return Ok(());
                }
                use fret_core::value::NodeKey;

                let previous = tree.tree().key(node.node);
                let key = node_key(value, bundle, tree);
                if previous.and_then(NodeKey::decode) != key {
                    self.key = Some(key.map(NodeKey::encode));
                }
            }
            DragPreview => self.drag_preview = input.handle(value),
            Draggable
            | DragKind
            | DragHandle
            | DragEffect
            | DropKinds
            | DropZones
            | DropAllowUiDescendant => {
                let key = property_key(&node.tag, prop.as_str());
                let value = if prop == DragEffect {
                    authored_name(value, &["move", "copy", "link"]).map(UiValue::from)
                } else if prop == DropZones {
                    authored_name(
                        value,
                        &[
                            "inside",
                            "horizontal",
                            "vertical",
                            "vertical_split",
                            "vertical_inset",
                        ],
                    )
                    .map(|name| UiValue::from(name.replace('_', "-")))
                } else {
                    super::super::events::host_value(value, &input.mount.record_fields, tree, 0)
                };
                self.drag_properties.retain(|(name, _)| name != &key);
                if let Some(value) = value {
                    self.drag_properties.push((key, value));
                }
            }
            Len => {
                if node.tag != "spacer" {
                    return Ok(());
                }
                let next = axis(&mut self.style, value, self.units.density);
                if spacer_horizontal(node.node, tree.tree()) {
                    self.style.w = next;
                } else {
                    self.style.h = next;
                }
            }
            SplitScope => self.split = self.split_config(value),
            Role | A11yRole => {
                self.semantic_role = authored_name(value, SemanticsRole::AUTHORED_NAMES)
                    .and_then(SemanticsRole::from_name)
                    .or_else(|| {
                        enum_value(
                            value,
                            &[
                                ("column_header", SemanticsRole::ColumnHeader),
                                ("list_item", SemanticsRole::ListItem),
                                ("tree_item", SemanticsRole::TreeItem),
                                ("grid_cell", SemanticsRole::GridCell),
                                ("menu_bar", SemanticsRole::MenuBar),
                                ("menu_item", SemanticsRole::MenuItem),
                                ("menu_item_checkbox", SemanticsRole::MenuItemCheckBox),
                                ("menu_item_radio", SemanticsRole::MenuItemRadio),
                                ("radio_group", SemanticsRole::RadioGroup),
                                ("tab_list", SemanticsRole::Tabs),
                                ("tab_panel", SemanticsRole::TabPanel),
                                ("spin_button", SemanticsRole::SpinButton),
                                ("alert_dialog", SemanticsRole::AlertDialog),
                                ("progress_bar", SemanticsRole::ProgressIndicator),
                            ],
                        )
                    });
            }
            A11yLabel | AriaLabel => {
                self.semantic_label = Some(
                    value
                        .as_text()
                        .and_then(|text| text.resolve(tree, bundle.text_bytes()))
                        .map(smol_str::SmolStr::new),
                );
            }
            A11yDescription | Description => {
                self.semantic_description = Some(
                    value
                        .as_text()
                        .and_then(|text| text.resolve(tree, bundle.text_bytes()))
                        .map(smol_str::SmolStr::new),
                );
            }
            TestId => {
                self.semantic_test_id = Some(
                    value
                        .as_text()
                        .and_then(|text| text.resolve(tree, bundle.text_bytes()))
                        .map(smol_str::SmolStr::new),
                );
            }
            Disabled | ReadOnly | Readonly | Selected | Checked => {
                self.project_pseudo(authored_state(prop).ok_or(rom::INVALID)?, value.as_bool());
            }
            A11yKeyshortcuts | AriaKeyshortcuts => {
                self.semantic_keyshortcuts = Some(
                    value
                        .as_text()
                        .and_then(|text| text.resolve(tree, bundle.text_bytes()))
                        .map(smol_str::SmolStr::new),
                );
            }
            A11yLive | AriaLive => {
                use fret_core::semantics::LiveRegion as L;
                self.semantic_live = enum_value(
                    value,
                    &[
                        ("off", None),
                        ("polite", Some(L::Polite)),
                        ("assertive", Some(L::Assertive)),
                    ],
                );
            }
            AriaBusy => self.semantic_busy = value.as_bool(),
            AriaExpanded => self.semantic_expanded = Some(value.as_bool()),
            AriaRequired => self.semantic_required = Some(value.as_bool()),
            AriaErrormessage => self.semantic_error_message = Some(input.handle(value)),
            AriaOrientation => {
                self.semantic_orientation = Some(enum_value(
                    value,
                    &[
                        ("horizontal", Orientation::Horizontal),
                        ("vertical", Orientation::Vertical),
                    ],
                ));
            }
            AriaSort => {
                self.semantic_sort = Some(enum_value(
                    value,
                    &[
                        ("none", SortDirection::None),
                        ("ascending", SortDirection::Ascending),
                        ("descending", SortDirection::Descending),
                        ("other", SortDirection::Other),
                    ],
                ));
            }
            AriaCurrent => {
                self.semantic_current = Some(
                    value
                        .as_bool()
                        .map(|current| {
                            if current {
                                Current::True
                            } else {
                                Current::False
                            }
                        })
                        .or_else(|| {
                            enum_value(
                                value,
                                &[
                                    ("page", Current::Page),
                                    ("step", Current::Step),
                                    ("location", Current::Location),
                                    ("date", Current::Date),
                                    ("time", Current::Time),
                                ],
                            )
                        }),
                );
            }
            AriaRoledescription => {
                self.semantic_role_description = Some(
                    value
                        .as_text()
                        .and_then(|text| text.resolve(tree, bundle.text_bytes()))
                        .map(smol_str::SmolStr::new),
                );
            }
            AriaValuetext => {
                self.semantic_value = Some(
                    value
                        .as_text()
                        .and_then(|text| text.resolve(tree, bundle.text_bytes()))
                        .map(smol_str::SmolStr::new),
                );
            }
            AriaValuenow | AriaValuemin | AriaValuemax => {
                let index = if prop == AriaValuenow {
                    0
                } else if prop == AriaValuemin {
                    1
                } else {
                    2
                };
                self.semantic_range[index] = Some(
                    value
                        .as_f64()
                        .or_else(|| value.as_i64().map(|value| value as f64))
                        .filter(|value| value.is_finite()),
                );
            }
            A11y => self.semantic_hidden = variant(value, "decorative"),
            LabelledBy | AriaLabelledBy | AriaLabelledby => {
                self.labelled_by = Some(input.handle(value))
            }
            DescribedBy | AriaDescribedBy | AriaDescribedby => {
                self.described_by = Some(input.handle(value))
            }
            ForwardFocus => self.forward_focus = Some(input.handle(value)),
            ClearText => self.clear_text = Some(input.handle(value)),
            AriaHidden => self.semantic_hidden = value.as_bool().unwrap_or(false),
            AriaInvalid | A11yInvalid => {
                self.semantic_invalid = value.as_bool();
                self.project_pseudo(PseudoState::INVALID, self.semantic_invalid);
            }
            Color => {
                let flag = fret_core::runtime::LayoutNodeFlags::OVERRIDE_COLOR;
                if let Some(color) = value.as_color() {
                    self.style.text_color = color;
                    if node.tag == "icon" {
                        self.style.tint = color;
                    }
                    self.typography.overrides.insert(flag);
                } else if value.is_null() == Ok(true) {
                    self.style.text_color = node.defaults.style.text_color;
                    if node.tag == "icon" {
                        self.style.tint = node.defaults.style.tint;
                    }
                    self.typography.overrides.remove(flag);
                }
            }
            TypographyBoundary => self.typography_reset = variant(value, "reset"),
            TextOutline => {
                // Verified record members are in lexical key order.
                self.typography.stroke = (|| {
                    let mut width = self.pixels(value.field(1)?)?.max(0.0);
                    if input.layer.is_some() {
                        width = width.min(4.0 * self.units.density);
                    }
                    Some(fret_core::text::TextStroke {
                        width,
                        color: value.field(0)?.as_color()?,
                    })
                })();
            }
            Outline => {
                // Record members are sorted by name: color, optional offset, width.
                let ring = (|| {
                    let len = value.len()?;
                    let color = value.field(0)?.as_color()?;
                    let width = self.pixels(value.field(len.checked_sub(1)?)?)?.max(0.0);
                    let offset = if len == 3 {
                        value
                            .field(1)
                            .and_then(|value| self.pixels(value))
                            .unwrap_or(0.0)
                    } else {
                        0.0
                    };
                    let limit = if input.layer.is_some() {
                        8.0 * self.units.density
                    } else {
                        f32::MAX
                    };
                    Some((color, width.min(limit), offset.clamp(-limit, limit)))
                })();
                if ring.is_some() || self.style.decoration.is_some() {
                    let (color, width, offset) = ring.unwrap_or_default();
                    let paint = self.style.decoration.get_or_insert_default();
                    paint.ring_color = color;
                    paint.ring_width = width;
                    paint.ring_offset = offset;
                }
            }
            BoxShadow => {
                let limit = input.layer.map(|layer| layer.summary.max_blur_radius_dp);
                let shadow = paint::box_shadow(
                    value,
                    self.units.density,
                    self.units.view.root_font_size,
                    limit,
                );
                if let Some(shadow) = shadow
                    && limit.is_some()
                {
                    let radius_dp = shadow.blur / self.units.density.max(f32::MIN_POSITIVE);
                    self.mod_usage.blur_radius_dp = self.mod_usage.blur_radius_dp.max(radius_dp);
                    self.mod_usage.resources.offscreen_layers += u32::from(radius_dp > 0.0);
                }
                if shadow.is_some() || self.style.decoration.is_some() {
                    let paint = self.style.decoration.get_or_insert_default();
                    paint.shadows.clear();
                    paint.shadows.extend(shadow);
                }
            }
            ClipPath => self.style.clip_path = paint::clip_path(value, self.units.density),
            TextShadow => {
                use fret_loader::schema::text_shadow_record as fields;
                self.typography.shadow = (|| {
                    let (color, x, y) = match value.len()? {
                        3 => (fields::COLOR_3, fields::X_3, fields::Y_3),
                        4 => {
                            // The core glyph shadow currently paints color and offset.
                            let _blur = value.field(fields::BLUR_4)?;
                            (fields::COLOR_4, fields::X_4, fields::Y_4)
                        }
                        _ => return None,
                    };
                    let mut offset = [self.pixels(value.field(x)?)?, self.pixels(value.field(y)?)?];
                    if input.layer.is_some() {
                        offset = offset
                            .map(|n| n.clamp(-8.0 * self.units.density, 8.0 * self.units.density));
                    }
                    Some(fret_core::text::TextShadow {
                        offset,
                        color: value.field(color)?.as_color()?,
                    })
                })();
            }
            Cursor => {
                if let Some(asset) = value
                    .as_asset()
                    .and_then(|id| bundle.asset(id))
                    .filter(|asset| asset.kind == 5)
                {
                    self.cursor_asset = Some(asset.digest);
                    self.style.cursor = input.mount.cursors.get(&asset.digest).copied();
                } else {
                    self.cursor_asset = None;
                    self.style.cursor = authored_name(value, fret_core::CursorIcon::AUTHORED_NAMES)
                        .or_else(|| {
                            value
                                .as_text()
                                .and_then(|text| text.resolve(tree, bundle.text_bytes()))
                        })
                        .and_then(fret_core::CursorIcon::from_name);
                }
            }
            MaxLines => {
                self.max_lines = value
                    .as_i64()
                    .and_then(|n| u16::try_from(n).ok())
                    .and_then(std::num::NonZeroU16::new)
            }
            Truncate => {
                self.truncate = value.as_bool().unwrap_or(false) || variant(value, "ellipsis")
            }
            VisibleChars => self.text_reveal.project_chars(value),
            VisibleRatio => self.text_reveal.project_ratio(value),
            VisibleCharsMode => self.text_reveal.project_mode(value, bundle, tree),
            TextEffect => self.text_reveal.project_effect(value, bundle, tree),
            CaretColor => TextReveal::project_color(&mut self.text_reveal.caret_color, value),
            SelectionColor => {
                TextReveal::project_color(&mut self.text_reveal.selection_color, value)
            }
            PlaceholderColor => {
                TextReveal::project_color(&mut self.text_reveal.placeholder_color, value)
            }
            Selectable => {
                self.selectable = value.as_bool().unwrap_or(false);
            }
            Hit => {
                use fret_core::PointerFilter as P;
                self.hit = enum_value(
                    value,
                    &[
                        ("opaque", P::Stop),
                        ("force", P::Stop),
                        ("passthrough", P::IgnoreSelf),
                        ("none", P::IgnoreTree),
                    ],
                );
            }
            Transform | X | Y | Rotate | Scale | ScaleX | ScaleY | Pivot | OriginX | OriginY => {
                if let Some(prop) = fret_loader::schema::AnimProp::from_name(prop.as_str()) {
                    motion::project_transform(&mut self.transform, prop, value, input, self.units);
                }
            }
            Id => {
                if node.tag != "render_slot" {
                    return Ok(());
                }
                if let Some(id) = value.as_i64().and_then(|id| u32::try_from(id).ok()) {
                    let kind = NodeKind::RenderSlot { id };
                    if tree.tree().kind(node.node) != Some(&kind) {
                        tree.live()
                            .ok_or(rom::INVALID)?
                            .node_mut(node.node)
                            .map_err(tree_error)?
                            .set_kind(kind)
                            .map_err(tree_error)?;
                    }
                }
            }
            W | H | Size => {
                self.computed
                    .project_axes(&mut self.style, [prop != H, prop != W], value, density)
            }
            OffsetX | OffsetY => self.computed.project_offset(
                &mut self.style,
                usize::from(prop == OffsetY),
                value,
                density,
            ),
            Display => self.style.display_mode = display_mode(value),
            Visible => {
                if let Some(visible) = value.as_bool() {
                    self.hidden = !visible;
                }
            }
            Direction => {
                self.style.direction = if variant(value, "rtl") {
                    LayoutDirection::Rtl
                } else if variant(value, "ltr") {
                    LayoutDirection::Ltr
                } else {
                    LayoutDirection::Inherit
                };
            }
            AspectRatio => self.style.aspect_ratio = number(value).filter(|&n| n > 0.0),
            Gap => {
                self.style.gap = value
                    .as_length()
                    .and_then(|length| computed_length(&mut self.style, length, density))
                    .unwrap_or(defaults.gap)
            }
            GapX | ColumnGap => {
                self.style.column_gap = value
                    .as_length()
                    .and_then(|length| computed_length(&mut self.style, length, density))
            }
            GapY | RowGap => {
                self.style.row_gap = value
                    .as_length()
                    .and_then(|length| computed_length(&mut self.style, length, density))
            }
            Pad | Padding | Margin | Inset | HitSlop => {
                let default = if matches!(prop, Pad | Padding) {
                    defaults.padding
                } else if prop == Margin {
                    defaults.margin
                } else if prop == Inset {
                    defaults.inset
                } else {
                    defaults.hit_slop
                };
                let edges = if null {
                    default
                } else {
                    inset_record(value, default, |value| {
                        computed_length(&mut self.style, value.as_length()?, density)
                    })
                };
                if matches!(prop, Pad | Padding) {
                    self.style.padding = edges;
                } else if prop == Margin {
                    self.style.margin = edges;
                } else if prop == Inset {
                    self.style.inset = edges;
                } else {
                    self.style.hit_slop = edges;
                }
            }
            PadX | PadY | PadStart | PadEnd | PadTop | PadBottom | MarginX | MarginY
            | MarginStart | MarginEnd | MarginTop | MarginBottom | InsetStart | InsetEnd
            | InsetTop | InsetBottom => {
                let length = value
                    .as_length()
                    .and_then(|length| computed_length(&mut self.style, length, density));
                if length.is_none() && !null {
                    return Ok(());
                }
                let (edges, default) =
                    if matches!(prop, PadX | PadY | PadStart | PadEnd | PadTop | PadBottom) {
                        (&mut self.style.padding, defaults.padding)
                    } else if matches!(
                        prop,
                        MarginX | MarginY | MarginStart | MarginEnd | MarginTop | MarginBottom
                    ) {
                        (&mut self.style.margin, defaults.margin)
                    } else {
                        (&mut self.style.inset, defaults.inset)
                    };
                if matches!(prop, PadX | MarginX | PadStart | MarginStart | InsetStart) {
                    edges.start = length.unwrap_or(default.start);
                }
                if matches!(prop, PadX | MarginX | PadEnd | MarginEnd | InsetEnd) {
                    edges.end = length.unwrap_or(default.end);
                }
                if matches!(prop, PadY | MarginY | PadTop | MarginTop | InsetTop) {
                    edges.top = length.unwrap_or(default.top);
                }
                if matches!(
                    prop,
                    PadY | MarginY | PadBottom | MarginBottom | InsetBottom
                ) {
                    edges.bottom = length.unwrap_or(default.bottom);
                }
            }
            Dir | Axis => {
                if let Some(axis) = value.as_u64().and_then(ScrollAxisKeyword::from_hash) {
                    if self.style.topology == Some(ContainerTopology::Flow) {
                        self.style.flow_axis = flow_axis(axis);
                    } else if prop == Axis && matches!(node.tag.as_str(), "scroll_view" | "scroll")
                    {
                        use ScrollAxisKeyword as A;
                        use fret_core::layout::Overflow as O;
                        let (topology, x, y) = match axis {
                            A::X | A::Row => (ContainerTopology::Row, O::Scroll, O::Visible),
                            A::Both => (ContainerTopology::Grid, O::Scroll, O::Scroll),
                            A::Y | A::Col | A::Column => {
                                (ContainerTopology::Col, O::Visible, O::Scroll)
                            }
                        };
                        self.style.topology = Some(topology);
                        self.style.overflow_x = x;
                        self.style.overflow_y = y;
                    }
                }
            }
            Reverse => {
                if self.style.topology == Some(ContainerTopology::Flow) {
                    self.style.flex_direction = if value.as_bool() == Some(true) {
                        FlexDirection::RowReverse
                    } else {
                        FlexDirection::Row
                    };
                }
            }
            SafeArea => {
                if self.style.topology == Some(ContainerTopology::Stack) {
                    self.style.padding = enum_value(value, &[("title", 5.0), ("action", 2.5)])
                        .map_or(EdgeInsets::ZERO, |inset| EdgeInsets {
                            start: Length::Vw(inset),
                            end: Length::Vw(inset),
                            top: Length::Vh(inset),
                            bottom: Length::Vh(inset),
                            ..EdgeInsets::ZERO
                        });
                }
            }
            Overscroll => {
                use fret_core::layout::OverscrollBehavior::{Auto, Contain};
                self.style.overscroll_behavior = if variant(value, "propagate") {
                    Auto
                } else {
                    Contain
                };
            }
            Wrap => {
                if wraps_flex_items(&node.tag) {
                    self.style.flex_wrap = flex_wrap(value);
                }
            }
            Cols | Rows => {
                if let Some(tracks) = grid_tracks(&mut self.style, value, density) {
                    if prop == Cols {
                        self.style.grid_template_columns = tracks;
                    } else {
                        self.style.grid_template_rows = tracks;
                    }
                }
            }
            Align => self.style.align_items = align_items(value),
            AlignX | AlignY => match axis_alignment(&self.style, prop == AlignX) {
                AxisAlignment::Main => self.style.justify_content = distribute(value),
                AxisAlignment::GridInline => self.style.justify_items = self_alignment(value),
                AxisAlignment::Cross => self.style.align_items = align_items(value),
            },
            Distribute => self.style.justify_content = distribute(value),
            CrossStretch => {
                if let Some(align) = cross_stretch(value) {
                    self.style.align_items = align;
                }
            }
            SelfAlignX => self.style.justify_self = self_alignment(value),
            SelfAlignY | SelfCrossAlign | SelfAlign => {
                self.style.align_self = self_alignment(value)
            }
            Anchor => {
                let anchor = value.as_u64().and_then(AnchorKeyword::from_hash);
                apply_anchor(&mut self.style, anchor, self.parent_rtl);
            }
            GridCol | GridRow | ColSpan | RowSpan => {
                if let Some(n) = value.as_i64().filter(|n| (1..=64).contains(n)) {
                    let placement = if matches!(prop, GridCol | ColSpan) {
                        &mut self.style.grid_column
                    } else {
                        &mut self.style.grid_row
                    }
                    .get_or_insert_with(Line::default);
                    if matches!(prop, ColSpan | RowSpan) {
                        placement.end = GridPlacement::Span(n as u16);
                    } else {
                        placement.start = GridPlacement::Line(n as i16);
                    }
                }
            }
            Overflow | OverflowX | OverflowY => {
                use fret_core::layout::Overflow as O;
                let overflow = enum_value(
                    value,
                    &[
                        ("visible", O::Visible),
                        ("clip", O::Clip),
                        ("scroll", O::Scroll),
                        ("auto", O::Auto),
                    ],
                )
                .unwrap_or(O::Visible);
                if prop != OverflowY {
                    self.style.overflow_x = overflow;
                }
                if prop != OverflowX {
                    self.style.overflow_y = overflow;
                }
            }
            TabIndex => self.style.tab_index = value.as_i64().and_then(|n| i32::try_from(n).ok()),
            Focusable | FocusMode => {
                use fret_core::FocusMode as F;
                if let Some(mode) = value.as_bool().map(F::from).or_else(|| {
                    enum_value(
                        value,
                        &[
                            ("none", F::None),
                            ("click", F::Click),
                            ("all", F::All),
                            ("accessibility", F::Accessibility),
                        ],
                    )
                }) {
                    self.style.focus_mode = mode;
                }
            }
            Autofocus => self.style.autofocus = value.as_bool().unwrap_or_default(),
            ZIndex => {
                if let Some(index) = value.as_i64().and_then(|n| i32::try_from(n).ok()) {
                    self.style.z_index = index;
                }
            }
            StopPropagation => self.style.stop_propagation = value.as_bool().unwrap_or_default(),
            MirrorRtl => self.style.mirror_rtl = value.as_bool().unwrap_or_default(),
            TouchAction => {
                use fret_core::input::TouchAction as T;
                self.style.touch_action = enum_value(
                    value,
                    &[
                        ("auto", T::Auto),
                        ("none", T::None),
                        ("pan_x", T::PanX),
                        ("pan_y", T::PanY),
                        ("manipulation", T::Manipulation),
                    ],
                )
                .unwrap_or_default();
            }
            Bg => {
                if null {
                    self.style.background = defaults.background;
                    if let Some(decoration) = &mut self.style.decoration {
                        decoration.gradient = None;
                    }
                } else {
                    paint::background(&mut self.style, value);
                }
            }
            Tint => self.style.tint = value.as_color().unwrap_or(defaults.tint),
            Border | BorderStart | BorderEnd | BorderTop | BorderBottom => {
                self.project_border_record(prop, value)
            }
            BorderColor | BorderStartColor | BorderEndColor | BorderLeftColor
            | BorderRightColor | BorderTopColor | BorderBottomColor => {
                self.border_color(border_edge(prop), value.as_color(), defaults.border_color);
            }
            BorderWidth | BorderXWidth | BorderYWidth | BorderLeftWidth | BorderRightWidth
            | BorderTopWidth | BorderBottomWidth | BorderStartWidth | BorderEndWidth => {
                let width = self.pixels(value).map(|width| width.max(0.0));
                if prop == BorderXWidth {
                    self.border_width(BorderEdge::Left, width, defaults.border_width);
                    self.border_width(BorderEdge::Right, width, defaults.border_width);
                } else if prop == BorderYWidth {
                    self.border_width(BorderEdge::Top, width, defaults.border_width);
                    self.border_width(BorderEdge::Bottom, width, defaults.border_width);
                } else {
                    self.border_width(border_edge(prop), width, defaults.border_width);
                }
            }
            BgClip => {
                let padding_box = variant(value, "padding_box");
                if padding_box || self.style.decoration.is_some() {
                    self.style
                        .decoration
                        .get_or_insert_default()
                        .background_clip = if padding_box {
                        fret_render::BackgroundClip::PaddingBox
                    } else {
                        fret_render::BackgroundClip::BorderBox
                    };
                }
            }
            BorderStyle => {
                if let Some(style) = border_style(value) {
                    set_border_style(&mut self.style, style);
                }
            }
            Opacity => {
                self.style.opacity = number(value)
                    .map(|n| n.clamp(0.0, 1.0))
                    .unwrap_or(defaults.opacity)
            }
            Radius => {
                self.style.corners = self
                    .pixels(value)
                    .map(|n| fret_render::Corners::all(n.max(0.0)))
                    .unwrap_or(defaults.corners)
            }
            RadiusTopStart => {
                self.style.logical_corners[0] = self.pixels(value).map(|n| n.max(0.0))
            }
            RadiusTopEnd => self.style.logical_corners[1] = self.pixels(value).map(|n| n.max(0.0)),
            RadiusBottomEnd => {
                self.style.logical_corners[2] = self.pixels(value).map(|n| n.max(0.0))
            }
            RadiusBottomStart => {
                self.style.logical_corners[3] = self.pixels(value).map(|n| n.max(0.0))
            }
            BlendMode => {
                use fret_loader::schema::BlendModeKeyword as K;
                use fret_render::BlendMode as B;
                self.style.blend_mode =
                    value
                        .as_u64()
                        .and_then(K::from_hash)
                        .map_or(B::SrcOver, |mode| match mode {
                            K::Normal => B::SrcOver,
                            K::Multiply => B::Multiply,
                            K::Screen => B::Screen,
                            K::Additive => B::Additive,
                            K::Darken => B::Darken,
                            K::Lighten => B::Lighten,
                            K::Subtract => B::Subtract,
                            K::DstIn => B::DstIn,
                        });
            }
            Isolation => {
                self.style.isolation = if variant(value, "isolate") {
                    fret_render::Isolation::Isolate
                } else {
                    fret_render::Isolation::Auto
                }
            }
            BackdropBlur => {
                self.style.backdrop_blur = self
                    .pixels(value)
                    .map(|n| n.max(0.0))
                    .unwrap_or(defaults.backdrop_blur)
            }
            PixelSnap => {
                self.style.pixel_snap = if let Some(enabled) = value.as_bool() {
                    Some(enabled)
                } else if let Some(mode) = value.as_u64().and_then(PixelSnapKeyword::from_hash) {
                    match mode {
                        PixelSnapKeyword::Auto => None,
                        PixelSnapKeyword::None => Some(false),
                    }
                } else {
                    None
                };
            }
            Sampling => {
                use fret_render::TextureSampling as S;
                self.style.texture_sampling = value
                    .as_u64()
                    .and_then(SamplingKeyword::from_hash)
                    .map_or(defaults.texture_sampling, |mode| match mode {
                        SamplingKeyword::Linear => S::Linear,
                        SamplingKeyword::Nearest => S::Nearest,
                    });
            }
            EnsureVisibleKey => {
                if node.tag == "scroll_view" {
                    self.ensure_visible = node_key(value, bundle, tree).map(|key| key.encode());
                }
            }
            FontFamily | FontSize | FontWeight | LineHeight | TextAlign | FontStyle
            | FontNumeric | LetterSpacing | Lang | OverflowWrap | TextStyle => {
                if binding.pool != 5 {
                    self.typography
                        .evaluated(prop, value, bundle, self.units, tree);
                }
            }
            Src | Image | Icon => self
                .media
                .project_asset(prop, value, bundle, input, &node.tag),
            Fill => {
                if node.tag == "icon"
                    && let Some(color) = value.as_color()
                {
                    self.style.tint = color;
                    self.style.text_color = color;
                    self.typography
                        .overrides
                        .insert(fret_core::runtime::LayoutNodeFlags::OVERRIDE_COLOR);
                }
            }
            Path | ViewBox | StrokeWidth | FillRule | StrokeLinecap | StrokeLinejoin => {
                if node.tag == "icon" {
                    self.media
                        .project_icon(prop, value, bundle, tree, node.node, self.units);
                }
            }
            Fit => self.media.project_fit(value),
            FallbackTexture => self.media.project_fallback_texture(bundle, input, value),
            FallbackColor => self.media.project_fallback_color(value),
            Texture => self.media.project_texture(bundle, input, value),
            Uv => self.media.project_uv(value),
            Interactive => self.media.project_interactive(value),
            StretchShrink => self.media.project_stretch_shrink(value),
            NineSlice => self.media.project_nine_slice(value, self.units),
            InsetScale => self.media.project_inset_scale(value),
            NineSliceX | NineSliceY => {
                self.media
                    .project_nine_slice_axis(value, prop == NineSliceX, bundle, tree)
            }
            OmitCenter => self.media.project_omit_center(value),
            RadialFill => self.media.project_radial_fill(value),
            RadialStartAngle => self.media.project_radial_start(value),
            RadialClockwise => self.media.project_radial_clockwise(value),
            BgImage => self
                .media
                .project_background_image(bundle, binding, input, value, self.units),
            ColorMatrix | Filter => self.media.project_color_matrix(bundle, value, tree),
            BackdropSaturation => self.media.project_backdrop_saturation(value),
            // The skin pass expands skins, and text bindings publish their own payloads.
            Skin | Text | Content | RichText | Rich => (),
            // The portal publishes these properties when it resolves the layer.
            Layer | DismissOnEscape | DismissOnBackdrop | DismissOnBlur | DismissOnWheel => (),
            Placeholder => {
                if self.editor.is_some() {
                    self.semantic_placeholder = Some(
                        value
                            .as_text()
                            .and_then(|text| text.resolve(tree, bundle.text_bytes()))
                            .filter(|text| !text.is_empty())
                            .map(smol_str::SmolStr::new),
                    );
                }
            }
            // The property bus forwards these values to the owning controller.
            Min | Max | Value | ItemKey | Label | InspectorRow | Open | Closable | Dirty
            | Expanded => (),
        }
        Ok(())
    }

    pub(super) fn split_config(
        &self,
        value: vm::ValueRef<'_>,
    ) -> Option<fret_core::runtime::SplitScopeConfig> {
        use split_scope_record as fields;
        let field = |index, default| {
            let value = value.field(index)?;
            if value.is_null() == Ok(true) {
                Some(default)
            } else {
                self.pixels(value)
            }
        };
        let (ratio, min_split, max_split, min_field, leaf_min) = match value.len()? {
            fields::CANONICAL_LEN => (
                number(value.field(fields::RATIO)?)?,
                field(fields::MIN_SPLIT, 0.0)?,
                field(fields::MAX_SPLIT, f32::MAX)?,
                field(fields::MIN_FIELD, 0.0)?,
                field(fields::LEAF_MIN, 0.0)?,
            ),
            3 => (
                number(value.field(2)?)?,
                field(1, 0.0)?,
                field(0, f32::MAX)?,
                0.0,
                0.0,
            ),
            1 => (number(value.field(0)?)?, 0.0, f32::MAX, 0.0, 0.0),
            _ => return None,
        };
        Some(fret_core::runtime::SplitScopeConfig {
            ratio,
            min_split,
            max_split,
            min_field,
            leaf_min,
        })
    }

    pub(super) fn pixels(&self, value: vm::ValueRef<'_>) -> Option<f32> {
        self.units.pixels(value.as_length()?)
    }
}

pub(in crate::runtime::mount) fn node_key<'a>(
    value: vm::ValueRef<'a>,
    bundle: &'a FretBundle,
    tree: &'a impl vm::ResolveText,
) -> Option<fret_core::value::NodeKey<'a>> {
    use fret_core::value::NodeKey;
    value
        .as_text()
        .and_then(|text| text.resolve(tree, bundle.text_bytes()))
        .map(NodeKey::Text)
        .or_else(|| value.as_u64().map(NodeKey::Unsigned))
        .or_else(|| value.as_i64().map(NodeKey::Signed))
}

pub(super) fn spacer_horizontal(node: NodeId, tree: &UiTree) -> bool {
    use fret_core::layout::{ContainerTopology, LayoutAxis};
    tree.parent(node)
        .and_then(|parent| tree.style(parent))
        .is_some_and(|style| match style.topology {
            Some(ContainerTopology::Col) => false,
            Some(ContainerTopology::Flow) => style.flow_axis == LayoutAxis::X,
            _ => true,
        })
}

pub(in crate::runtime::mount) fn validate_override(
    bundle: &FretBundle,
    entry: &rom::Override,
    profile: &MountProfile,
) -> Result<(), BundleError> {
    for record in &entry.owner.records {
        if record.tag == rom::DIRECTIVE_ATTACHMENT {
            let name = bundle.string(record.symbol).ok_or(rom::INVALID)?;
            let required = match name {
                "material" => 1 << 2,
                "transition" | "animation" => 1 << 5,
                _ => return Err(fret_loader::LoadError::ModPolicyOrBoundsViolation.into()),
            };
            if entry.caps & required == 0 {
                return Err(fret_loader::LoadError::ModPolicyOrBoundsViolation.into());
            }
        }
        if record.tag != rom::PROPERTY {
            continue;
        }
        for binding in entry.owner.refs(record) {
            let property = bundle.string(binding.name).ok_or(rom::INVALID)?;
            let Some(prop) = BuiltinProp::from_name(property).filter(|prop| prop.is_mod_allowed())
            else {
                return Err(fret_loader::LoadError::ModPolicyOrBoundsViolation.into());
            };
            if binding.taint != TAINT_PUBLIC
                || prop.mod_caps() & !entry.caps != 0
                || (prop == BuiltinProp::BackdropBlur && profile.max_mod_blur_radius_dp == 0.0)
            {
                return Err(mount_error(
                    "W602",
                    "override property lacks its required capability",
                ));
            }
        }
    }
    Ok(())
}

pub(in crate::runtime::mount) fn variant(value: vm::ValueRef<'_>, name: &str) -> bool {
    value.as_u64() == Some(blake3_64(name.as_bytes()))
}

pub(super) fn control_keyword_value(name: &str, value: vm::ValueRef<'_>) -> Option<UiValue> {
    let names: &'static [&'static str] = match name {
        "orientation" => &["horizontal", "vertical"],
        "collision" => &["none", "push", "swap"],
        "activation" => &["automatic", "manual"],
        "visibility" => &["always", "hover", "scrolling"],
        "pattern" => &["numeric", "alphanumeric", "any"],
        "selection_fallback" => &["adjacent", "recent"],
        "keep_lifecycle" => &["keep", "release", "destroy"],
        "indicator_space" => &["layout", "transformed"],
        "cue_haptic" => &[
            "none",
            "light",
            "medium",
            "heavy",
            "selection",
            "success",
            "warning",
            "error",
        ],
        "side" => &["top", "right", "bottom", "left"],
        "align" => &["start", "center", "end"],
        "swipe_direction" => &["left", "right", "up", "down"],
        "selection_mode" => &["single", "multiple"],
        _ => return None,
    };
    authored_name(value, names).map(UiValue::from)
}

fn authored_name(value: vm::ValueRef<'_>, names: &'static [&'static str]) -> Option<&'static str> {
    let discriminator = value.as_u64()?;
    names.iter().copied().find(|name| {
        let mut hash = fret_loader::Blake3Hasher::new();
        for (index, segment) in name.split('-').enumerate() {
            if index != 0 {
                hash.update(b"_");
            }
            hash.update(segment.as_bytes());
        }
        let [a, b, c, d, e, f, g, h, ..] = hash.finalize();
        discriminator == u64::from_le_bytes([a, b, c, d, e, f, g, h])
    })
}

pub(in crate::runtime::mount) fn number(value: vm::ValueRef<'_>) -> Option<f32> {
    let n = value
        .as_f64()
        .or_else(|| value.as_i64().map(|n| n as f64))? as f32;
    n.is_finite().then_some(n)
}

fn inset_record(
    value: vm::ValueRef<'_>,
    mut edges: EdgeInsets,
    mut length: impl FnMut(vm::ValueRef<'_>) -> Option<Length>,
) -> EdgeInsets {
    if let Some(all) = length(value) {
        return EdgeInsets::all(all);
    }
    let slots = if value.len() == Some(4) {
        [
            insets_record::START,
            insets_record::END,
            insets_record::TOP,
            insets_record::BOTTOM,
        ]
    } else {
        [0, 1, 2, 3]
    };
    for (slot, edge) in slots.into_iter().zip([
        &mut edges.start,
        &mut edges.end,
        &mut edges.top,
        &mut edges.bottom,
    ]) {
        if let Some(next) = value.field(slot).and_then(&mut length) {
            *edge = next;
        }
    }
    edges
}

fn display_mode(value: vm::ValueRef<'_>) -> DisplayMode {
    if variant(value, "none") {
        DisplayMode::None
    } else if variant(value, "contents") {
        DisplayMode::Contents
    } else {
        DisplayMode::Auto
    }
}

fn flow_axis(axis: ScrollAxisKeyword) -> fret_core::layout::LayoutAxis {
    use ScrollAxisKeyword::*;
    use fret_core::layout::LayoutAxis;
    match axis {
        X | Row | Both => LayoutAxis::X,
        Y | Col | Column => LayoutAxis::Y,
    }
}

fn flex_wrap(value: vm::ValueRef<'_>) -> fret_core::layout::FlexWrap {
    use fret_core::layout::FlexWrap;
    if value.as_bool() == Some(true) {
        FlexWrap::Wrap
    } else {
        FlexWrap::NoWrap
    }
}

fn wraps_flex_items(tag: &str) -> bool {
    !matches!(tag, "carousel" | "slot_transfer")
}

fn cross_stretch(value: vm::ValueRef<'_>) -> Option<fret_core::layout::AlignItems> {
    use fret_core::layout::AlignItems;
    value.as_bool().map(|stretch| {
        if stretch {
            AlignItems::STRETCH
        } else {
            AlignItems::START
        }
    })
}

pub(in crate::runtime::mount) fn is_query_layout(name: &str, tag: &str) -> bool {
    use BuiltinProp::*;
    let prop = BuiltinProp::from_name(name);
    matches!(prop, Some(Wrap)) && wraps_flex_items(tag)
        || matches!(
            prop,
            Some(
                W | H
                    | Size
                    | Display
                    | Dir
                    | Axis
                    | Gap
                    | GapX
                    | GapY
                    | RowGap
                    | ColumnGap
                    | Pad
                    | Padding
                    | Align
                    | AlignX
                    | AlignY
                    | Distribute
                    | CrossStretch
            )
        )
}

pub(in crate::runtime::mount) fn container_layout(
    base: &NodeStyle,
    name: &str,
    value: vm::ValueRef<'_>,
    density: f32,
) -> ContainerQueryLayout {
    use BuiltinProp::*;
    let mut layout = ContainerQueryLayout::default();
    let Some(prop) = BuiltinProp::from_name(name) else {
        return layout;
    };
    // Core query rules cannot carry node-local calc handles. Leave mixed units to
    // the normal projection, which owns and publishes the calc table with the style.
    let length = |value: vm::ValueRef<'_>| value.as_length()?.to_core(density);
    match prop {
        W | H | Size => {
            let (axis, _) = simple_sizing(value, density);
            if prop != H {
                layout.w = axis;
            }
            if prop != W {
                layout.h = axis;
            }
        }
        Display => layout.display = Some(display_mode(value)),
        Dir | Axis if base.topology == Some(ContainerTopology::Flow) => {
            layout.flow_axis = value
                .as_u64()
                .and_then(ScrollAxisKeyword::from_hash)
                .map(flow_axis);
        }
        Wrap => layout.wrap = Some(flex_wrap(value)),
        Gap => layout.gap = length(value),
        GapX | ColumnGap => layout.column_gap = length(value),
        GapY | RowGap => layout.row_gap = length(value),
        Pad | Padding => {
            let mut mixed = false;
            let edges = inset_record(value, EdgeInsets::ZERO, |value| {
                let value = value.as_length()?;
                let length = value.to_core(density);
                mixed |= length.is_none();
                length
            });
            if !mixed {
                layout.padding = Some(edges);
            }
        }
        Align => layout.align_items = Some(align_items(value)),
        AlignX | AlignY => match axis_alignment(base, prop == AlignX) {
            AxisAlignment::Main => layout.justify_content = Some(distribute(value)),
            AxisAlignment::GridInline => layout.justify_items = self_alignment(value),
            AxisAlignment::Cross => layout.align_items = Some(align_items(value)),
        },
        Distribute => layout.justify_content = Some(distribute(value)),
        CrossStretch => layout.align_items = cross_stretch(value),
        _ => return layout,
    }
    layout
}

#[derive(Clone, Copy)]
enum BorderEdge {
    All,
    Start,
    End,
    Left,
    Right,
    Top,
    Bottom,
}

fn border_edge(prop: BuiltinProp) -> BorderEdge {
    use BuiltinProp::*;
    match prop {
        BorderStart | BorderStartWidth | BorderStartColor => BorderEdge::Start,
        BorderEnd | BorderEndWidth | BorderEndColor => BorderEdge::End,
        BorderLeftWidth | BorderLeftColor => BorderEdge::Left,
        BorderRightWidth | BorderRightColor => BorderEdge::Right,
        BorderTop | BorderTopWidth | BorderTopColor => BorderEdge::Top,
        BorderBottom | BorderBottomWidth | BorderBottomColor => BorderEdge::Bottom,
        _ => BorderEdge::All,
    }
}

fn border_style(value: vm::ValueRef<'_>) -> Option<fret_render::BorderStyle> {
    Some(match BorderStyleKeyword::from_hash(value.as_u64()?)? {
        BorderStyleKeyword::Solid => fret_render::BorderStyle::Solid,
        BorderStyleKeyword::Dashed => fret_render::BorderStyle::Dashed,
    })
}

fn set_border_style(style: &mut NodeStyle, border: fret_render::BorderStyle) {
    if border == fret_render::BorderStyle::Dashed || style.decoration.is_some() {
        style.decoration.get_or_insert_default().border_style = border;
    }
}

impl Projection<'_> {
    fn project_border_record(&mut self, prop: BuiltinProp, value: vm::ValueRef<'_>) {
        use border_edge_record as fields;
        let edge = border_edge(prop);
        let color = |field: vm::ValueRef<'_>| field.as_color();
        let width = |field: vm::ValueRef<'_>| self.pixels(field).map(|px| px.max(0.0));
        let (color, width, style) = match value.len() {
            Some(fields::CANONICAL_LEN) => (
                value.field(fields::COLOR).and_then(color),
                value.field(fields::WIDTH).and_then(width),
                value.field(fields::STYLE).and_then(border_style),
            ),
            Some(1 | 2) => {
                let fields = || (0..2).filter_map(|index| value.field(index));
                (
                    fields().find_map(color),
                    fields().find_map(width),
                    fields().find_map(border_style),
                )
            }
            _ => return,
        };
        if let Some(color) = color {
            self.border_color(edge, Some(color), Default::default());
        }
        if let Some(width) = width {
            self.border_width(edge, Some(width), 0.0);
        }
        if let Some(style) = style {
            set_border_style(&mut self.style, style);
        }
    }

    fn border_width_order(&mut self, edge: BorderEdge) {
        let slot = match edge {
            BorderEdge::Start => 0,
            BorderEdge::End => 1,
            BorderEdge::Left => 2,
            BorderEdge::Right => 3,
            BorderEdge::All | BorderEdge::Top | BorderEdge::Bottom => return,
        };
        self.border_width_order[slot] = self.border_width_order.into_iter().max().unwrap_or(0) + 1;
        self.style.inline_edge_precedence[3] =
            fret_core::layout::InlineEdgePrecedence::from_order(self.border_width_order);
    }

    fn border_color_order(&mut self, edge: BorderEdge) {
        let slot = match edge {
            BorderEdge::Start => 0,
            BorderEdge::End => 1,
            BorderEdge::Left => 2,
            BorderEdge::Right => 3,
            BorderEdge::All | BorderEdge::Top | BorderEdge::Bottom => return,
        };
        self.border_color_order[slot] = self.border_color_order.into_iter().max().unwrap_or(0) + 1;
        self.style.border_color_edge_precedence =
            fret_core::layout::InlineEdgePrecedence::from_order(self.border_color_order);
    }

    fn border_color(
        &mut self,
        edge: BorderEdge,
        color: Option<fret_render::Color>,
        default: fret_render::Color,
    ) {
        self.border_color_order(edge);
        match edge {
            BorderEdge::All => self.style.border_color = color.unwrap_or(default),
            BorderEdge::Start => self.style.border_inline_colors[0] = color,
            BorderEdge::End => self.style.border_inline_colors[1] = color,
            BorderEdge::Left => self.style.border_color_overrides[0] = color,
            BorderEdge::Right => self.style.border_color_overrides[1] = color,
            BorderEdge::Top => self.style.border_color_overrides[2] = color,
            BorderEdge::Bottom => self.style.border_color_overrides[3] = color,
        }
    }

    fn border_width(&mut self, edge: BorderEdge, width: Option<f32>, default: f32) {
        self.border_width_order(edge);
        match edge {
            BorderEdge::All => self.style.border_width = width.unwrap_or(default),
            BorderEdge::Start => self.style.border_inline_widths[0] = width,
            BorderEdge::End => self.style.border_inline_widths[1] = width,
            BorderEdge::Left => self.style.border_width_overrides[0] = width,
            BorderEdge::Right => self.style.border_width_overrides[1] = width,
            BorderEdge::Top => self.style.border_width_overrides[2] = width,
            BorderEdge::Bottom => self.style.border_width_overrides[3] = width,
        }
    }
}

fn align_items(value: vm::ValueRef<'_>) -> fret_core::layout::AlignItems {
    use fret_core::layout::AlignItems as A;
    enum_value(
        value,
        &[
            ("start", A::START),
            ("end", A::END),
            ("center", A::CENTER),
            ("stretch", A::STRETCH),
            ("baseline", A::BASELINE),
        ],
    )
    .unwrap_or(A::START)
}

fn self_alignment(value: vm::ValueRef<'_>) -> Option<fret_core::layout::AlignSelf> {
    use fret_core::layout::AlignSelf as A;
    enum_value(
        value,
        &[
            ("start", A::START),
            ("end", A::END),
            ("center", A::CENTER),
            ("stretch", A::STRETCH),
            ("baseline", A::BASELINE),
        ],
    )
}

fn distribute(value: vm::ValueRef<'_>) -> fret_core::layout::JustifyContent {
    use fret_core::layout::JustifyContent as J;
    enum_value(
        value,
        &[
            ("start", J::START),
            ("end", J::END),
            ("center", J::CENTER),
            ("space_between", J::SPACE_BETWEEN),
            ("space_around", J::SPACE_AROUND),
            ("space_evenly", J::SPACE_EVENLY),
        ],
    )
    .unwrap_or(J::START)
}

enum AxisAlignment {
    Main,
    GridInline,
    Cross,
}

fn axis_alignment(style: &NodeStyle, inline: bool) -> AxisAlignment {
    use fret_core::layout::{ContainerTopology as T, LayoutAxis};
    let main = match style.topology {
        Some(T::Row) => Some(true),
        Some(T::Col) => Some(false),
        Some(T::Flow) => Some(style.flow_axis == LayoutAxis::X),
        _ => None,
    };
    if main == Some(inline) {
        AxisAlignment::Main
    } else if main.is_none() && inline {
        AxisAlignment::GridInline
    } else {
        AxisAlignment::Cross
    }
}

fn apply_anchor(style: &mut NodeStyle, anchor: Option<AnchorKeyword>, rtl: bool) {
    use AnchorKeyword::*;
    use fret_core::layout::AlignSelf as A;
    let Some(anchor) = anchor else {
        return;
    };
    let (left, right) = if rtl {
        (A::END, A::START)
    } else {
        (A::START, A::END)
    };
    let (inline, block) = match anchor {
        TopStart => (A::START, A::START),
        Top | TopCenter => (A::CENTER, A::START),
        TopEnd => (A::END, A::START),
        Start => (A::START, A::CENTER),
        Center => (A::CENTER, A::CENTER),
        End => (A::END, A::CENTER),
        BottomStart => (A::START, A::END),
        Bottom | BottomCenter => (A::CENTER, A::END),
        BottomEnd => (A::END, A::END),
        Fill => (A::STRETCH, A::STRETCH),
        TopLeft => (left, A::START),
        TopRight => (right, A::START),
        BottomLeft => (left, A::END),
        BottomRight => (right, A::END),
        Left => (left, A::CENTER),
        Right => (right, A::CENTER),
    };
    style.justify_self = Some(inline);
    style.align_self = Some(block);
}

pub(in crate::runtime::mount) fn enum_value<T: Copy>(
    value: vm::ValueRef<'_>,
    variants: &[(&str, T)],
) -> Option<T> {
    let hash = value.as_u64()?;
    variants
        .iter()
        .find_map(|&(name, value)| (hash == blake3_64(name.as_bytes())).then_some(value))
}
