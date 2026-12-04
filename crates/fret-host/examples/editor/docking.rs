use dockspace::{
    host::{OwnedContainedFrame, OwnedPane, SurfaceDisplayList},
    model::{DockspaceLayout, DockspaceNode, ItemId, RootId, SurfaceId},
    policy::DockPolicy,
    runtime::{
        DockspaceSession,
        paint::SurfacePaintDisposition,
        persistence::{DockspaceDocumentBootstrap, DockspaceDocumentId},
    },
};
use fret_host::{SurfaceId as PaneId, session::HostSession};

use super::{CONSOLE, PREVIEW, Result, SCENE};

pub(super) const SURFACE: SurfaceId = SurfaceId::new(1);
const PANES: [(PaneId, &str, &str); 3] = [
    (SCENE, "scene", "Scene"),
    (CONSOLE, "console", "Console"),
    (PREVIEW, "preview", "Preview"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PaneItems {
    pub scene: ItemId,
    pub console: ItemId,
    pub preview: ItemId,
}

impl PaneItems {
    fn from_keys<E>(
        mut lookup: impl FnMut(&str) -> std::result::Result<ItemId, E>,
    ) -> std::result::Result<Self, E> {
        let [scene, console, preview] = PANES.map(|(_, key, _)| lookup(key));
        Ok(Self {
            scene: scene?,
            console: console?,
            preview: preview?,
        })
    }
}

pub(super) fn install_workspace(
    host: &mut HostSession,
    snapshot: Option<&[u8]>,
) -> Result<PaneItems> {
    if let Some(json) = snapshot {
        let restored = read_document(json)?;
        let items = PaneItems::from_keys(|key| {
            restored
                .item_id_for_external_key(key)
                .ok_or_else(|| format!("Editor workspace is missing the `{key}` pane key"))
        })?;
        host.restore_dockspace_document(json, panel_id)?;
        return Ok(items);
    }

    let mut bootstrap =
        DockspaceDocumentBootstrap::new(DockspaceDocumentId::from_name("fret-editor"));
    let items = PaneItems::from_keys(|key| bootstrap.ensure_item(key))?;
    let layout = DockspaceLayout::single_surface(
        SURFACE,
        RootId::new(1),
        DockspaceNode::central_tabs([items.scene, items.console, items.preview]),
    )?;
    host.set_dockspace_document(
        layout,
        bootstrap,
        [
            (items.scene, SCENE),
            (items.console, CONSOLE),
            (items.preview, PREVIEW),
        ],
    )?;
    Ok(items)
}

pub(super) fn read_document(json: &[u8]) -> Result<DockspaceSession> {
    let mut policy = DockPolicy::default();
    policy.set_allow_contained_floating(true);
    policy.set_allow_native_surfaces(false);
    Ok(DockspaceSession::from_document_json(
        json,
        policy,
        |_, key| panel_id(key).is_some(),
    )?)
}

fn panel_id(key: &str) -> Option<PaneId> {
    PANES
        .iter()
        .find_map(|&(id, name, _)| (name == key).then_some(id))
}

pub(super) fn pane_title(id: PaneId, dirty: bool) -> Option<&'static str> {
    match (id, dirty) {
        (SCENE, true) => Some("Scene *"),
        (PREVIEW, true) => Some("Preview *"),
        _ => PANES
            .iter()
            .find_map(|&(pane, _, title)| (pane == id).then_some(title)),
    }
}

fn presented_pane(list: &SurfaceDisplayList, item: ItemId) -> Option<&OwnedPane> {
    list.panes()
        .find(|pane| pane.item == item && pane.paint == SurfacePaintDisposition::Visible)
}

pub(super) fn contained_frame(
    list: &SurfaceDisplayList,
    item: ItemId,
) -> Option<&OwnedContainedFrame> {
    let pane = presented_pane(list, item)?;
    list.contained_frames()
        .find(|frame| frame.root == pane.root)
}

pub(super) fn presented_floating(list: &SurfaceDisplayList, item: ItemId) -> Option<bool> {
    presented_pane(list, item)?;
    Some(contained_frame(list, item).is_some())
}

pub(super) fn shares_tab_group(list: &SurfaceDisplayList, first: ItemId, second: ItemId) -> bool {
    let tab_group = |item| {
        list.tabs()
            .find(|tab| tab.item == Some(item))
            .map(|tab| tab.tab_bar_visual_id)
    };
    tab_group(first).is_some_and(|group| tab_group(second) == Some(group))
}

pub(super) struct DockChrome;

impl DockChrome {
    pub(super) fn seed(_: &mut fret_data::DataStore, _: PaneId) {}
}
