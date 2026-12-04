use fret_core::input::{ChangeSource, SeatId};

use super::*;
use crate::expr::{NativeEnumCase, NativeValueType};
use crate::{ValueKind, native::parse_native_blueprint};

const LIMITS: Limits = Limits {
    edge_slots: 20,
    tracks: 10,
    markers: 16,
};
fn origin() -> Origin {
    Origin {
        node: NodeId::default(),
        source: ChangeSource::Gamepad,
        seat: SeatId(3),
    }
}

fn domain() -> NativeMatchDomain {
    NativeMatchDomain::Enum {
        name: "Mode".into(),
        nullable: false,
        cases: ["A", "B", "C", "D"]
            .into_iter()
            .map(|name| NativeEnumCase {
                name: name.into(),
                payload: None,
            })
            .collect(),
    }
}

fn linked(
    edges: &str,
    frames: &str,
    domain: &NativeMatchDomain,
    limits: Limits,
) -> Checked<Program> {
    let source =
        format!("@fret(1)\n{frames}\ntemplate App {{ choreography flow(mode) {{\n{edges}\n}} }}");
    let parse = fret_syntax::parse(&source);
    assert!(parse.diagnostics().is_empty(), "{:?}", parse.diagnostics());
    let node = parse
        .root()
        .descendants()
        .find(|node| node.kind() == fret_syntax::SyntaxKind::Choreo)
        .unwrap();
    let declaration = syntax::lower(&node, 0, |node, name| {
        let literal = crate::expr::native_leaf_literal(node).unwrap();
        Ok(Entry {
            name: name.map(Into::into),
            span: SourceSpan::default(),
            annotation: None,
            value: literal.map_or_else(|| PropExpr::NativeExpression(node.text().into()), Literal),
        })
    })?;
    assert_eq!(declaration.name()?, "flow");
    assert!(matches!(
        declaration.prop("observe").unwrap().value,
        PropExpr::NativeExpression(_)
    ));
    let source = parse_native_blueprint(&format!("@fret(1)\n{frames}"))?;
    let frames = keyframes(&source, None)?;
    Program::link(
        &declaration,
        domain,
        &source,
        &frames,
        None,
        limits,
        |handle| match handle {
            "live" | "alias" => Some("presence/panel/live".into()),
            "outgoing" => Some("presence/old/outgoing".into()),
            "absent" => Some("presence/optional/absent".into()),
            _ => None,
        },
    )
}

fn ms(time: u64) -> Duration {
    Duration::from_millis(time)
}
fn pose(value: f32) -> Pose {
    Pose::new([value, 0.0, 0.0, 0.0]).unwrap()
}

#[derive(Default)]
struct Visuals {
    outgoing: Option<Generation>,
    fail: bool,
}

impl Candidate for Visuals {
    fn generation(&mut self, site: &str, phase: Phase) -> Option<Generation> {
        match (site, phase) {
            ("presence/panel/live", Phase::Enter) => Some(Generation(1)),
            ("presence/panel/live", Phase::Exit) | ("presence/old/outgoing", Phase::Exit) => {
                self.outgoing
            }
            _ => None,
        }
    }

    fn channel(&mut self, _: Generation, _: Phase, _: MotionProperty) -> Checked<Channel> {
        if self.fail {
            return Err(invalid(SourceSpan::default(), "candidate failed").into());
        }
        Ok(Channel {
            current: pose(0.0),
            resting: pose(1.0),
        })
    }

    fn theme_value(&mut self, _: Generation, _: Phase, _: &Entry) -> Checked<UiValue> {
        Ok(F64(0.25))
    }

    fn encode(&mut self, _: MotionProperty, value: &UiValue, _: SourceSpan) -> Checked<Pose> {
        let F64(value) = value else {
            panic!("expected scalar test value")
        };
        Ok(pose(*value as f32))
    }
}

#[derive(Default)]
struct Observed {
    paint: Vec<(u64, Phase, Generation, f32)>,
    markers: Vec<(u64, MarkerId, Origin, Option<Generation>, SmolStr)>,
    released: Vec<(u64, Phase, Generation)>,
    settled: Vec<u64>,
    exits: Vec<(u64, Generation)>,
}

