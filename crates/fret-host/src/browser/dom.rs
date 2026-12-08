use std::collections::HashMap;

use fret_core::{
    ClipboardIntent, ClipboardRequest, NodeId, OccupantId, UiTree,
    semantics::{SemanticsFlags as Flags, SemanticsRole as Role},
};
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{
    ClipboardEvent, DataTransfer, Element, FocusOptions, HtmlElement, HtmlTextAreaElement,
    InputEvent, PointerEvent, ShadowRoot, ShadowRootInit, ShadowRootMode, VisualViewport,
};

use super::{
    AriaId, AriaNode, AriaProjection, AriaProjector, BrowserCoordinates, BrowserInputPhase,
    BrowserTextEdit, ClipboardEventData, ImeProxy, ImeProxySnapshot, dispatch_activated_clipboard,
    native_clipboard,
};

#[derive(Debug)]
struct DomNode {
    element: HtmlElement,
    target: OccupantId,
}

/// DOM endpoints for a browser surface. Use a dedicated element next to the canvas as `mount`.
/// The app owns event registration and routes normalized events to its retained surface.
#[derive(Debug)]
pub struct BrowserDom {
    mount: HtmlElement,
    shadow: Option<ShadowRoot>,
    textarea: Option<HtmlTextAreaElement>,
    proxy_target: Option<OccupantId>,
    nodes: HashMap<AriaId, DomNode>,
    next_id: u64,
}

impl BrowserDom {
    pub fn new(mount: HtmlElement) -> Self {
        Self {
            mount,
            shadow: None,
            textarea: None,
            proxy_target: None,
            nodes: HashMap::new(),
            next_id: 0,
        }
    }

    /// The input event target once a text editor has used the proxy.
    pub fn textarea(&self) -> Option<&HtmlTextAreaElement> {
        self.textarea.as_ref()
    }

    fn shadow(&mut self) -> Result<&ShadowRoot, JsValue> {
        if self.shadow.is_none() {
            self.shadow = Some(
                self.mount
                    .attach_shadow(&ShadowRootInit::new(ShadowRootMode::Open))?,
            );
        }
        Ok(self.shadow.as_ref().expect("initialized shadow root"))
    }

    fn create_element<T: JsCast>(&self, tag: &str) -> Result<T, JsValue> {
        let document = self
            .mount
            .owner_document()
            .ok_or_else(|| JsValue::from_str("missing browser document"))?;
        document.create_element(tag)?.dyn_into().map_err(Into::into)
    }

    /// Updates the existing textarea in place. Call before synchronous pointer focus and
    /// after layout and input. Composition updates leave its native value and range alone.
    pub fn sync_ime(&mut self, snapshot: Option<&ImeProxySnapshot>) -> Result<(), JsValue> {
        let Some(snapshot) = snapshot else {
            self.proxy_target = None;
            if let Some(textarea) = &self.textarea {
                textarea.blur()?;
                textarea.set_value("");
            }
            return Ok(());
        };
        if self.textarea.is_none() {
            let textarea: HtmlTextAreaElement = self.create_element("textarea")?;
            textarea.set_id("fret-ime-proxy");
            textarea.set_tab_index(-1);
            let style = textarea.style();
            style.set_property("position", "fixed")?;
            style.set_property("margin", "0")?;
            style.set_property("padding", "0")?;
            style.set_property("border", "0")?;
            style.set_property("opacity", "0")?;
            style.set_property("pointer-events", "none")?;
            style.set_property(
                "font-size",
                &format!("{}px", ImeProxySnapshot::FONT_SIZE_PX),
            )?;
            self.shadow()?.append_child(&textarea)?;
            self.textarea = Some(textarea);
        }
        let textarea = self.textarea.as_ref().expect("initialized textarea");
        self.proxy_target = Some(snapshot.target);
        textarea.set_attribute("inputmode", snapshot.input_mode)?;
        attribute(textarea, "enterkeyhint", snapshot.enter_key_hint)?;
        let style = textarea.style();
        let rect = snapshot.caret_css;
        for (property, value) in [
            ("left", rect.x),
            ("top", rect.y),
            ("width", rect.width.max(1.0)),
            ("height", rect.height.max(1.0)),
        ] {
            style.set_property(property, &format!("{value}px"))?;
        }
        if let Some(mirror) = &snapshot.surrounding {
            if textarea.value() != mirror.text {
                textarea.set_value(&mirror.text);
            }
            let start = mirror.selection_utf16.start as u32;
            let end = mirror.selection_utf16.end as u32;
            let direction = if mirror.selection_backward {
                "backward"
            } else {
                "forward"
            };
            if textarea.selection_start()? != Some(start)
                || textarea.selection_end()? != Some(end)
                || start != end && textarea.selection_direction()?.as_deref() != Some(direction)
            {
                textarea.set_selection_range_with_direction(start, end, direction)?;
            }
        }
        Ok(())
    }

