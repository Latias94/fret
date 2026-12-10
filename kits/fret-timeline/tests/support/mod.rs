use std::time::Duration;

use fret_base::CONTROL_TAGS;
use fret_canvas::BezierCurve;
use fret_core::{
    Modifiers, NodeId, SeatId,
    layout::ViewportMetrics,
    paint::{PaintCache, extract_draw_list_with_overlay},
};
use fret_data::{DataStore, parse_blueprint};
use fret_render::{DrawList, Rect};
use fret_test::FretTester;
use fret_timeline::{
    EventKey, FrameRate, RulerLabel, TIMELINE_TAGS, TimeRange, TimeSnapMode, TimelineController,
    TimelineMode, TimelineMount, TimelinePanes, TimelineRenderer, TimelineSelectId,
    TimelineSnapshot, TimelineTrack, TrackId,
};

pub const NARROW: u32 = 550;
pub const WIDE: u32 = 954;
pub const HEIGHT: u32 = 590;

pub struct SplitScene {
    pub tester: FretTester,
    pub timeline: TimelineController,
    pub projection: TimelineMount,
    pub renderer: TimelineRenderer,
}

impl SplitScene {
    pub fn new(width: u32) -> Self {
        let mut group = TimelineTrack::group(TrackId(0), "Camera rig");
        group.height = 26.0;
        let mut tracks = vec![group];
        let channels = [
            (
                "Dolly",
                [
                    [0.0, -0.25],
                    [0.9, 0.25],
                    [2.2, 0.92],
                    [3.5, 0.45],
                    [5.0, 0.56],
                ],
            ),
            (
                "Tilt",
                [
                    [0.0, 0.3],
                    [1.2, 0.76],
                    [2.5, -0.4],
                    [3.9, 0.12],
                    [5.0, -0.08],
                ],
            ),
            (
                "Focus",
                [
                    [0.0, -0.72],
                    [1.6, -0.46],
                    [2.8, 0.24],
                    [4.2, -0.19],
                    [5.0, -0.66],
                ],
            ),
        ];
        let mut selected = Vec::new();
        for (i, (label, points)) in channels.into_iter().enumerate() {
            let id = TrackId(i as u64 + 1);
            let mut curve = BezierCurve::new(-1.0..=8.0, -2.0..=2.0).unwrap();
            for (index, point) in points.into_iter().enumerate() {
                let key = curve.add_key(point).unwrap();
                if (i, index) == (0, 2) || (i, index) == (1, 1) {
                    selected.push(TimelineSelectId::Key(id, key.into()));
                }
            }
            let mut track = TimelineTrack::numeric(id, label, curve);
            track.parent = Some(TrackId(0));
            track.height = 28.0;
            tracks.push(track);
        }
        let mut cues = TimelineTrack::events(
            TrackId(4),
            "Cue markers",
            vec![
                EventKey {
                    id: 1,
                    time_secs: 0.5,
                    label: "Start".into(),
                },
                EventKey {
                    id: 2,
                    time_secs: 2.0,
                    label: "Pass".into(),
                },
                EventKey {
                    id: 3,
                    time_secs: 4.75,
                    label: "End".into(),
                },
            ],
        )
        .unwrap();
        cues.height = 30.0;
        tracks.push(cues);
        let mut timeline = TimelineController::new(TimelineSnapshot::new(tracks).unwrap());
        timeline.set_mode(TimelineMode::Split);
        timeline.set_frame_rate(FrameRate::Fps24);
        timeline.set_snap_mode(TimeSnapMode::WholeFrames);
        timeline.set_playhead(1.75);
        for key in selected {
            timeline.select(
                SeatId::PRIMARY,
                key,
                Modifiers {
                    ctrl: true,
                    ..Default::default()
                },
            );
        }
        let mut store = DataStore::new();
        let projection = TimelineMount::new(&mut store, "timeline", RulerLabel::Timecode);
        projection.publish(&timeline, &mut store, Rect::new(0.0, 0.0, 1.0, 1.0));
        let blueprint = parse_blueprint(include_str!("../fixtures/split_pane.fret")).unwrap();
        let tags: Vec<_> = CONTROL_TAGS.iter().chain(TIMELINE_TAGS).copied().collect();
        let tester = FretTester::mount_with_store(
            blueprint,
            "TimelineSplit",
            (width as f32, HEIGHT as f32),
            &tags,
            store,
        )
        .unwrap();
        Self {
            tester,
            timeline,
            projection,
            renderer: TimelineRenderer::default(),
        }
    }

    pub fn settle(&mut self, width: u32) -> [Rect; 2] {
        self.tester
            .set_viewport(ViewportMetrics::new([width as f32, HEIGHT as f32]));
        // Resizing settles container metrics within the first frame; the next frame is idle.
        assert!(
            self.tester
                .pump(Duration::ZERO)
                .unwrap()
                .stats
                .layout_passes
                <= 2
        );
        assert_eq!(
            self.tester
                .pump(Duration::ZERO)
                .unwrap()
                .stats
                .layout_passes,
            0,
            "idle SplitPane frame must not relayout after resizing"
        );
        let [dope, curve] = self.bounds();
        assert!(
            self.timeline
                .set_track_viewport_height(f64::from(dope.height))
        );
        let range = TimeRange::new(-0.15, 5.15).unwrap();
        assert!(self.timeline.time_axis_mut().fit(
            range,
            f64::from(dope.x)..(f64::from(dope.x) + f64::from(dope.width))
        ));
        self.timeline
            .value_axis_mut()
            .fit_values(curve, -0.85, 1.0, 18.0);
        self.tester
            .with_mount(|tree, store, base, mounted| {
                self.projection
                    .flush(&self.timeline, dope, base, tree, store, mounted)
                    .unwrap();
            })
            .unwrap();
        assert!(
            self.tester
                .pump(Duration::ZERO)
                .unwrap()
                .stats
                .layout_passes
                <= 1
        );
        let idle = self.tester.pump(Duration::ZERO).unwrap();
        assert_eq!(
            idle.stats.layout_passes, 0,
            "idle SplitPane frame must not relayout after publishing"
        );
        assert_eq!(idle.stats.spawned, 0);
        assert!(!idle.repainted);
        assert_eq!(self.bounds(), [dope, curve]);
        [dope, curve]
    }

    pub fn node(&self, handle: &str) -> NodeId {
        self.tester
            .mounted()
            .unwrap()
            .named_node(handle)
            .unwrap_or_else(|| panic!("missing handle &{handle}"))
    }

    pub fn bounds(&self) -> [Rect; 2] {
        ["dope_sheet", "curve_editor"].map(|name| self.tester.tree.bounds(self.node(name)).unwrap())
    }

    pub fn extract(&mut self) -> DrawList {
        let root = self.tester.root();
        let panes = TimelinePanes::bind(
            &self.tester.tree,
            self.tester.mounted().unwrap(),
            Some(self.node("dope_sheet")),
            Some(self.node("curve_editor")),
        );
        let mut overlay = self.renderer.overlay(&self.timeline, panes);
        // Keep the test harness's injected fonts while lending the tree to the extractor.
        let tree = std::mem::take(&mut self.tester.tree);
        let mut list = DrawList::new();
        extract_draw_list_with_overlay(
            &tree,
            root,
            self.tester.text_cache(),
            &mut PaintCache::default(),
            1.0,
            &mut list,
            &mut overlay,
        );
        self.tester.tree = tree;
        list
    }
}
