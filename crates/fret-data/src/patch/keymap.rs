use fret_core::input::{ContextTag, KeyBinding, KeyChord, KeyRoutePolicy, ShortcutStroke};
use fret_core::{ActionId, KeyCode, KeyStroke, Modifiers, NavDirection, UiValue};
use smol_str::SmolStr;

use crate::blueprint::{
    BlueprintEntry, BlueprintNode, Parsed, PropExpr, SourceSpan, SpanCheck, fail, invalid,
};

use crate::{DataStore, sandbox::Checked};

use super::CompiledModule;

impl CompiledModule {
    pub(super) fn build_keymap(&self, store: &mut DataStore) -> Checked<Vec<KeyBinding>> {
        self.keymaps
            .iter()
            .map(|binding| {
                let span = binding.command_span;
                let command = UiValue::from(binding.command.as_str());
                let (action, confirmation) = self
                    .resolve_action(store, &command, span)?
                    .ok_or_else(|| invalid(span, "expected a shortcut command"))?;
                span.ensure(
                    !confirmation,
                    "a shortcut cannot grant a command's required confirmation",
                )?;
                if let Some(sandbox) = &self.sandbox
                    && let Some(args) = binding.args()
                {
                    span.ensure(
                        args.strings_fit(sandbox.policy.limits.max_string_bytes),
                        "shortcut arguments exceed the string limit",
                    )?;
                }
                Ok(binding.clone().into_binding(action))
            })
            .collect()
    }
}

/// A validated binding whose command has yet to be resolved in the mount's action namespace.
#[derive(Debug, Clone)]
pub(crate) struct AuthoredKeyBinding {
    pub command: SmolStr,
    pub command_span: SourceSpan,
    binding: KeyBinding,
}

impl AuthoredKeyBinding {
    pub(crate) fn into_binding(mut self, action: ActionId) -> KeyBinding {
        self.binding.action = action;
        self.binding
    }

    pub(crate) fn args(&self) -> Option<&UiValue> {
        self.binding.args.as_ref()
    }
}

/// Compiles `keymap [name]` or `key-context name` with `bind "Primary+K C" command` children.
pub(crate) fn parse_keymap(node: &BlueprintNode) -> Parsed<Vec<AuthoredKeyBinding>> {
    let mut bindings = Vec::new();
    read_block(node, None, 0, &mut bindings)?;
    Ok(bindings)
}

fn read_block(
    node: &BlueprintNode,
    inherited_context: Option<&str>,
    inherited_layer: i32,
    out: &mut Vec<AuthoredKeyBinding>,
) -> Parsed<()> {
    let context = match node.tag.as_str() {
        "keymap" => {
            check_entries(node, 1, &["context", "layer"])?;
            if let Some(name) = node.arg(0) {
                read_name(name)?;
            }
            node.prop("context")
                .map(read_name)
                .transpose()?
                .or(inherited_context)
        }
        "key-context" => {
            check_entries(node, 1, &["layer"])?;
            Some(read_name(node.require_arg(0)?)?)
        }
        _ => return fail(node.span, "expected `keymap` or `key-context`"),
    };
    let layer = read_layer(node)?.unwrap_or(inherited_layer);
    for child in &node.children {
        match child.tag.as_str() {
            "bind" => out.push(read_binding(child, context, layer)?),
            "key-context" => read_block(child, context, layer, out)?,
            _ => return fail(child.span, "expected `bind` or `key-context` in keymap"),
        }
    }
    Ok(())
}

fn read_binding(
    node: &BlueprintNode,
    context: Option<&str>,
    layer: i32,
) -> Parsed<AuthoredKeyBinding> {
    check_entries(
        node,
        2,
        &[
            "context",
            "layer",
            "args",
            "repeat",
            "allow-in-text-input",
            "route",
        ],
    )?;
    node.span
        .ensure(node.children.is_empty(), "`bind` cannot have children")?;
    let shortcut = node.require_arg(0)?;
    let chord = read_name(shortcut)?
        .split_whitespace()
        .map(|stroke| {
            parse_stroke(stroke).ok_or_else(|| {
                invalid(shortcut.span, format!("invalid shortcut stroke `{stroke}`"))
            })
        })
        .collect::<Parsed<Vec<_>>>()?;
    let chord = shortcut.need(
        KeyChord::new(chord),
        "shortcut requires at least one stroke",
    )?;
    let command = node.require_arg(1)?;
    let mut binding = KeyBinding::new(chord, ActionId::default());
    binding.context = node
        .prop("context")
        .map(read_name)
        .transpose()?
        .or(context)
        .map(|tag| ContextTag(tag.into()));
    binding.layer = read_layer(node)?.unwrap_or(layer);
    if let Some(route) = node.prop("route") {
        binding.route = match read_name(route)? {
            "focus" => KeyRoutePolicy::Focus,
            "hover-then-focus" => KeyRoutePolicy::HoverThenFocus,
            _ => {
                return fail(
                    route.span,
                    "keymap route must be `focus` or `hover-then-focus`",
                );
            }
        };
    }
    binding.repeat = read_flag(node, "repeat")?;
    binding.allow_in_text_input = read_flag(node, "allow-in-text-input")?;
    binding.args = node
        .prop("args")
        .map(|entry| match &entry.value {
            PropExpr::Literal(value) => Ok(value.clone()),
            _ => fail(entry.span, "shortcut `args` requires a literal value"),
        })
        .transpose()?;
    Ok(AuthoredKeyBinding {
        command: read_name(command)?.into(),
        command_span: command.span,
        binding,
    })
}

