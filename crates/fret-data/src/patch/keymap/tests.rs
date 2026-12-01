use fret_core::{ActionId, ContextTag, ShortcutPlatform, UiValue};

use super::parse_keymap;
use crate::blueprint::parse_blueprint_with_file_id;

#[test]
fn scopes_flags_and_literal_arguments_keep_their_authored_values() {
    let source = r#"
        keymap "editor" context=Studio layer=2 {
            bind "Primary+K Alt+Left F4" "rename" args=73 allow-in-text-input=#true
            key-context Outliner layer=7 {
                bind "Shift+F2" "inspect" repeat=#true
            }
            bind "Ctrl+Plus" "toggle" args=#null layer=-1
        }
    "#;
    let blueprint = parse_blueprint_with_file_id(source, 4).unwrap();
    let node = blueprint.declarations("keymap").next().unwrap();
    let [rename, inspect, toggle] = parse_keymap(node).unwrap().try_into().unwrap();
    assert_eq!(rename.command, "rename");
    let span = rename.command_span;
    assert_eq!(span.file_id, 4);
    assert_eq!(&source[span.start..span.start + span.len], r#""rename""#);
    assert_eq!(rename.args(), Some(&UiValue::I64(73)));
    let rename = rename.into_binding(ActionId(19));
    assert_eq!(rename.action, ActionId(19));
    assert_eq!(rename.context, Some(ContextTag("Studio".into())));
    assert_eq!(rename.layer, 2);
    assert!(rename.allow_in_text_input);
    assert!(!rename.repeat);
    assert_eq!(rename.chord.strokes().len(), 3);
    assert_eq!(rename.chord.label(ShortcutPlatform::MacOs), "⌘K ⌥← F4");
    assert_eq!(
        rename.chord.label(ShortcutPlatform::Control),
        "Ctrl+K Alt+← F4"
    );

    let inspect = inspect.into_binding(ActionId(20));
    assert_eq!(inspect.context, Some(ContextTag("Outliner".into())));
    assert_eq!(inspect.layer, 7);
    assert!(inspect.repeat);
    assert_eq!(inspect.args, None);

    let toggle = toggle.into_binding(ActionId(21));
    assert_eq!(toggle.layer, -1);
    assert_eq!(toggle.args, Some(UiValue::Null));
    assert_eq!(toggle.chord.label(ShortcutPlatform::Control), "Ctrl++");
}

#[test]
fn malformed_bindings_report_the_invalid_keymap_entry() {
    for (entry, message) in [
        (
            r#"bind "Primary+Primary+A" rename"#,
            "invalid shortcut stroke",
        ),
        (r#"bind "K F0" rename"#, "invalid shortcut stroke"),
        (
            r#"bind "K" rename args="{selected}""#,
            "requires a literal value",
        ),
        (r#"bind "K" rename layer=2147483648"#, "must fit an i32"),
        (r#"bind "K" rename repeat=1"#, "requires a boolean"),
        (
            r#"bind "K" rename unsupported=0"#,
            "unknown keymap property",
        ),
        (
            r#"bind "K" rename repeat=#true repeat=#false"#,
            "duplicate keymap property",
        ),
    ] {
        let source = format!("keymap {{ {entry}; }}");
        let error = match parse_blueprint_with_file_id(&source, 9) {
            Ok(blueprint) => parse_keymap(&blueprint.declarations[0]).unwrap_err(),
            Err(error) => error,
        };
        assert_eq!(error.span.file_id, 9, "{source}");
        assert!(error.message.contains(message), "{error:?} for {source}");
    }
}