    /// Called from `ImeProxy::focus_on_pointer_down` after synchronizing its snapshot.
    pub fn focus_from_pointer(
        &self,
        projector: &AriaProjector,
        event: &PointerEvent,
        target: OccupantId,
    ) -> Result<(), JsValue> {
        if let Some(textarea) = self
            .textarea
            .as_ref()
            .filter(|_| self.proxy_target == Some(target))
        {
            event.prevent_default();
            projector
                .reconcile_focus(|| focus_element(textarea))
                .transpose()?;
        }
        Ok(())
    }

    /// Projects the currently visible semantic elements, each with a stable shadow DOM ID.
    pub fn sync_aria(
        &mut self,
        projector: &AriaProjector,
        projection: AriaProjection,
    ) -> Result<(), JsValue> {
        if !projector.is_active() {
            return Ok(());
        }
        for node in &projection.nodes {
            if let Some(entry) = self.nodes.get_mut(&node.id) {
                entry.target = node.target;
            } else {
                let element: HtmlElement = self.create_element("div")?;
                element.set_id(&format!("fret-aria-{}", self.next_id));
                self.next_id += 1;
                let style = element.style();
                style.set_property("position", "fixed")?;
                style.set_property("top", "0")?;
                style.set_property("left", "0")?;
                style.set_property("pointer-events", AriaNode::POINTER_EVENTS)?;
                style.set_property("color", "transparent")?;
                self.shadow()?.append_child(&element)?;
                self.nodes.insert(
                    node.id.clone(),
                    DomNode {
                        element,
                        target: node.target,
                    },
                );
            }
        }
        let mut nodes_by_target = HashMap::with_capacity(projection.nodes.len() + 1);
        let mut children: HashMap<&AriaId, Vec<String>> = HashMap::new();
        let lookup = |id| self.element_for(id);
        for node in projection.nodes.iter().chain(&projection.ime_proxy) {
            if let Some(element) = lookup(&node.id) {
                nodes_by_target.insert(node.target.node, element.id());
                if let Some(parent) = &node.parent {
                    children.entry(parent).or_default().push(element.id());
                }
            }
        }
        for node in &projection.nodes {
            let element = &self.nodes[&node.id].element;
            let style = element.style();
            style.set_property("transform", &node.css_transform())?;
            style.set_property("width", &format!("{}px", node.rect_css.width))?;
            style.set_property("height", &format!("{}px", node.rect_css.height))?;
            element.set_tab_index(if node.semantics.flags.contains(Flags::FOCUSABLE) {
                0
            } else {
                -1
            });
            if node.semantics.role == Role::Text {
                element.set_text_content(node.semantics.value.as_deref());
            }
            apply_semantics(
                element,
                Some(node),
                &nodes_by_target,
                children.get(&node.id),
            )?;
        }
        if let Some(textarea) = &self.textarea {
            apply_semantics(
                textarea,
                projection.ime_proxy.as_ref(),
                &nodes_by_target,
                None,
            )?;
        }
        if let Some(element) = projection.focus.as_ref().and_then(lookup)
            && self
                .shadow
                .as_ref()
                .and_then(ShadowRoot::active_element)
                .as_ref()
                != Some(element.as_ref())
        {
            projector
                .reconcile_focus(|| focus_element(element))
                .transpose()?;
        }
        self.nodes.retain(|_, item| {
            let live = nodes_by_target
                .get(&item.target.node)
                .is_some_and(|id| *id == item.element.id());
            if !live {
                item.element.remove();
            }
            live
        });
        Ok(())
    }

    fn element_for(&self, id: &AriaId) -> Option<&HtmlElement> {
        match id {
            AriaId::ImeProxy => self.textarea.as_ref().map(AsRef::as_ref),
            _ => self.nodes.get(id).map(|entry| &entry.element),
        }
    }

    /// Looks up the retained focus target attached to a `focusin` event inside the shadow root.
    pub fn aria_target(&self, element: &Element) -> Option<OccupantId> {
        if self
            .textarea
            .as_ref()
            .is_some_and(|proxy| element == AsRef::<Element>::as_ref(proxy))
        {
            return self.proxy_target;
        }
        self.nodes
            .values()
            .find(|node| element == AsRef::<Element>::as_ref(&node.element))
            .map(|node| node.target)
    }

    /// The visual viewport origin in CSS pixels, sampled during the current layout turn.
    pub fn coordinates(
        canvas_origin: [f32; 2],
        viewport: Option<&VisualViewport>,
    ) -> BrowserCoordinates {
        BrowserCoordinates {
            canvas_origin,
            visual_viewport_offset: viewport.map_or([0.0; 2], |view| {
                [view.offset_left() as f32, view.offset_top() as f32]
            }),
        }
    }

    pub fn native_clipboard(
        tree: &mut UiTree,
        root: NodeId,
        intent: ClipboardIntent,
        event: &ClipboardEvent,
    ) -> bool {
        let handled = event
            .clipboard_data()
            .is_some_and(|mut data| native_clipboard(tree, root, intent, &mut data));
        if handled {
            event.prevent_default();
        }
        handled
    }