fn check_entries(node: &BlueprintNode, max_args: usize, props: &[&str]) -> Parsed<()> {
    let mut args = 0;
    let mut seen = 0u32;
    for entry in node.entries.iter() {
        if let Some(name) = &entry.name {
            let Some(index) = props.iter().position(|prop| name == prop) else {
                return fail(entry.span, format!("unknown keymap property `{name}`"));
            };
            let flag = 1 << index;
            if seen & flag != 0 {
                return fail(entry.span, format!("duplicate keymap property `{name}`"));
            }
            seen |= flag;
        } else {
            args += 1;
            entry
                .span
                .ensure(args <= max_args, "unexpected keymap argument")?;
        }
    }
    Ok(())
}

fn read_name(entry: &BlueprintEntry) -> Parsed<&str> {
    let name = match &entry.value {
        PropExpr::Literal(value) => value.as_str().filter(|name| !name.trim().is_empty()),
        _ => None,
    };
    entry.need(name, "expected a literal keymap name or shortcut")
}

fn read_layer(node: &BlueprintNode) -> Parsed<Option<i32>> {
    node.prop("layer")
        .map(|entry| match entry.value {
            PropExpr::Literal(UiValue::I64(value)) => {
                entry.need(i32::try_from(value).ok(), "keymap layer must fit an i32")
            }
            _ => fail(entry.span, "keymap layer requires an integer"),
        })
        .transpose()
}

fn read_flag(node: &BlueprintNode, name: &str) -> Parsed<bool> {
    node.prop(name)
        .map_or(Ok(false), |entry| match entry.value {
            PropExpr::Literal(UiValue::Bool(value)) => Ok(value),
            _ => fail(entry.span, format!("keymap `{name}` requires a boolean")),
        })
}

pub(crate) fn parse_stroke(text: &str) -> Option<ShortcutStroke> {
    let mut parts = text.rsplit('+');
    let key = parts.next()?;
    let mut modifiers = Modifiers::default();
    let mut primary = false;
    for part in parts {
        let flag = match part.to_ascii_lowercase().as_str() {
            "primary" => &mut primary,
            "ctrl" | "control" => &mut modifiers.ctrl,
            "alt" | "option" => &mut modifiers.alt,
            "shift" => &mut modifiers.shift,
            "meta" | "cmd" | "command" | "super" => &mut modifiers.meta,
            _ => return None,
        };
        if std::mem::replace(flag, true) {
            return None;
        }
    }
    let code = match key.to_ascii_lowercase().as_str() {
        "up" | "arrowup" => KeyCode::Arrow(NavDirection::Up),
        "down" | "arrowdown" => KeyCode::Arrow(NavDirection::Down),
        "left" | "arrowleft" => KeyCode::Arrow(NavDirection::Left),
        "right" | "arrowright" => KeyCode::Arrow(NavDirection::Right),
        "upleft" | "arrowupleft" => KeyCode::Arrow(NavDirection::UpLeft),
        "upright" | "arrowupright" => KeyCode::Arrow(NavDirection::UpRight),
        "downleft" | "arrowdownleft" => KeyCode::Arrow(NavDirection::DownLeft),
        "downright" | "arrowdownright" => KeyCode::Arrow(NavDirection::DownRight),
        "return" => KeyCode::Enter,
        "esc" => KeyCode::Escape,
        "plus" => KeyCode::Character("+".into()),
        _ if key.chars().count() == 1 => KeyCode::Character(key.into()),
        name => {
            if let Some(code) = KeyCode::from_name(name) {
                code
            } else {
                let function = name.strip_prefix('f')?.parse::<u8>().ok()?;
                if !(1..=35).contains(&function) {
                    return None;
                }
                KeyCode::Function(function)
            }
        }
    };
    Some(ShortcutStroke {
        stroke: KeyStroke::logical(code, modifiers),
        primary,
    })
}

#[cfg(test)]
mod tests {
    use fret_core::{ActionId, KeyCode, KeyRoutePolicy, ShortcutPlatform};

    use super::parse_keymap;
    use crate::{
        BlueprintEntry, PropExpr, SourceSpan,
        patch::test_support::{arg, node, prop},
    };