impl Observed {
    fn receive(&mut self, event: Event<'_>) -> bool {
        match event {
            Event::Paint {
                epoch,
                phase,
                generation,
                pose,
                ..
            } => self.paint.push((epoch, phase, generation, pose.lanes()[0])),
            Event::Marker {
                epoch,
                id,
                origin,
                target,
                event,
            } => {
                let name = match event {
                    AuthoredMarkerEvent::Cue(cue) => cue.cue.0.clone(),
                    AuthoredMarkerEvent::Emit(name) => SmolStr::new(name),
                };
                self.markers.push((epoch, id, origin, target, name));
            }
            Event::Release {
                epoch,
                phase,
                generation,
                ..
            } => self.released.push((epoch, phase, generation)),
            Event::ReleaseExit { epoch, generation } => self.exits.push((epoch, generation)),
            Event::Settled { epoch } => self.settled.push(epoch),
        }
        true
    }

    fn names(&self) -> Vec<&str> {
        self.markers
            .iter()
            .map(|(_, _, _, _, name)| name.as_str())
            .collect()
    }
}

fn commit(
    runtime: &mut Runtime,
    program: &Program,
    candidate: &mut Visuals,
    observed: &mut Observed,
    (state, time, cap, reduced): (&str, u64, u64, bool),
) {
    let plan = runtime
        .prepare(program, &state.into(), ms(cap), candidate)
        .unwrap();
    assert!(runtime.commit(plan, ms(time), origin(), reduced, |event| {
        observed.receive(event)
    }));
}

#[test]
fn exact_edges_preempt_wildcards_and_ids_dedup_within_an_epoch() {
    let program = linked(
        r#"
        from * -> B { cue("audio/wild") at 0ms }
        from Mode::A -> Mode::B {
            cue("audio/late") at 20ms
            cue("audio/first", param: 0.75, haptic: "light") at 0ms
            cue("audio/tie") at 0ms
        }
    "#,
        "",
        &domain(),
        LIMITS,
    )
    .unwrap();
    let (mut runtime, mut candidate, mut observed) =
        (Runtime::default(), Visuals::default(), Observed::default());
    commit(
        &mut runtime,
        &program,
        &mut candidate,
        &mut observed,
        ("A", 100, 100, false),
    );
    assert!(observed.markers.is_empty());
    commit(
        &mut runtime,
        &program,
        &mut candidate,
        &mut observed,
        ("B", 110, 100, false),
    );
    commit(
        &mut runtime,
        &program,
        &mut candidate,
        &mut observed,
        ("B", 112, 100, false),
    );
    assert_eq!(observed.names(), ["audio/first", "audio/tie"]);
    assert!(!runtime.advance(ms(150), false, |event| observed.receive(event)));
    assert!(!runtime.advance(ms(150), false, |event| observed.receive(event)));
    commit(
        &mut runtime,
        &program,
        &mut candidate,
        &mut observed,
        ("C", 150, 100, false),
    );
    commit(
        &mut runtime,
        &program,
        &mut candidate,
        &mut observed,
        ("B", 150, 100, false),
    );
    commit(
        &mut runtime,
        &program,
        &mut candidate,
        &mut observed,
        ("A", 150, 100, false),
    );
    commit(
        &mut runtime,
        &program,
        &mut candidate,
        &mut observed,
        ("B", 150, 100, false),
    );
    assert_eq!(
        observed.names(),
        [
            "audio/first",
            "audio/tie",
            "audio/late",
            "audio/wild",
            "audio/first",
            "audio/tie"
        ]
    );
    assert_eq!(observed.markers[0].1, observed.markers[4].1);
    assert_ne!(observed.markers[0].0, observed.markers[4].0);
    assert!(
        observed
            .markers
            .iter()
            .all(|(_, _, origin, target, _)| (*origin, *target) == (self::origin(), None))
    );
}

