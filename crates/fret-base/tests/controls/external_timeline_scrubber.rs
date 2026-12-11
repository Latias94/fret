#![forbid(unsafe_code)]

use crate::fixture::find_by_key;

use fret_base::{
    ChangeReason, ControlMetadata, ControlPortSpec, ControlProjector, ControlledPort, EditKey,
    EditOrigin, EditProposal, EffectOp, MountedParts, PartId, PortKind, PortMode, Projection,
    ProjectionSpec, StepOutput, WriteOutcome,
};
use fret_core::{
    ChangeSource, EditMode, EditPhase, FocusMode, FocusOnPointer, InputEvent, NodeId,
    PointerButton, PointerId, PseudoState, SeatId, TransactionId, UiAction, UiTree,
    WriterAuthority,
    input::{ControlKeys, PointerCapture},
    layout::{LayoutPass, ViewportMetrics},
    semantics::{ControlSemantics, SemanticsActions, SemanticsNumeric, SemanticsRole},
};
use fret_data::{
    DataStore, PathId, UiValue, parse_blueprint,
    patch::{CustomTagSpec, MountDelta, MountOptions, MountedBlueprint},
    schema::PartSpec,
};

const TRACK: PartId = PartId("track");
const PLAYHEAD: PartId = PartId("playhead");
const HANDLE: PartId = PartId("handle");
const VALUE: ControlPortSpec = ControlPortSpec::value(PortKind::Number);
const RULES: &[ProjectionSpec] = &[
    ProjectionSpec {
        part: Some(HANDLE),
        role: SemanticsRole::Slider,
        pseudo_states: PseudoState::READ_ONLY,
        state_attrs: &["data-scrubbing"],
    },
    ProjectionSpec {
        part: Some(PLAYHEAD),
        role: SemanticsRole::Box,
        pseudo_states: PseudoState::empty(),
        state_attrs: &["data-state"],
    },
];
const TAG: CustomTagSpec = CustomTagSpec::new("timeline_scrubber", &[])
    .with_parts(&[
        PartSpec::required(TRACK.0),
        PartSpec::required(PLAYHEAD.0),
        PartSpec::required(HANDLE.0),
    ])
    .with_properties(&VALUE.value_properties())
    .with_control_metadata(&[VALUE], RULES)
    .with_control_behavior(ControlMetadata {
        focus_owner: Some(HANDLE),
        active_descendant_target: None,
        keyed_parts: &[],
        visual_outputs: &[],
        parked_input_keepalive: false,
    });
const TAGS: &[CustomTagSpec] = &[
    TAG,
    CustomTagSpec::new("nested", &[]).with_parts(&[PartSpec::optional(HANDLE.0)]),
];

const SOURCE: &str = r#"
@fret(1)
extern playback: Number
export component Timeline() {
    timeline_scrubber &timeline(key: "timeline", value <=> playback, w: 200px, h: 24px) {
        row {
            row &track(w: 100px, h: 24px) as export part track
            row &playhead(w: 10px, h: 24px) as export part playhead
            row &handle(w: 90px, h: 24px) as export part handle
        }
    }
}
"#;

struct TimelineScrubber {
    parts: MountedParts,
    projector: ControlProjector,
    port: ControlledPort,
    gesture: Option<(EditKey, PointerCapture, TransactionId)>,
}

impl TimelineScrubber {
    fn new(tree: &mut UiTree, store: &DataStore, mount: &MountedBlueprint, root: NodeId) -> Self {
        let mut scrubber = Self {
            parts: MountedParts::new(tree, mount, root, &TAG),
            projector: ControlProjector::with_channel(tree, "timeline"),
            port: ControlledPort::new(root, VALUE, UiValue::F64(0.0)),
            gesture: None,
        };
        assert!(scrubber.port.sync(tree, store, mount, &scrubber.parts));
        scrubber.project(tree);
        scrubber
    }