    /// Normalizes either DOM text input event and applies any synchronous cancellation.
    pub fn text_input(
        ime: &mut ImeProxy,
        tree: &mut UiTree,
        root: NodeId,
        event: &InputEvent,
        monotonic_ns: u64,
    ) -> bool {
        let data = event.data();
        let edit = match event.input_type().as_str() {
            _ if event.is_composing() => BrowserTextEdit::Composition,
            "insertCompositionText" | "insertFromComposition" | "deleteCompositionText" => {
                BrowserTextEdit::Composition
            }
            "insertFromPaste" | "deleteByCut" => BrowserTextEdit::Clipboard,
            "insertLineBreak" | "insertParagraph" => BrowserTextEdit::LineBreak,
            "deleteContentBackward" => BrowserTextEdit::DeleteBackward,
            "deleteContentForward" => BrowserTextEdit::DeleteForward,
            "insertText" | "insertReplacementText" if let Some(data) = &data => {
                BrowserTextEdit::Insert(data)
            }
            _ => return false,
        };
        let phase = if event.type_() == "beforeinput" {
            BrowserInputPhase::BeforeInput {
                cancelable: event.cancelable(),
            }
        } else {
            BrowserInputPhase::Input
        };
        let result = ime.text_input(tree, root, phase, edit, monotonic_ns);
        if result.prevent_default {
            event.prevent_default();
        }
        result.consumed
    }

    /// Read browser activation and start the requested operation inside the event turn.
    pub fn activated_clipboard<T>(
        tree: &mut UiTree,
        dispatch: impl FnOnce(&mut UiTree) -> Option<ClipboardRequest>,
        begin: impl FnOnce(&mut UiTree, ClipboardRequest) -> T,
    ) -> Option<T> {
        let active = web_sys::window().is_some_and(|window| {
            let activation = window.navigator().user_activation();
            !activation.is_undefined() && !activation.is_null() && activation.is_active()
        });
        dispatch_activated_clipboard(tree, active, dispatch, begin)
    }
}

impl ClipboardEventData for DataTransfer {
    fn read_text(&mut self) -> Option<String> {
        self.get_data("text/plain").ok()
    }
    fn write_text(&mut self, text: &str) -> bool {
        self.set_data("text/plain", text).is_ok()
    }
}

fn focus_element(element: &HtmlElement) -> Result<(), JsValue> {
    let options = FocusOptions::new();
    options.set_prevent_scroll(true);
    element.focus_with_options(&options)
}

fn attribute(element: &Element, name: &str, value: Option<&str>) -> Result<(), JsValue> {
    match value {
        Some(value) => element.set_attribute(name, value),
        None => element.remove_attribute(name),
    }
}

fn apply_semantics(
    element: &Element,
    node: Option<&AriaNode>,
    ids: &HashMap<NodeId, String>,
    children: Option<&Vec<String>>,
) -> Result<(), JsValue> {
    let semantic = node.map(|node| &node.semantics);
    let role = semantic.and_then(|semantic| match semantic.role {
        Role::Auto | Role::Box | Role::Custom | Role::Text => None,
        Role::MultilineTextInput => Some("textbox"),
        Role::ScrollView | Role::Viewport => Some("group"),
        Role::Splitter => Some("separator"),
        role => Role::AUTHORED_NAMES
            .iter()
            .copied()
            .find(|name| Role::from_name(name) == Some(role)),
    });
    let flag = |flag| {
        semantic
            .filter(|semantic| semantic.flags.contains(flag))
            .map(|_| "true")
    };
    let required = semantic
        .and_then(|semantic| semantic.properties.as_ref()?.required)
        .map(|required| if required { "true" } else { "false" });
    let owns = children.map(|children| children.join(" "));
    let label = semantic.map(|semantic| {
        semantic
            .labelled_by_targets()
            .filter_map(|id| ids.get(&id).map(String::as_str))
            .collect::<Vec<_>>()
            .join(" ")
    });
    let description = semantic.map(|semantic| {
        semantic
            .described_by_targets()
            .filter_map(|id| ids.get(&id).map(String::as_str))
            .collect::<Vec<_>>()
            .join(" ")
    });
    for (name, value) in [
        ("role", role),
        (
            "aria-label",
            semantic.and_then(|semantic| semantic.label.as_deref()),
        ),
        (
            "aria-description",
            semantic.and_then(|semantic| semantic.description.as_deref()),
        ),
        (
            "aria-labelledby",
            label.as_deref().filter(|label| !label.is_empty()),
        ),
        (
            "aria-describedby",
            description
                .as_deref()
                .filter(|description| !description.is_empty()),
        ),
        (
            "aria-multiline",
            semantic
                .filter(|semantic| semantic.role == Role::MultilineTextInput)
                .map(|_| "true"),
        ),
        ("aria-disabled", flag(Flags::DISABLED)),
        ("aria-readonly", flag(Flags::READ_ONLY)),
        ("aria-invalid", flag(Flags::INVALID)),
        ("aria-selected", flag(Flags::SELECTED)),
        ("aria-required", required),
        ("aria-owns", owns.as_deref()),
    ] {
        attribute(element, name, value)?;
    }
    Ok(())
}