#[test]
fn wait_exit_uses_only_admitted_retiring_generations_and_caps_the_barrier() {
    let program = linked(
        r#"
        from A -> B {
            handoff: wait-exit
            &absent { transition opacity duration: 1000ms curve: "linear" phase: exit }
            &outgoing { transition opacity duration: 100ms curve: "linear" phase: exit at 10ms }
            &live { play "fade" duration: 100ms curve: "linear" at 20ms }
            cue("audio/edge") at 0ms
        }
    "#,
        "keyframes fade { from { opacity: $(alpha) }; to { opacity: 1 } }",
        &domain(),
        LIMITS,
    )
    .unwrap();
    let (mut runtime, mut candidate, mut observed) = (
        Runtime::default(),
        Visuals {
            outgoing: Some(Generation(2)),
            fail: false,
        },
        Observed::default(),
    );
    commit(
        &mut runtime,
        &program,
        &mut candidate,
        &mut observed,
        ("A", 0, 60, false),
    );
    commit(
        &mut runtime,
        &program,
        &mut candidate,
        &mut observed,
        ("B", 100, 60, false),
    );
    assert_eq!(
        observed.paint,
        [
            (1, Phase::Exit, Generation(2), 0.0),
            (1, Phase::Enter, Generation(1), 0.25)
        ]
    );
    assert!(runtime.advance(ms(159), false, |event| observed.receive(event)));
    assert!(observed.markers.is_empty());
    assert!(runtime.advance(ms(160), false, |event| observed.receive(event)));
    assert_eq!(observed.names(), ["audio/edge"]);
    assert_eq!(observed.released, [(1, Phase::Exit, Generation(2))]);
    assert_eq!(observed.exits, [(1, Generation(2))]);
    assert!(runtime.advance(ms(179), false, |event| observed.receive(event)));
    assert_eq!(observed.paint.last().unwrap().3, 0.25);
    assert!(runtime.advance(ms(230), false, |event| observed.receive(event)));
    assert_eq!(observed.paint.last().unwrap().3, 0.625);
}

#[test]
fn empty_barrier_and_overlap_keep_distinct_clocks() {
    let program = linked(
        r#"
        from A -> B {
            handoff: wait-exit
            &absent { transition opacity duration: 1000ms curve: "linear" phase: exit }
            cue("audio/empty") at 0ms
        }
        from B -> C {
            handoff: overlap(75ms)
            &outgoing { transition opacity duration: 20ms curve: "linear" phase: exit }
            &live { transition opacity duration: 100ms curve: "linear" }
            cue("audio/overlap") at 0ms
        }
    "#,
        "",
        &domain(),
        LIMITS,
    )
    .unwrap();
    let (mut runtime, mut candidate, mut observed) = (
        Runtime::default(),
        Visuals {
            outgoing: Some(Generation(2)),
            fail: false,
        },
        Observed::default(),
    );
    commit(
        &mut runtime,
        &program,
        &mut candidate,
        &mut observed,
        ("A", 0, 60, false),
    );
    commit(
        &mut runtime,
        &program,
        &mut candidate,
        &mut observed,
        ("B", 0, 60, false),
    );
    assert_eq!(observed.names(), ["audio/empty"]);
    commit(
        &mut runtime,
        &program,
        &mut candidate,
        &mut observed,
        ("C", 100, 60, false),
    );
    assert_eq!(observed.names(), ["audio/empty", "audio/overlap"]);
    assert!(runtime.advance(ms(150), false, |event| observed.receive(event)));
    assert!(observed.released.is_empty());
    assert_eq!(
        &observed.paint[2..],
        &[
            (2, Phase::Exit, Generation(2), 1.0),
            (2, Phase::Enter, Generation(1), 0.5)
        ]
    );
    assert!(runtime.advance(ms(160), false, |event| observed.receive(event)));
    assert_eq!(observed.released, [(2, Phase::Exit, Generation(2))]);
}