    #[test]
    fn extended_key_names_parse_as_distinct_shortcuts() {
        macro_rules! check {
            ($($variant:ident),+ $(,)?) => {
                $(assert_eq!(super::parse_stroke(stringify!($variant)).unwrap().stroke.key, KeyCode::$variant);)+
            };
        }
        check!(
            Numpad0,
            Numpad1,
            Numpad2,
            Numpad3,
            Numpad4,
            Numpad5,
            Numpad6,
            Numpad7,
            Numpad8,
            Numpad9,
            NumpadAdd,
            NumpadSubtract,
            NumpadMultiply,
            NumpadDivide,
            NumpadDecimal,
            NumpadEnter,
            CapsLock,
            NumLock,
            Insert,
            PrintScreen,
            MediaPlayPause,
            MediaStop,
            MediaNext,
            MediaPrev,
            VolumeUp,
            VolumeDown,
            VolumeMute,
            GamepadSouth,
            GamepadEast,
            GamepadWest,
            GamepadNorth,
            GamepadL1,
            GamepadR1,
            GamepadL2,
            GamepadR2,
            GamepadStart,
            GamepadSelect,
            GamepadL3,
            GamepadR3
        );
    }

    #[test]
    fn scopes_flags_and_literal_arguments_keep_their_authored_values() {
        let source = "Primary+K Alt+Left F4 rename";
        let mut command = arg("rename");
        command.span = SourceSpan {
            file_id: 4,
            start: source.find("rename").unwrap(),
            len: "rename".len(),
        };
        let keymap = node(
            "keymap",
            [arg("Editor")],
            [
                node(
                    "bind",
                    [
                        arg("Primary+K Alt+Left F4"),
                        command,
                        prop("allow-in-text-input", true),
                    ],
                    [],
                ),
                node(
                    "bind",
                    [
                        arg("Shift+F2"),
                        arg("inspect"),
                        prop("route", "hover-then-focus"),
                    ],
                    [],
                ),
                node("bind", [arg("Ctrl+Plus"), arg("reset")], []),
            ],
        );
        let [rename, inspect, reset] = parse_keymap(&keymap).unwrap().try_into().unwrap();
        assert_eq!(rename.command, "rename");
        let span = rename.command_span;
        assert_eq!(span.file_id, 4);
        assert_eq!(&source[span.start..span.start + span.len], "rename");
        assert_eq!(rename.args(), None);
        let rename = rename.into_binding(ActionId(19));
        assert_eq!(rename.action, ActionId(19));
        assert_eq!(rename.context, None);
        assert_eq!(rename.layer, 0);
        assert_eq!(rename.route, KeyRoutePolicy::Focus);
        assert!(rename.allow_in_text_input);
        assert!(!rename.repeat);
        assert_eq!(rename.chord.strokes().len(), 3);
        assert_eq!(rename.chord.label(ShortcutPlatform::MacOs), "⌘K ⌥← F4");
        assert_eq!(
            rename.chord.label(ShortcutPlatform::Control),
            "Ctrl+K Alt+← F4"
        );

        let inspect = inspect.into_binding(ActionId(20));
        assert_eq!(inspect.context, None);
        assert_eq!(inspect.layer, 0);
        assert_eq!(inspect.route, KeyRoutePolicy::HoverThenFocus);
        assert!(!inspect.repeat);
        assert_eq!(inspect.args, None);

        let reset = reset.into_binding(ActionId(21));
        assert_eq!(reset.layer, 0);
        assert_eq!(reset.args, None);
        assert_eq!(reset.chord.label(ShortcutPlatform::Control), "Ctrl++");
    }

    #[test]
    fn malformed_bindings_report_the_invalid_keymap_entry() {
        let route = BlueprintEntry {
            value: PropExpr::Expression("route".into()),
            ..prop("route", "")
        };
        for (shortcut, field, message) in [
            ("Primary+Primary+A", None, "invalid shortcut stroke"),
            ("K F0", None, "invalid shortcut stroke"),
            ("K", Some(prop("route", "hover")), "keymap route must be"),
            (
                "K",
                Some(prop("allow-in-text-input", 1)),
                "requires a boolean",
            ),
            ("K", Some(route), "expected"),
            ("K", Some(prop("unsupported", 0)), "unknown keymap property"),
        ] {
            let mut entries = vec![arg(shortcut), arg("rename")];
            entries.extend(field);
            let failing = if entries.len() == 2 { 0 } else { 2 };
            entries[failing].span.file_id = 9;
            let span = entries[failing].span;
            let error = parse_keymap(&node("keymap", [], [node("bind", entries, [])])).unwrap_err();
            assert_eq!(error.span, span, "{shortcut}");
            assert!(error.message.contains(message), "{error:?} for {shortcut}");
        }
    }
}