    fn sync(&mut self, tree: &mut UiTree, store: &mut DataStore, mount: &mut MountedBlueprint) {
        let delta = mount.take_delta(store);
        self.parts.sync(tree, mount, &delta, &self.projector);
        assert!(self.port.sync(tree, store, mount, &self.parts));
        self.gesture = self
            .gesture
            .filter(|(key, _, _)| Some(*key) == self.port.edit_key());
        self.project(tree);
    }

    fn project(&self, tree: &mut UiTree) {
        let view = self.port.view();
        let value = view.displayed.as_f64().unwrap();
        let handle = self.parts.part(HANDLE).unwrap();
        self.projector.configure_activation(
            tree,
            &self.parts,
            handle,
            FocusMode::All,
            ControlKeys::HORIZONTAL,
        );
        let mut pseudo = PseudoState::empty();
        pseudo.set(PseudoState::READ_ONLY, !view.writable);
        let projection = Projection {
            pseudo,
            scrubbing: self.port.draft_phase() == Some(fret_base::DraftPhase::Editing),
            semantics: ControlSemantics {
                numeric: Some(SemanticsNumeric {
                    value,
                    min: 0.0,
                    max: 100.0,
                    step: 1.0,
                }),
                actions: if view.writable {
                    SemanticsActions::SET_VALUE
                } else {
                    SemanticsActions::empty()
                },
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(self.projector.project_part(
            tree,
            &self.parts,
            TAG.projections(),
            handle,
            Some(HANDLE),
            projection
        ));
        let playhead = Projection {
            state: Some(
                if self.port.draft_phase() == Some(fret_base::DraftPhase::Editing) {
                    "scrubbing"
                } else {
                    "idle"
                },
            ),
            ..Projection::default()
        };
        assert!(self.projector.project_part(
            tree,
            &self.parts,
            RULES,
            self.parts.part(PLAYHEAD).unwrap(),
            Some(PLAYHEAD),
            playhead
        ));
    }

    fn event(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        event: InputEvent,
    ) -> Option<EditKey> {
        let handle = self.parts.part(HANDLE).unwrap();
        let mut output = StepOutput::<()>::default();
        let origin = match event {
            InputEvent::PointerDown {
                id,
                button: PointerButton::Primary,
                point,
                ..
            } if self.gesture.is_none() => {
                if tree
                    .dispatch(surface, event.clone(), Default::default())
                    .target
                    != Some(handle)
                {
                    return None;
                }
                let capture = PointerCapture {
                    id,
                    target: handle,
                    button: PointerButton::Primary,
                    pointer_lock: false,
                    cancel_on_escape: true,
                };
                output.proposal = Some(scrub(point, EditPhase::Begin));
                output.effects.push(EffectOp::Capture(capture));
                Some(EditOrigin {
                    target: handle,
                    surface,
                    seat: SeatId::PRIMARY,
                    source: id.source(),
                })
            }
            InputEvent::PointerMove { id, point, .. }
                if self.gesture.is_some_and(|(_, capture, _)| capture.id == id) =>
            {
                output.proposal = Some(scrub(point, EditPhase::Live));
                None
            }
            InputEvent::PointerUp { id, button, point }
                if self.gesture.is_some_and(|(_, capture, _)| {
                    (capture.id, capture.button) == (id, button)
                }) =>
            {
                output.proposal = Some(scrub(point, EditPhase::Commit));
                output.effects.push(EffectOp::Release(self.gesture?.1));
                None
            }
            InputEvent::PointerCancel { id }
                if self.gesture.is_some_and(|(_, capture, _)| capture.id == id) =>
            {
                let (_, _, token) = self.gesture.take()?;
                let _ = tree.dispatch(surface, event, Default::default());
                let key = self
                    .port
                    .capture_lost(tree, token, ChangeReason::CaptureLost);
                self.project(tree);
                return key;
            }
            _ => return None,
        };
        let proposal = output.proposal?;
        let key = match proposal.phase {
            EditPhase::Begin => self.port.begin(tree, store, &self.parts, origin?, proposal),
            EditPhase::Live => self.port.live(tree, self.gesture?.0, proposal),
            EditPhase::Commit => self.port.commit(tree, store, self.gesture?.0, proposal),
            _ => None,
        };
        for effect in output.effects {
            match effect {
                EffectOp::Capture(capture) => {
                    let key = key?;
                    let Some(token) = self.port.capture(tree, key, capture) else {
                        self.port.cancel(tree, ChangeReason::Programmatic, false);
                        return None;
                    };
                    self.gesture = Some((key, capture, token));
                }
                EffectOp::Release(_) => {
                    self.gesture = None;
                    if key.is_none() {
                        self.port.cancel(tree, ChangeReason::Programmatic, false);
                    }
                    let _ = tree.dispatch(surface, event.clone(), Default::default());
                }
                EffectOp::Focus(node) => {
                    tree.set_focus(Some(node));
                }
                _ => {}
            }
        }
        self.project(tree);
        key
    }
}

fn scrub(point: [f32; 2], phase: EditPhase) -> EditProposal {
    EditProposal::absolute(
        UiValue::F64(f64::from(point[0] - 110.0).clamp(0.0, 100.0)),
        phase,
        ChangeReason::Drag,
    )
}

fn down() -> InputEvent {
    InputEvent::PointerDown {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        point: [130.0, 12.0],
    }
}

fn up() -> InputEvent {
    InputEvent::PointerUp {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        point: [155.0, 12.0],
    }
}

fn edits(
    tree: &mut UiTree,
    path: PathId,
    key: EditKey,
) -> Vec<(EditPhase, ChangeReason, EditMode)> {
    let mut edits = Vec::new();
    for action in tree.drain_actions() {
        let UiAction::SetPath {
            path: actual,
            phase,
            reason,
            mode,
            source_kind: ChangeSource::Mouse,
            tx,
            ..
        } = action
        else {
            panic!("unexpected action: {action:?}");
        };
        assert_eq!((actual, tx.0), (path, key.tx));
        edits.push((phase, reason, mode));
    }
    edits
}

#[test]
fn timeline_scrubber_uses_the_public_mount_projection_and_port_protocol() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let path = store.path("playback");
    let alternate = store.path("alternate");
    assert!(store.set(path, UiValue::F64(10.0)));
    assert!(store.set(alternate, UiValue::F64(70.0)));
    let mut mount = parse_blueprint(SOURCE)
        .unwrap()
        .compile(TAGS)
        .unwrap()
        .mount(
            &mut tree,
            &mut store,
            "Timeline",
            MountOptions {
                track_changes: true,
                ..Default::default()
            },
        )
        .unwrap();
    let surface = mount.root();
    let root = find_by_key(&tree, &store, &mount, surface, "timeline").unwrap();
    let mut foreign_port = ControlledPort::new(root, VALUE, UiValue::F64(0.0));
    let parts = MountedParts::new(&tree, &mount, root, &TAG);
    assert!(!foreign_port.sync(&mut tree, &DataStore::new(), &mount, &parts));
    assert!(!foreign_port.view().writable);
    assert!(foreign_port.sync(&mut tree, &store, &mount, &parts));
    let mut scrubber = TimelineScrubber::new(&mut tree, &store, &mount, root);
    let handle = scrubber.parts.part(HANDLE).unwrap();
    let playhead = scrubber.parts.part(PLAYHEAD).unwrap();
    assert!(scrubber.parts.part(TRACK).is_some());
    assert_eq!(
        tree.semantic_node(handle).unwrap().role,
        SemanticsRole::Slider
    );
    assert_eq!(tree.state_attr(playhead, "data-state"), Some("idle"));
    assert!(scrubber.projector.project_part(
        &mut tree,
        &scrubber.parts,
        &[ProjectionSpec {
            state_attrs: &[],
            ..RULES[1]
        }],
        playhead,
        Some(PLAYHEAD),
        Projection::default(),
    ));
    assert_eq!(tree.state_attr(playhead, "data-state"), None);
    scrubber.sync(&mut tree, &mut store, &mut mount);
    tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 24.0])));

    let key = scrubber
        .event(&mut tree, &mut store, surface, down())
        .unwrap();
    assert_eq!(tree.state_attr(handle, "data-scrubbing"), Some("true"));
    assert_eq!(
        scrubber.event(
            &mut tree,
            &mut store,
            surface,
            InputEvent::PointerMove {
                id: PointerId::Touch(2),
                point: [190.0, 12.0],
                delta: [60.0, 0.0]
            }
        ),
        None
    );
    assert_eq!(
        scrubber.event(
            &mut tree,
            &mut store,
            surface,
            InputEvent::PointerUp {
                id: PointerId::Mouse,
                button: PointerButton::Secondary,
                point: [190.0, 12.0]
            }
        ),
        None
    );
    let wrong = EditKey {
        tx: key.tx.wrapping_add(1),
        ..key
    };
    assert!(
        scrubber
            .port
            .live(&mut tree, wrong, scrub([190.0, 12.0], EditPhase::Live))
            .is_none()
    );
    assert!(
        scrubber
            .port
            .commit(
                &mut tree,
                &mut store,
                wrong,
                scrub([190.0, 12.0], EditPhase::Commit)
            )
            .is_none()
    );
    assert_eq!(scrubber.port.view().displayed, &UiValue::F64(20.0));
    assert_eq!(
        scrubber.event(
            &mut tree,
            &mut store,
            surface,
            InputEvent::PointerMove {
                id: PointerId::Mouse,
                point: [150.0, 12.0],
                delta: [20.0, 0.0],
            }
        ),
        Some(key)
    );
    assert_eq!(
        scrubber.event(&mut tree, &mut store, surface, up()),
        Some(key)
    );
    assert_eq!(
        edits(&mut tree, path, key),
        [
            (
                EditPhase::Begin,
                ChangeReason::Drag,
                EditMode::Absolute(UiValue::F64(10.0))
            ),
            (
                EditPhase::Live,
                ChangeReason::Drag,
                EditMode::Absolute(UiValue::F64(40.0))
            ),
            (
                EditPhase::Commit,
                ChangeReason::Drag,
                EditMode::Absolute(UiValue::F64(45.0))
            ),
        ]
    );
    assert!(store.set(path, UiValue::F64(44.0)));
    let revision = store.revision(path).unwrap();
    assert!(scrubber.port.acknowledge_write(
        &tree,
        key,
        WriteOutcome::Accepted {
            canonical: UiValue::F64(44.0),
            revision
        }
    ));
    mount.flush(&mut tree, &mut store).unwrap();
    scrubber.sync(&mut tree, &mut store, &mut mount);
    assert_eq!(
        tree.semantic_node(handle).unwrap().numeric.unwrap().value,
        44.0
    );
    assert_eq!(scrubber.port.revision(), revision);

    let late = scrubber
        .event(&mut tree, &mut store, surface, down())
        .unwrap();
    scrubber
        .event(&mut tree, &mut store, surface, up())
        .unwrap();
    edits(&mut tree, path, late);
    assert!(store.set(path, UiValue::F64(50.0)));
    let late_revision = store.revision(path).unwrap();
    assert!(store.set(path, UiValue::F64(60.0)));
    mount.flush(&mut tree, &mut store).unwrap();
    scrubber.sync(&mut tree, &mut store, &mut mount);
    assert!(scrubber.port.acknowledge_write(
        &tree,
        late,
        WriteOutcome::Accepted {
            canonical: UiValue::F64(50.0),
            revision: late_revision
        }
    ));
    scrubber.sync(&mut tree, &mut store, &mut mount);
    assert_eq!(scrubber.port.view().accepted, &UiValue::F64(60.0));
    assert_eq!(scrubber.port.revision(), store.revision(path).unwrap());
    assert!(!scrubber.port.acknowledge_write(
        &tree,
        late,
        WriteOutcome::Accepted {
            canonical: UiValue::F64(50.0),
            revision: late_revision
        }
    ));

    let key = scrubber
        .event(&mut tree, &mut store, surface, down())
        .unwrap();
    let lost_token = scrubber.gesture.unwrap().2;
    assert_eq!(
        scrubber.event(
            &mut tree,
            &mut store,
            surface,
            InputEvent::PointerCancel {
                id: PointerId::Mouse
            }
        ),
        Some(key)
    );
    assert_eq!(scrubber.event(&mut tree, &mut store, surface, up()), None);
    let actions = edits(&mut tree, path, key);
    assert_eq!(actions.len(), 1);
    assert_eq!(
        (actions[0].0, actions[0].1),
        (EditPhase::Cancel, ChangeReason::CaptureLost)
    );

    let key = scrubber
        .event(&mut tree, &mut store, surface, down())
        .unwrap();
    assert!(
        scrubber
            .port
            .capture_lost(&mut tree, lost_token, ChangeReason::CaptureLost)
            .is_none()
    );
    assert_eq!(scrubber.port.edit_key(), Some(key));
    let rebound = SOURCE
        .replace("playback", "alternate")
        .replace("&handle", "&new_handle");
    store
        .reload_mount_with(
            &mut tree,
            &mut mount,
            parse_blueprint(&rebound).unwrap(),
            &mut (),
        )
        .unwrap();
    scrubber.sync(&mut tree, &mut store, &mut mount);
    let actions = edits(&mut tree, path, key);
    assert_eq!(
        (actions[0].0, actions[0].1),
        (EditPhase::Cancel, ChangeReason::Programmatic)
    );
    assert_eq!(scrubber.port.port().mode(), PortMode::TwoWay);
    assert_eq!(scrubber.port.port().read_path(), Some(alternate));
    assert_eq!(scrubber.port.view().accepted, &UiValue::F64(70.0));
    assert_ne!(scrubber.parts.part(HANDLE), Some(handle));

    let local = rebound.replace("value <=> alternate", "default_value: 5.0");
    store
        .reload_mount_with(
            &mut tree,
            &mut mount,
            parse_blueprint(&local).unwrap(),
            &mut (),
        )
        .unwrap();
    scrubber.sync(&mut tree, &mut store, &mut mount);
    assert_eq!(scrubber.port.port().mode(), PortMode::Local);
    tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 24.0])));
    let handle = scrubber.parts.part(HANDLE).unwrap();
    assert!(
        scrubber
            .event(&mut tree, &mut store, surface, down())
            .is_some()
    );
    scrubber.port.unmount(&mut tree);
    scrubber.parts.clear(&mut tree, &scrubber.projector);
    assert_eq!(tree.pointer_capture(PointerId::Mouse), None);
    assert_eq!(tree.state_attr(handle, "data-scrubbing"), None);
    assert_eq!(tree.state_attr(playhead, "data-state"), None);
    assert_eq!(tree.focus_mode(handle), FocusMode::None);
    assert!(
        !matches!(tree.semantic_node(handle), Some(node) if node.role == SemanticsRole::Slider)
    );
    mount.unmount(&mut tree, &mut store);
}