#[test]
fn failed_candidates_and_interruption_preserve_the_sampled_clock_pose() {
    let program = linked(
        r#"
        from A -> B {
            &live { transition opacity duration: 100ms curve: "linear" }
            cue("audio/cancelled") at 90ms
        }
        from B -> C {
            &live { transition opacity duration: 100ms curve: "linear" }
            cue("audio/replacement") at 0ms
        }
    "#,
        "",
        &domain(),
        LIMITS,
    )
    .unwrap();
    let (mut runtime, mut candidate, mut observed) =
        (Runtime::default(), Visuals::default(), Observed::default());
    commit(
        &mut runtime,
        &program,
        &mut candidate,
        &mut observed,
        ("A", 0, 100, false),
    );
    commit(
        &mut runtime,
        &program,
        &mut candidate,
        &mut observed,
        ("B", 100, 100, false),
    );
    candidate.fail = true;
    assert!(
        runtime
            .prepare(&program, &"C".into(), ms(100), &mut candidate)
            .is_err()
    );
    assert!(runtime.advance(ms(125), false, |event| observed.receive(event)));
    assert_eq!(observed.paint.last().unwrap().3, 0.25);
    candidate.fail = false;
    commit(
        &mut runtime,
        &program,
        &mut candidate,
        &mut observed,
        ("C", 150, 100, false),
    );
    assert_eq!(observed.paint.last().unwrap().3, 0.5);
    assert!(runtime.advance(ms(120), false, |event| observed.receive(event)));
    assert_eq!(observed.paint.last().unwrap().3, 0.5);
    assert!(runtime.advance(ms(200), false, |event| observed.receive(event)));
    assert_eq!(observed.paint.last().unwrap().3, 0.75);
    assert_eq!(observed.names(), ["audio/replacement"]);
    assert_eq!(observed.released, [(1, Phase::Enter, Generation(1))]);
    assert!(observed.settled.is_empty());
    commit(
        &mut runtime,
        &program,
        &mut candidate,
        &mut observed,
        ("D", 200, 100, false),
    );
    assert_eq!(observed.settled, [3]);
    assert!(!runtime.advance(ms(250), false, |event| observed.receive(event)));
}

#[test]
fn reduced_motion_releases_leases_and_skips_decorative_markers() {
    let frames = r#"
        action finished() = "finished"
        action intermediate() = "intermediate"
        keyframes fade {
            from { opacity: 0; @cue(marker, "audio/decorative") }
            50% { emit intermediate() }
            to { opacity: 1; emit finished() }
        }
    "#;
    let program = linked(
        r#"
        from A -> B {
            handoff: wait-exit
            &outgoing { transition opacity duration: 500ms curve: "linear" phase: exit }
            &live { play "fade" duration: 100ms curve: "linear" }
            cue("audio/edge") at 0ms
        }
    "#,
        frames,
        &domain(),
        LIMITS,
    )
    .unwrap();
    let (mut runtime, mut candidate, mut observed) = (
        Runtime::default(),
        Visuals {
            outgoing: Some(Generation(2)),
            fail: false,
        },
        Observed::default(),
    );
    commit(
        &mut runtime,
        &program,
        &mut candidate,
        &mut observed,
        ("A", 0, 1000, false),
    );
    commit(
        &mut runtime,
        &program,
        &mut candidate,
        &mut observed,
        ("B", 10, 1000, false),
    );
    assert!(!runtime.advance(ms(20), true, |event| observed.receive(event)));
    assert_eq!(observed.names(), ["finished"]);
    assert_eq!(observed.markers[0].3, Some(Generation(1)));
    assert_eq!(
        observed.released,
        [
            (1, Phase::Exit, Generation(2)),
            (1, Phase::Enter, Generation(1))
        ]
    );
    assert_eq!(observed.settled, [1]);
}

#[test]
fn invalid_domains_edges_and_writers_are_rejected_before_playback() {
    let mut payload = domain();
    let NativeMatchDomain::Enum { cases, .. } = &mut payload else {
        unreachable!()
    };
    cases[0].payload = Some(NativeValueType::new(ValueKind::I64, false));
    assert!(linked("", "", &payload, LIMITS).is_err());
    assert!(
        linked(
            "",
            "",
            &domain(),
            Limits {
                edge_slots: 19,
                ..LIMITS
            }
        )
        .is_err()
    );
    for invalid in [
        "from A -> Missing {}",
        "from Different::A -> B {}",
        "from A -> B {}\nfrom A -> B {}",
        "from * -> B {}\nfrom * -> B {}",
        r#"from A -> B { &recurring { transition opacity duration: 1ms curve: "linear" } }"#,
        r#"from A -> B { &live { transition opacity duration: 1ms curve: "invented" } }"#,
        r#"from A -> B { &live { transition opacity duration: dynamic curve: "linear" } }"#,
        r#"from A -> B { &live { transition opacity duration: 1ms curve: "linear" }; &alias { transition opacity duration: 1ms curve: "linear" } }"#,
        r#"from A -> B { &live { transition bg duration: 1ms curve: "linear"; transition background duration: 1ms curve: "linear" } }"#,
        r#"from A -> B { &live { transition shadow-offset duration: 1ms curve: "linear"; transition shadow-offset-y duration: 1ms curve: "linear" } }"#,
    ] {
        assert!(linked(invalid, "", &domain(), LIMITS).is_err(), "{invalid}");
    }
}

