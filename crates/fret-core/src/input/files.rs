use std::path::{Path, PathBuf};

use crate::{
    ChangeSource, CueTrigger, EventKind, NodeId, PseudoState, SeatId, UiTree,
    behaviors::Interaction,
};

use super::{DragKindId, HitFilter, InputResponse, UiAction};

#[derive(Debug, Clone, Copy)]
pub(super) struct FileHover {
    root: NodeId,
    point: [f32; 2],
    target: Option<NodeId>,
    filtered: bool,
}

impl UiTree {
    pub(super) fn hover_external_files(
        &mut self,
        root: NodeId,
        point: [f32; 2],
        paths: &[PathBuf],
        filter: Option<&HitFilter<'_>>,
    ) -> InputResponse {
        if paths.is_empty() || self.kind(root).is_none() || !point.into_iter().all(f32::is_finite) {
            return self.leave_external_files(root);
        }
        let target = self.file_target(root, point, filter);
        self.set_file_hover(Some(FileHover {
            root,
            point,
            target,
            filtered: filter.is_some(),
        }));
        InputResponse::routed(target, false)
    }

    pub(super) fn drop_external_files(
        &mut self,
        root: NodeId,
        point: [f32; 2],
        paths: Vec<PathBuf>,
        filter: Option<&HitFilter<'_>>,
    ) -> InputResponse {
        self.leave_external_files(root);
        let target = (!paths.is_empty())
            .then(|| self.file_target(root, point, filter))
            .flatten();
        if let Some(target) = target {
            self.emit_action(UiAction::ExternalFileDrop {
                target,
                paths,
                surface: self.surface_origin(root),
            });
            let _ = self.trigger(target, &EventKind::Drop, ChangeSource::Mouse);
            let _ = self.emit_cue(
                target,
                CueTrigger::Drop,
                ChangeSource::Mouse,
                SeatId::PRIMARY,
                point,
            );
        }
        InputResponse::routed(target, false)
    }

    pub(crate) fn leave_external_files(&mut self, root: NodeId) -> InputResponse {
        let over = self.input.file_hover.filter(|hover| hover.root == root);
        if over.is_some() {
            self.set_file_hover(None);
        }
        InputResponse::routed(over.and_then(|hover| hover.target), false)
    }

    pub(super) fn reconcile_file_hover(&mut self, root: NodeId, filter: Option<&HitFilter<'_>>) {
        let Some(mut over) = self.input.file_hover.filter(|over| over.root == root) else {
            return;
        };
        if over.filtered && filter.is_none() {
            over.target = over.target.filter(|&id| {
                self.can_interact_in(root, id, Interaction::Pointer)
                    && self
                        .drop_target(id)
                        .is_some_and(|zone| zone.accepts.contains(&DragKindId::EXTERNAL_FILES))
            });
        } else {
            over.target = self.file_target(root, over.point, filter);
        }
        self.set_file_hover(Some(over));
    }

    pub(super) fn clear_file_hover_in(&mut self, contains: impl Fn(&Self, NodeId) -> bool) {
        if let Some(mut hover) = self.input.file_hover {
            if contains(self, hover.root) {
                self.set_file_hover(None);
            } else if hover.target.is_some_and(|target| contains(self, target)) {
                hover.target = None;
                self.set_file_hover(Some(hover));
            }
        }
    }

    fn file_target(
        &self,
        root: NodeId,
        point: [f32; 2],
        filter: Option<&HitFilter<'_>>,
    ) -> Option<NodeId> {
        self.drop_target_at(
            root,
            point,
            DragKindId::EXTERNAL_FILES,
            filter,
            |_, _, _| true,
        )
        .map(|(target, _)| target)
    }

    fn set_file_hover(&mut self, hover: Option<FileHover>) {
        let old = std::mem::replace(&mut self.input.file_hover, hover);
        self.update_drop_highlight(
            old.and_then(|hover| hover.target),
            hover.and_then(|hover| hover.target),
        );
    }

    pub(super) fn update_drop_highlight(&mut self, old: Option<NodeId>, new: Option<NodeId>) {
        if old != new {
            let file_target = self.input.file_hover.and_then(|hover| hover.target);
            let internal_target = self.drag_over().map(|(target, _)| target);
            for id in [old, new].into_iter().flatten() {
                let over = file_target == Some(id) || internal_target == Some(id);
                self.set_pseudo_state(id, PseudoState::DRAG_OVER, over);
            }
        }
    }
}

pub(super) mod paths {
    use std::borrow::Cow;

    use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};

    use super::{Path, PathBuf};

    #[derive(Serialize, Deserialize)]
    enum EncodedPath<'a> {
        Utf8(Cow<'a, str>),
        Unix(Cow<'a, [u8]>),
        Windows(Vec<u16>),
    }

    impl<'a> EncodedPath<'a> {
        fn from_path(path: &'a Path) -> Self {
            if let Some(text) = path.to_str() {
                return Self::Utf8(Cow::Borrowed(text));
            }
            #[cfg(unix)]
            {
                use std::os::unix::ffi::OsStrExt;
                Self::Unix(Cow::Borrowed(path.as_os_str().as_bytes()))
            }
            #[cfg(windows)]
            {
                use std::os::windows::ffi::OsStrExt;
                Self::Windows(path.as_os_str().encode_wide().collect())
            }
            #[cfg(not(any(unix, windows)))]
            Self::Utf8(path.to_string_lossy())
        }

        fn into_path(self) -> Option<PathBuf> {
            #[cfg(any(unix, windows))]
            use std::ffi::OsString;

            match self {
                Self::Utf8(text) => Some(PathBuf::from(text.into_owned())),
                #[cfg(unix)]
                Self::Unix(bytes) => {
                    use std::os::unix::ffi::OsStringExt;
                    Some(PathBuf::from(OsString::from_vec(bytes.into_owned())))
                }
                #[cfg(windows)]
                Self::Windows(wide) => {
                    use std::os::windows::ffi::OsStringExt;
                    Some(PathBuf::from(OsString::from_wide(&wide)))
                }
                _ => None,
            }
        }
    }

    pub fn serialize<S: Serializer>(paths: &[PathBuf], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(paths.iter().map(|path| EncodedPath::from_path(path)))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<PathBuf>, D::Error> {
        Vec::<EncodedPath>::deserialize(deserializer)?
            .into_iter()
            .map(|path| {
                path.into_path()
                    .ok_or_else(|| Error::custom("file path uses a foreign OS encoding"))
            })
            .collect()
    }
}
