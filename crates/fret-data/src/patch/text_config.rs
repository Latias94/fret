use fret_core::{
    NodeId, OccupantId, UiTree,
    semantics::SemanticsFlags,
    text::{EnterKeyHint, ImePurpose, InputMode, TextEditConfig},
};

use super::style::{prop_name, text_input_multiline};
use super::{EditorSubmitProvenance, MountedBlueprint};
use crate::blueprint::{BlueprintNode, Parsed, PropExpr, fail, invalid};
use crate::schema::TEXT_INPUT_PROPS;
use crate::store::SecretFieldAttrGrant;
use crate::{DataStore, PathId, PathPrivacy, UiValue};

pub(super) fn is_secret_editor(tree: &UiTree, editor: NodeId) -> bool {
    tree.text_edit(editor)
        .is_some_and(|edit| edit.config().is_some())
        && tree.semantic_flags(editor).contains(SemanticsFlags::SECRET)
}

/// An unbound retained password editor can be paired with a host-owned secret path.
/// A bound editor must agree with the host's selected path.
pub(super) fn editor_matches_path(mount: &MountedBlueprint, editor: NodeId, path: PathId) -> bool {
    if let Some(binding) = mount.write_binding(editor, "value") {
        return binding.path == path;
    }
    mount
        .read_binding(editor, "value")
        .is_none_or(|binding| binding.direct_path() == Some(path))
}

pub(super) fn editor_provenance(
    tree: &UiTree,
    store: &DataStore,
    editor: OccupantId,
    path: PathId,
) -> Option<EditorSubmitProvenance> {
    if !editor.is_live_in(tree)
        || !is_secret_editor(tree, editor.node)
        || store.privacy(path) != Some(PathPrivacy::Secret)
    {
        return None;
    }
    let edit = tree.text_edit(editor.node)?;
    if store.get(path)?.as_str()? != edit.draft() {
        return None;
    }
    Some(EditorSubmitProvenance {
        editor,
        draft_revision: edit.content_revision(),
        path_revision: store.revision(path)?,
    })
}

impl MountedBlueprint {
    /// Issues an explicit host authorization for a single derived public attribute.
    /// The grant follows the editor and projection target's current occupants.
    pub fn authorize_secret_field_attr(
        &self,
        tree: &UiTree,
        store: &DataStore,
        (editor, path): (NodeId, PathId),
        target: NodeId,
        attribute: &str,
    ) -> Option<SecretFieldAttrGrant> {
        if self.ensure_mounted(store).is_err()
            || !self.owns_live_node(tree, editor)
            || !self.owns_live_node(tree, target)
            || !is_secret_editor(tree, editor)
            || !editor_matches_path(self, editor, path)
            || store.privacy(path) != Some(PathPrivacy::Secret)
            || !attribute.starts_with("data-")
        {
            return None;
        }
        Some(store.authorize_field_attr(
            tree.occupant_id(editor)?,
            path,
            tree.occupant_id(target)?,
            attribute,
        ))
    }
}

pub(super) fn is_option(name: &str) -> bool {
    TEXT_INPUT_PROPS
        .iter()
        .any(|property| property.name == name)
}

pub(super) fn read(node: &BlueprintNode) -> Parsed<Option<TextEditConfig>> {
    let Some(multiline) = text_input_multiline(&node.tag) else {
        return Ok(None);
    };
    let mut config = TextEditConfig::default().with(|config| config.multiline = multiline);
    for entry in &*node.entries {
        let (name, bound) = prop_name(&node.tag, entry.field());
        if !is_option(name) {
            continue;
        }
        let (false, PropExpr::Literal(value)) = (bound, &entry.value) else {
            return fail(entry.span, format!("`{name}` requires a literal value"));
        };
        apply(&mut config, name, value)
            .map_err(|expected| invalid(entry.span, format!("`{name}` requires {expected}")))?;
    }
    Ok(Some(config))
}

pub(super) fn valid(name: &str, value: &UiValue) -> Option<bool> {
    is_option(name).then(|| apply(&mut TextEditConfig::default(), name, value).is_ok())
}

fn apply(config: &mut TextEditConfig, name: &str, value: &UiValue) -> Result<(), &'static str> {
    let flag = match name {
        "multiline" => &mut config.multiline,
        "primary-enter-submit" => &mut config.submit_on_primary_enter,
        "clear-on-escape" => &mut config.clear_on_escape,
        "select-all-on-focus" => &mut config.select_all_on_focus,
        "deselect-on-focus-loss" => &mut config.deselect_on_focus_loss,
        "middle-mouse-paste" => &mut config.middle_mouse_paste,
        "max-length" => {
            config.max_length = optional_integer(value).ok_or("a non-negative integer or null")?;
            return Ok(());
        }
        "caret-blink-ms" => {
            config.caret_blink_interval_ms =
                optional_integer(value).ok_or("a u32 millisecond count or null")?;
            return Ok(());
        }
        "ime-purpose" => {
            config.ime_purpose = match value.as_str() {
                Some("normal") => ImePurpose::Normal,
                Some("password") => ImePurpose::Password,
                Some("number") => ImePurpose::Number,
                Some("decimal") => ImePurpose::Decimal,
                Some("email") => ImePurpose::Email,
                Some("url") => ImePurpose::Url,
                Some("phone") => ImePurpose::Phone,
                Some("search") => ImePurpose::Search,
                _ => return Err("a named IME purpose"),
            };
            return Ok(());
        }
        "input-mode" => {
            config.input_mode = Some(
                value
                    .as_str()
                    .and_then(InputMode::named)
                    .ok_or("a named input mode")?,
            );
            return Ok(());
        }
        "enter-key-hint" => {
            config.enter_key_hint = Some(
                value
                    .as_str()
                    .and_then(EnterKeyHint::named)
                    .ok_or("a named enter key hint")?,
            );
            return Ok(());
        }
        _ => return Err("a named editor option"),
    };
    *flag = value.as_bool().ok_or("a literal boolean")?;
    Ok(())
}

fn optional_integer<T: TryFrom<i64>>(value: &UiValue) -> Option<Option<T>> {
    if *value == UiValue::Null {
        return Some(None);
    }
    Some(Some(T::try_from(value.as_i64()?).ok()?))
}