#[test]
fn compiler_sites_admit_forward_handles_only_in_proved_singleton_scopes() {
    let source = parse_native_blueprint(
        r#"@fret(1)
    template App {
        box &always
        if (show) @key("panel") {
            box {
                box &optional
            }
        }
        if (other) {
            box &unproved
        }
        for item in (rows) key(item.id) {
            box &recurring
        }
        box &duplicate
        box &duplicate
    }"#,
    )
    .unwrap();
    let body = &source.declarations("template").next().unwrap().children;
    let targets = Targets::index(body, |node| match node.tag.as_str() {
        "if" => node.key().map(Into::into),
        _ => node.text("@handle").map(Into::into),
    });
    assert_eq!(targets.get("always").as_deref(), Some("always"));
    assert_eq!(targets.get("optional").as_deref(), Some("optional"));
    for unavailable in ["unproved", "recurring", "duplicate", "foreign"] {
        assert_eq!(targets.get(unavailable), None);
    }
}

#[test]
fn zero_time_play_snaps_and_orders_collapsed_markers_by_source() {
    let frames = r#"
        keyframes fade {
            to { opacity: 1; @cue(marker, "audio/authored-first") }
            from { opacity: 0; @cue(marker, "audio/authored-second") }
        }
    "#;
    let program = linked(
        r#"
        from A -> B {
            &live { play "fade" duration: (1ms - 1ms) curve: "ease-out" at 5ms }
            cue("audio/edge") at 5ms
        }
    "#,
        frames,
        &domain(),
        LIMITS,
    )
    .unwrap();
    let (mut runtime, mut candidate, mut observed) =
        (Runtime::default(), Visuals::default(), Observed::default());
    commit(
        &mut runtime,
        &program,
        &mut candidate,
        &mut observed,
        ("A", 0, 100, false),
    );
    commit(
        &mut runtime,
        &program,
        &mut candidate,
        &mut observed,
        ("B", 10, 100, false),
    );
    assert_eq!(observed.paint.last().unwrap().3, 0.0);
    assert!(!runtime.advance(ms(15), false, |event| observed.receive(event)));
    assert_eq!(observed.paint.last().unwrap().3, 1.0);
    assert_eq!(
        observed.names(),
        [
            "audio/authored-first",
            "audio/authored-second",
            "audio/edge"
        ]
    );
    assert_eq!(observed.markers[0].3, Some(Generation(1)));
    assert_eq!(observed.markers[2].3, None);
}

#[test]
fn infinite_style_animation_cannot_join_the_wait_exit_barrier() {
    let program = linked(
        r#"
        from A -> B { handoff: wait-exit; cue("audio/start") at 0ms }
    "#,
        "",
        &domain(),
        LIMITS,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let node = tree.spawn(fret_core::NodeKind::Box, Default::default());
    tree.set_animation(
        node,
        Some(Animation {
            duration: 0.1,
            delay: 0.0,
            curve: Linear,
            fill: AnimationFill::Both,
            iterations: AnimationIterations::Infinite,
            direction: AnimationDirection::Normal,
            essential: false,
            tracks: vec![
                KeyframeTrack::new(Opacity, vec![(0.0, F64(0.0)), (1.0, F64(1.0))]).unwrap(),
            ],
            markers: vec![],
        }),
    );
    let (mut runtime, mut candidate, mut observed) =
        (Runtime::default(), Visuals::default(), Observed::default());
    commit(
        &mut runtime,
        &program,
        &mut candidate,
        &mut observed,
        ("A", 0, 100, false),
    );
    assert!(tree.tick_animations_for_frame(1, 0.05));
    commit(
        &mut runtime,
        &program,
        &mut candidate,
        &mut observed,
        ("B", 50, 100, false),
    );
    assert_eq!(observed.names(), ["audio/start"]);
    assert_eq!(observed.settled, [1]);
    assert!(tree.animation_running(node));
}