#[test]
fn authored_scrubs_publish_all_phases_and_keep_absolute_one_shots() {
    let source = r#"
@fret(1)
extern playback: Number
action seek(Number) = "timeline.seek"
component TimelineControl() wraps headless::TimelineScrubber {
    event change(Number)
    timeline_scrubber(key: "timeline", value: playback, w: 200px, h: 24px) {
        row(w: 100px, h: 24px) as export part track
        row(w: 10px, h: 24px) as export part playhead
        row(w: 90px, h: 24px) as export part handle
    }
}
export component Timeline() {
    TimelineControl {
        on change(value) => emit seek(value)
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let path = store.path("playback");
    assert!(store.set(path, UiValue::F64(10.0)));
    let mut mount = parse_blueprint(source)
        .unwrap()
        .compile(TAGS)
        .unwrap()
        .mount(
            &mut tree,
            &mut store,
            "Timeline",
            MountOptions {
                track_changes: true,
                ..Default::default()
            },
        )
        .unwrap();
    let surface = mount.root();
    let root = find_by_key(&tree, &store, &mount, surface, "timeline").unwrap();
    let mut scrubber = TimelineScrubber::new(&mut tree, &store, &mount, root);
    tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 24.0])));
    let origin = EditOrigin {
        target: scrubber.parts.part(HANDLE).unwrap(),
        surface,
        seat: SeatId::PRIMARY,
        source: ChangeSource::Mouse,
    };
    let check_phase = |tree: &mut UiTree,
                       store: &mut DataStore,
                       mount: &mut MountedBlueprint,
                       key: EditKey,
                       phase,
                       mode,
                       value| {
        let [published] = store
            .publish_frame(tree, [mount])
            .unwrap()
            .actions
            .try_into()
            .unwrap();
        let edit = published.edit.as_ref().unwrap();
        assert_eq!((edit.tx.0, edit.phase, &edit.mode), (key.tx, phase, &mode));
        assert_eq!(published.writer, Some(WriterAuthority::ControlledRequest));
        assert_eq!(published.occupant, tree.occupant_id(root));
        assert!(matches!(&published.action, UiAction::Trigger {
            source, action, payload: Some(UiValue::F64(payload)), seat, tx, ..
        } if *source == root && *payload == value && *seat == key.seat && tx.0 == key.tx
            && store.action_interner().resolve(*action) == Some("timeline.seek")));
    };
    let relative = |phase, delta| {
        EditProposal::relative(UiValue::F64(10.0 + delta), delta, phase, ChangeReason::Drag)
            .unwrap()
    };

    for terminal in [EditPhase::Cancel, EditPhase::Commit] {
        let key = scrubber
            .port
            .begin(
                &mut tree,
                &store,
                &scrubber.parts,
                origin,
                relative(EditPhase::Begin, 0.0),
            )
            .unwrap();
        check_phase(
            &mut tree,
            &mut store,
            &mut mount,
            key,
            EditPhase::Begin,
            EditMode::RelativeDelta(0.0),
            10.0,
        );
        assert_eq!(
            scrubber
                .port
                .live(&mut tree, key, relative(EditPhase::Live, 4.0)),
            Some(key)
        );
        check_phase(
            &mut tree,
            &mut store,
            &mut mount,
            key,
            EditPhase::Live,
            EditMode::RelativeDelta(4.0),
            14.0,
        );
        let delta = if terminal == EditPhase::Cancel {
            assert_eq!(
                scrubber
                    .port
                    .cancel(&mut tree, ChangeReason::CaptureLost, false),
                Some(key)
            );
            0.0
        } else {
            assert_eq!(
                scrubber
                    .port
                    .commit(&mut tree, &mut store, key, relative(EditPhase::Commit, 4.0)),
                Some(key)
            );
            4.0
        };
        check_phase(
            &mut tree,
            &mut store,
            &mut mount,
            key,
            terminal,
            EditMode::RelativeDelta(delta),
            14.0,
        );
        if terminal == EditPhase::Commit {
            assert!(scrubber.port.acknowledge_write(
                &tree,
                key,
                WriteOutcome::Accepted {
                    canonical: UiValue::F64(14.0),
                    revision: 2,
                }
            ));
        }
    }

    let value = UiValue::F64(17.0);
    let key = scrubber
        .port
        .commit_once(
            &mut tree,
            &mut store,
            &scrubber.parts,
            origin,
            EditProposal::absolute(value.clone(), EditPhase::Commit, ChangeReason::StepKey),
        )
        .unwrap();
    check_phase(
        &mut tree,
        &mut store,
        &mut mount,
        key,
        EditPhase::Commit,
        EditMode::Absolute(value),
        17.0,
    );
}

#[test]
fn external_edit_requires_owned_parts_and_a_current_part_session() {
    let source = SOURCE.replace(
        "    timeline_scrubber",
        "    row &foreign(key: \"foreign\", focusable: true, w: 30px, h: 24px)\n    timeline_scrubber",
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let path = store.path("playback");
    assert!(store.set(path, UiValue::F64(10.0)));
    let mount = parse_blueprint(&source)
        .unwrap()
        .compile(TAGS)
        .unwrap()
        .mount(
            &mut tree,
            &mut store,
            "Timeline",
            MountOptions {
                track_changes: true,
                ..Default::default()
            },
        )
        .unwrap();
    let surface = mount.root();
    let root = find_by_key(&tree, &store, &mount, surface, "timeline").unwrap();
    let mut scrubber = TimelineScrubber::new(&mut tree, &store, &mount, root);
    mount.take_delta(&mut store);
    let handle = scrubber.parts.part(HANDLE).unwrap();
    let foreign = find_by_key(&tree, &store, &mount, surface, "foreign").unwrap();
    assert!(!scrubber.projector.project_part(
        &mut tree,
        &scrubber.parts,
        RULES,
        foreign,
        Some(HANDLE),
        Projection::default()
    ));
    let mut other_tree = UiTree::new();
    assert!(!scrubber.projector.configure_activation(
        &mut other_tree,
        &scrubber.parts,
        handle,
        FocusMode::All,
        ControlKeys::HORIZONTAL
    ));
    let origin = EditOrigin {
        target: handle,
        surface,
        seat: SeatId::PRIMARY,
        source: ChangeSource::Keyboard,
    };
    let proposal =
        EditProposal::absolute(UiValue::F64(20.0), EditPhase::Commit, ChangeReason::StepKey);
    assert!(
        scrubber
            .port
            .commit_once(
                &mut tree,
                &mut store,
                &scrubber.parts,
                EditOrigin {
                    target: foreign,
                    ..origin
                },
                proposal.clone()
            )
            .is_none()
    );
    let key = scrubber
        .port
        .commit_once(&mut tree, &mut store, &scrubber.parts, origin, proposal)
        .unwrap();
    assert!(tree.pointer_capture(PointerId::Mouse).is_none());
    let delta = MountDelta {
        sessions_reset: vec![handle],
        ..Default::default()
    };
    assert!(
        scrubber
            .parts
            .sync(&mut tree, &mount, &delta, &scrubber.projector)
    );
    assert!(
        scrubber
            .port
            .sync(&mut tree, &store, &mount, &scrubber.parts)
    );
    assert!(!scrubber.port.acknowledge_write(
        &tree,
        key,
        WriteOutcome::Accepted {
            canonical: UiValue::F64(20.0),
            revision: 2
        }
    ));
    assert!(matches!(
        tree.pending_actions(),
        [UiAction::SetPath {
            phase: EditPhase::Cancel,
            ..
        }]
    ));

    assert!(
        EditProposal::relative(
            UiValue::F64(20.0),
            f64::INFINITY,
            EditPhase::Commit,
            ChangeReason::Drag
        )
        .is_none()
    );
    let invalid = EditProposal::absolute(
        UiValue::from("invalid"),
        EditPhase::Commit,
        ChangeReason::StepKey,
    );
    assert!(
        scrubber
            .port
            .commit_once(&mut tree, &mut store, &scrubber.parts, origin, invalid)
            .is_none()
    );
    assert_eq!(scrubber.port.draft_phase(), None);

    let mut string_port = ControlledPort::new(
        root,
        ControlPortSpec::value(PortKind::String),
        UiValue::Null,
    );
    assert!(string_port.sync(&mut tree, &store, &mount, &scrubber.parts));
    tree.set_action_string_limit(root, Some(0));
    assert!(
        string_port
            .commit_once(
                &mut tree,
                &mut store,
                &scrubber.parts,
                origin,
                EditProposal::absolute(
                    UiValue::from("too long"),
                    EditPhase::Commit,
                    ChangeReason::Typing
                ),
            )
            .is_none()
    );
    assert_eq!(string_port.draft_phase(), None);
    assert!(tree.pending_actions().iter().all(|action| matches!(
        action,
        UiAction::SetPath {
            phase: EditPhase::Cancel,
            ..
        }
    )));
}

#[test]
fn nested_boundary_retires_previously_owned_descendant_parts() {
    let source = SOURCE.replace(
        "row &handle(w: 90px, h: 24px) as export part handle",
        r#"row &wrapper(key: "wrapper") { row &handle(key: "handle", w: 90px, h: 24px) as export part handle }"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    const OUTER_PARTS: &[PartSpec] = &[
        PartSpec::required(TRACK.0),
        PartSpec::required(PLAYHEAD.0),
        PartSpec::optional(HANDLE.0),
    ];
    let tags = [TAG.with_parts(OUTER_PARTS), TAGS[1]];
    let mut mount = parse_blueprint(&source)
        .unwrap()
        .compile(&tags)
        .unwrap()
        .mount(
            &mut tree,
            &mut store,
            "Timeline",
            MountOptions {
                track_changes: true,
                ..Default::default()
            },
        )
        .unwrap();
    mount.take_delta(&mut store);
    let root = find_by_key(&tree, &store, &mount, mount.root(), "timeline").unwrap();
    let mut outer = MountedParts::new(&tree, &mount, root, &tags[0]);
    let handle = outer.part(HANDLE).unwrap();
    let projector = ControlProjector::new(&mut tree);
    assert!(projector.configure_activation(
        &mut tree,
        &outer,
        handle,
        FocusMode::All,
        ControlKeys::HORIZONTAL
    ));
    assert!(projector.configure_focus_on_pointer(
        &mut tree,
        &outer,
        handle,
        FocusOnPointer::KeepPrior
    ));
    assert_eq!(tree.focus_on_pointer(handle), FocusOnPointer::KeepPrior);
    let rebound = source.replace("row &wrapper", "nested &wrapper");
    store
        .reload_mount_with(
            &mut tree,
            &mut mount,
            parse_blueprint(&rebound).unwrap(),
            &mut (),
        )
        .unwrap();
    let wrapper = find_by_key(&tree, &store, &mount, root, "wrapper").unwrap();
    assert_eq!(
        find_by_key(&tree, &store, &mount, wrapper, "handle"),
        Some(handle)
    );
    assert!(outer.sync(&mut tree, &mount, &mount.take_delta(&mut store), &projector));
    assert_eq!(outer.part(HANDLE), None);
    assert_eq!(tree.focus_mode(handle), FocusMode::None);
    assert_eq!(tree.focus_on_pointer(handle), FocusOnPointer::Default);
    assert!(!projector.configure_focus_on_pointer(
        &mut tree,
        &outer,
        handle,
        FocusOnPointer::KeepPrior
    ));
    let mut inner = MountedParts::new(&tree, &mount, wrapper, &tags[1]);
    assert_eq!(inner.part(HANDLE), Some(handle));
    assert!(projector.configure_activation(
        &mut tree,
        &inner,
        handle,
        FocusMode::Click,
        ControlKeys::HORIZONTAL,
    ));
    assert!(projector.project_part(
        &mut tree,
        &inner,
        RULES,
        handle,
        Some(HANDLE),
        Projection::default(),
    ));

    store
        .reload_mount_with(
            &mut tree,
            &mut mount,
            parse_blueprint(&source).unwrap(),
            &mut (),
        )
        .unwrap();
    let delta = mount.take_delta(&mut store);
    assert!(outer.sync(&mut tree, &mount, &delta, &projector));
    assert_eq!(outer.part(HANDLE), Some(handle));
    assert!(projector.configure_activation(
        &mut tree,
        &outer,
        handle,
        FocusMode::All,
        ControlKeys::HORIZONTAL,
    ));
    assert!(projector.configure_focus_on_pointer(
        &mut tree,
        &outer,
        handle,
        FocusOnPointer::KeepPrior,
    ));
    assert!(projector.project_part(
        &mut tree,
        &outer,
        RULES,
        handle,
        Some(HANDLE),
        Projection {
            scrubbing: true,
            ..Default::default()
        },
    ));
    assert!(inner.sync(&mut tree, &mount, &delta, &projector));
    assert!(!inner.owns(&tree, handle));
    assert_eq!(tree.focus_mode(handle), FocusMode::All);
    assert_eq!(tree.focus_on_pointer(handle), FocusOnPointer::KeepPrior);
    assert_eq!(tree.state_attr(handle, "data-scrubbing"), Some("true"));
    assert_eq!(
        tree.semantic_node(handle).unwrap().role,
        SemanticsRole::Slider
    );
}
