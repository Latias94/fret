//! White-box probes for the encapsulated Taffy 0.16 solver. Uses the same low-level traits as Fret.

use std::{cell::RefCell, num::NonZeroU32};

use fret_core::{
    Direction,
    layout::{GridMax, GridMin, Length, TrackSize},
    omega::{
        AUTO_TRACK_SLICE, AspectRatioSizing, CALC_POOL_INDEX_MASK, CLAMPED_FIT_TRACK_SLICE,
        ContainerTopology, FR1_TRACK_SLICE, LayoutAxis, MINMAX_ZERO_FR1_TRACK_SLICE,
        OmegaNodeFlags, SplitCachePool, SplitScopeConfig, SplitScopeFrame, decode_calc_handle,
        derive_aspect_ratio_known_dimensions, encode_calc_handle, finalize_child_placement,
    },
};
use taffy::{
    AvailableSpace, Cache, CacheTree, ClearState, DetailedGridInfo, Layout, LayoutFlexboxContainer,
    LayoutGridContainer, LayoutInput, LayoutOutput, LayoutPartialTree, NodeId, RunMode,
    TraversePartialTree, compute_cached_layout, compute_flexbox_layout, compute_grid_layout,
    compute_leaf_layout,
    geometry::{Line, Rect, Size},
    style::{
        AlignContent, AlignItems, CalcHandle, CompactLength, Dimension,
        Direction as TaffyDirection, Display, GridTemplateComponent, LengthPercentageAuto,
        MaxTrackSizingFunction, MinTrackSizingFunction, Position, Style, TrackSizingFunction,
    },
    style_helpers::{length, line},
    util::MaybeMath,
};

const ROOT: NodeId = NodeId::new(0);
const CHILD: NodeId = NodeId::new(1);
const GRANDCHILD: NodeId = NodeId::new(2);
const WIDTH_CALC: u32 = encode_calc_handle(7, false);

#[derive(Debug, Clone, Copy, PartialEq)]
enum Call {
    ReadWidth,
    Layout(NodeId, LayoutInput),
    Measure(NodeId, Size<AvailableSpace>),
}

struct SplitProbe {
    stamps: SplitCachePool,
    slot: Option<NonZeroU32>,
    flags: OmegaNodeFlags,
}

struct ProbeTree {
    styles: [Style; 3],
    layouts: [Layout; 3],
    caches: [Cache; 3],
    nested: bool,
    intrinsic_width: f32,
    split: Option<SplitProbe>,
    calls: RefCell<Vec<Call>>,
    columns: Vec<Line<f32>>,
}

impl ProbeTree {
    fn new(root: Style, child: Style) -> Self {
        Self {
            styles: [root, child, Style::DEFAULT],
            layouts: [Layout::new(); 3],
            caches: std::array::from_fn(|_| Cache::new()),
            nested: false,
            intrinsic_width: 37.0,
            split: None,
            calls: RefCell::default(),
            columns: Vec::new(),
        }
    }

    fn layout(&mut self, inputs: LayoutInput) -> LayoutOutput {
        self.calls.get_mut().clear();
        self.compute_child_layout(ROOT, inputs)
    }

    fn leaf_or_container(&mut self, node: NodeId, input: LayoutInput) -> LayoutOutput {
        let style = &self.styles[usize::from(node)];
        if self.child_count(node) == 0 {
            return compute_leaf_layout(
                input,
                style,
                |handle, basis| self.resolve_calc_value(handle, basis),
                |_, space| {
                    self.calls.borrow_mut().push(Call::Measure(node, space));
                    Size {
                        width: self.intrinsic_width,
                        height: 12.0,
                    }
                },
            );
        }
        match style.display {
            Display::Flex => compute_flexbox_layout(self, node, input),
            Display::Grid => compute_grid_layout(self, node, input),
            _ => unreachable!("the fixture only lays out flex and grid containers"),
        }
    }

    fn children(&self, node: NodeId) -> &'static [NodeId] {
        match node {
            ROOT => &[CHILD],
            CHILD if self.nested => &[GRANDCHILD],
            _ => &[],
        }
    }
}

impl TraversePartialTree for ProbeTree {
    type ChildIter<'a> = std::iter::Copied<std::slice::Iter<'a, NodeId>>;

    fn child_ids(&self, node: NodeId) -> Self::ChildIter<'_> {
        self.children(node).iter().copied()
    }

    fn child_count(&self, node: NodeId) -> usize {
        self.children(node).len()
    }

    fn get_child_id(&self, node: NodeId, index: usize) -> NodeId {
        self.children(node)[index]
    }
}

impl LayoutPartialTree for ProbeTree {
    type CustomIdent = String;
    type CoreContainerStyle<'a> = &'a Style;

    fn get_core_container_style(&self, node: NodeId) -> &Style {
        &self.styles[usize::from(node)]
    }

    fn resolve_calc_value(&self, handle: CalcHandle, _: f32) -> f32 {
        assert_eq!(handle.to_bits(), u64::from(WIDTH_CALC));
        self.calls.borrow_mut().push(Call::ReadWidth);
        37.0
    }

    fn set_unrounded_layout(&mut self, node: NodeId, layout: &Layout) {
        self.layouts[usize::from(node)] = *layout;
    }

    fn compute_child_layout(&mut self, node: NodeId, input: LayoutInput) -> LayoutOutput {
        self.calls.get_mut().push(Call::Layout(node, input));
        if node == ROOT
            && let Some(split) = &mut self.split
        {
            let width = input
                .known_dimensions
                .width
                .expect("split width is definite");
            let frame = SplitScopeFrame::enter(
                width,
                SplitScopeConfig {
                    ratio: 0.5,
                    min_split: 0.0,
                    max_split: f32::INFINITY,
                    min_field: 0.0,
                    leaf_min: 0.0,
                },
            );
            split
                .stamps
                .sync_scope_root(split.flags, split.slot, frame, || {
                    self.caches[usize::from(ROOT)].clear();
                });
            return compute_cached_layout(self, node, input, |tree, node, input| {
                tree.styles[usize::from(CHILD)].size.width = length(frame.resolve_lead_width(40.0));
                tree.leaf_or_container(node, input)
            });
        }
        self.leaf_or_container(node, input)
    }
}

impl LayoutFlexboxContainer for ProbeTree {
    type FlexboxContainerStyle<'a> = &'a Style;
    type FlexboxItemStyle<'a> = &'a Style;

    fn get_flexbox_container_style(&self, node: NodeId) -> &Style {
        self.get_core_container_style(node)
    }

    fn get_flexbox_child_style(&self, node: NodeId) -> &Style {
        self.get_core_container_style(node)
    }
}

impl LayoutGridContainer for ProbeTree {
    type GridContainerStyle<'a> = &'a Style;
    type GridItemStyle<'a> = &'a Style;

    fn get_grid_container_style(&self, node: NodeId) -> &Style {
        self.get_core_container_style(node)
    }

    fn get_grid_child_style(&self, node: NodeId) -> &Style {
        self.get_core_container_style(node)
    }

    fn set_detailed_grid_info(&mut self, node: NodeId, info: DetailedGridInfo) {
        assert_eq!(node, ROOT);
        self.columns = info.columns.positions;
    }
}

impl CacheTree for ProbeTree {
    fn cache_get(&self, node: NodeId, input: &LayoutInput) -> Option<LayoutOutput> {
        self.caches[usize::from(node)].get(input)
    }

    fn cache_store(&mut self, node: NodeId, input: &LayoutInput, output: LayoutOutput) {
        self.caches[usize::from(node)].store(input, output);
    }

    fn cache_clear(&mut self, node: NodeId) {
        self.caches[usize::from(node)].clear();
    }
}

fn layout_input(width: f32, height: f32) -> LayoutInput {
    let size = Size { width, height };
    LayoutInput {
        run_mode: RunMode::PerformLayout,
        known_dimensions: size.map(Some),
        parent_size: size.map(Some),
        available_space: size.map(AvailableSpace::Definite),
        ..LayoutInput::HIDDEN
    }
}

fn measure_input(width: f32) -> LayoutInput {
    LayoutInput {
        run_mode: RunMode::ComputeSize,
        ..layout_input(width, 40.0)
    }
}

fn grid_tracks(tracks: &[TrackSize]) -> Vec<GridTemplateComponent<String>> {
    tracks
        .iter()
        .map(|track| {
            let min = match track.min {
                GridMin::Length(Length::Auto) => MinTrackSizingFunction::auto(),
                GridMin::Length(Length::Px(px)) => MinTrackSizingFunction::length(px),
                _ => unreachable!("single-cell tracks use automatic or fixed minima"),
            };
            let max = match track.max {
                GridMax::Length(Length::Auto) => MaxTrackSizingFunction::auto(),
                GridMax::Fraction(fr) => MaxTrackSizingFunction::fr(fr),
                _ => unreachable!("single-cell tracks use automatic or fractional maxima"),
            };
            GridTemplateComponent::Single(TrackSizingFunction { min, max })
        })
        .collect()
}

#[test]
fn probe_1_calc_handle_round_trip() {
    for (index, dynamic, expected) in [
        (0, false, 8_u64),
        (0, true, 16),
        (1, false, 24),
        (CALC_POOL_INDEX_MASK, false, 0x7fff_fff8),
        (CALC_POOL_INDEX_MASK, true, 0x8000_0000),
    ] {
        let bits = encode_calc_handle(index, dynamic);
        assert_eq!(u64::from(bits), expected);
        assert_ne!(bits, 0);
        assert_eq!(bits & 7, 0);
        assert_eq!(usize::try_from(expected), Ok(bits as usize));

        let handle = CalcHandle::from_bits(u64::from(bits));
        let length = CompactLength::calc(handle);
        assert!(length.is_plain_calc());
        assert_eq!(length.calc_value(), handle);
        let restored = u32::try_from(length.calc_value().to_bits()).unwrap();
        assert_eq!(
            decode_calc_handle(restored),
            Some((dynamic, index as usize))
        );
    }
    for invalid in [0, 7, 9, 0x8000_0008, u32::MAX] {
        assert_eq!(decode_calc_handle(invalid), None);
    }
}

#[test]
fn probe_2_child_and_leaf_receive_different_box_constraints() {
    for display in [Display::Flex, Display::Grid] {
        let root = Style {
            display,
            grid_template_columns: grid_tracks(MINMAX_ZERO_FR1_TRACK_SLICE),
            ..Style::DEFAULT
        };
        let child = Style {
            margin: Rect {
                left: length(7.0),
                right: length(13.0),
                ..Rect::zero()
            },
            border: Rect {
                left: length(1.0),
                right: length(3.0),
                ..Rect::zero()
            },
            padding: Rect {
                left: length(6.0),
                right: length(10.0),
                ..Rect::zero()
            },
            flex_basis: length(0.0),
            flex_grow: 1.0,
            ..Style::DEFAULT
        };
        let mut tree = ProbeTree::new(root, child);
        tree.layout(layout_input(200.0, 100.0));
        let calls = tree.calls.into_inner();
        let final_layout = calls.iter().position(|call| {
            matches!(call, Call::Layout(CHILD, input) if input.run_mode == RunMode::PerformLayout)
        }).unwrap();
        let Call::Layout(_, border_box) = calls[final_layout] else {
            unreachable!()
        };
        assert_eq!(
            border_box.available_space.width,
            AvailableSpace::Definite(180.0),
            "{display:?}"
        );
        let Call::Measure(CHILD, content_box) = calls[final_layout + 1] else {
            panic!("expected the final leaf measurement after {border_box:?}");
        };
        assert_eq!(
            content_box.width,
            AvailableSpace::Definite(160.0),
            "{display:?}"
        );
    }
    assert_eq!(
        AvailableSpace::MaxContent.maybe_clamp(None, Some(100.0)),
        AvailableSpace::MaxContent
    );
    assert_eq!(
        AvailableSpace::Definite(120.0).maybe_clamp(None, Some(100.0)),
        AvailableSpace::Definite(100.0)
    );
}

#[test]
fn probe_3_nine_slots_and_split_scope_cache_fallback() {
    let mut cache = Cache::new();
    assert!(matches!(cache.clear(), ClearState::AlreadyEmpty));
    for probe in 0..9 {
        let width = 80.0 + probe as f32 * 10.0;
        cache.store(
            &measure_input(width),
            LayoutOutput::from_outer_size(Size {
                width,
                height: 40.0,
            }),
        );
    }
    for probe in 0..9 {
        let width = 80.0 + probe as f32 * 10.0;
        assert_eq!(cache.get(&measure_input(width)).unwrap().size.width, width);
    }
    let final_input = layout_input(80.0, 40.0);
    cache.store(
        &final_input,
        LayoutOutput::from_outer_size(Size {
            width: 80.0,
            height: 40.0,
        }),
    );
    assert!(cache.get(&final_input).is_some());
    cache.store(
        &measure_input(170.0),
        LayoutOutput::from_outer_size(Size {
            width: 170.0,
            height: 40.0,
        }),
    );
    assert!(cache.get(&measure_input(80.0)).is_none());
    assert!(cache.get(&measure_input(90.0)).is_some());
    assert!(cache.get(&final_input).is_some());
    assert!(matches!(cache.clear(), ClearState::Cleared));
    assert!(matches!(cache.clear(), ClearState::AlreadyEmpty));

    // The same speculative sequence demonstrates the stale style with the guard off.
    for (flags, expected_lead) in [
        (OmegaNodeFlags::empty(), 40.0),
        (OmegaNodeFlags::IS_SPLIT_SCOPE_ROOT, 0.0),
    ] {
        let mut tree = ProbeTree::new(Style::DEFAULT, Style::DEFAULT);
        let mut stamps = SplitCachePool::default();
        let slot = stamps.allocate();
        assert!(slot.is_some());
        tree.split = Some(SplitProbe {
            stamps,
            slot,
            flags,
        });
        for probe in 0..9 {
            tree.layout(measure_input(80.0 + probe as f32 * 10.0));
        }
        assert_eq!(tree.styles[usize::from(CHILD)].size.width, length(40.0));
        assert_eq!(tree.layout(measure_input(80.0)).size.width, 80.0);
        assert_eq!(
            tree.styles[usize::from(CHILD)].size.width,
            length(expected_lead)
        );
        if flags.contains(OmegaNodeFlags::IS_SPLIT_SCOPE_ROOT) {
            tree.layout(final_input);
            assert_eq!(tree.layouts[usize::from(CHILD)].size.width, 0.0);
        }
    }
}

#[test]
fn probe_4_flex_and_grid_resolve_child_style_width_before_recursion() {
    for display in [Display::Flex, Display::Grid] {
        let root = Style {
            display,
            grid_template_columns: grid_tracks(MINMAX_ZERO_FR1_TRACK_SLICE),
            ..Style::DEFAULT
        };
        let child = Style {
            // Only resolving size.width can produce ReadWidth in the trace.
            size: Size {
                width: Dimension::calc(CalcHandle::from_bits(u64::from(WIDTH_CALC))),
                height: length(12.0),
            },
            ..Style::DEFAULT
        };
        let mut tree = ProbeTree::new(root, child);
        tree.layout(layout_input(200.0, 100.0));
        let calls = tree.calls.into_inner();
        let first_child_layout = calls
            .iter()
            .position(|call| matches!(call, Call::Layout(CHILD, _)))
            .unwrap();
        assert!(matches!(calls[0], Call::Layout(ROOT, _)));
        assert!(first_child_layout > 1, "{display:?}: {calls:?}");
        assert!(
            calls[1..first_child_layout]
                .iter()
                .all(|call| *call == Call::ReadWidth),
            "{display:?}: {calls:?}"
        );
        assert_eq!(tree.layouts[usize::from(CHILD)].size.width, 37.0);
    }
}

#[test]
fn probe_5_native_rtl_relative_offset_and_no_direction_inheritance() {
    for display in [Display::Flex, Display::Grid] {
        let root = Style {
            display,
            direction: TaffyDirection::Rtl,
            justify_items: AlignItems::START,
            grid_template_columns: grid_tracks(MINMAX_ZERO_FR1_TRACK_SLICE),
            ..Style::DEFAULT
        };
        let child = Style {
            size: Size {
                width: length(30.0),
                height: length(20.0),
            },
            ..Style::DEFAULT
        };
        let mut tree = ProbeTree::new(root, child);
        tree.nested = true;
        tree.styles[usize::from(GRANDCHILD)].size = Size {
            width: length(4.0),
            height: length(2.0),
        };
        let input = layout_input(200.0, 100.0);
        tree.layout(input);
        let start = tree.layouts[usize::from(CHILD)].location.x;
        assert_eq!(
            tree.layouts[usize::from(GRANDCHILD)].location.x,
            0.0,
            "{display:?}"
        );

        let placement = finalize_child_placement(
            ContainerTopology::Stack,
            Direction::Rtl,
            Some(Length::Px(10.0)),
            None,
        )
        .unwrap();
        assert!(placement.is_relative());
        assert_eq!(placement.left, None);
        assert_eq!(placement.right, Some(Length::Px(10.0)));
        let Some(Length::Px(right)) = placement.right else {
            unreachable!()
        };
        let child = &mut tree.styles[usize::from(CHILD)];
        child.grid_row = line(placement.row as i16);
        child.grid_column = line(placement.column as i16);
        child.position = Position::Relative;
        child.inset.right = LengthPercentageAuto::length(right);
        tree.layout(input);
        assert_eq!(
            tree.layouts[usize::from(CHILD)].location.x,
            start - 10.0,
            "{display:?}"
        );
        // Contrast against an LTR parent with both left=0px and right=10px:
        // RTL prioritizes -inset.right (-10px), whereas LTR prioritizes +inset.left (0px).
        tree.styles[usize::from(CHILD)].inset.left = LengthPercentageAuto::length(0.0);
        tree.layout(input);
        assert_eq!(
            tree.layouts[usize::from(CHILD)].location.x,
            start - 10.0,
            "RTL parent must prioritize -inset.right over inset.left for {display:?}"
        );
        tree.styles[usize::from(ROOT)].direction = TaffyDirection::Ltr;
        tree.layout(input);
        let ltr_with_both = tree.layouts[usize::from(CHILD)].location.x;
        tree.styles[usize::from(CHILD)].inset.right = LengthPercentageAuto::auto();
        tree.layout(input);
        assert_eq!(
            ltr_with_both,
            tree.layouts[usize::from(CHILD)].location.x,
            "LTR parent must prioritize inset.left over inset.right for {display:?}"
        );
        // Restore RTL parent and right-only inset for the non-inheritance assertions below.
        tree.styles[usize::from(ROOT)].direction = TaffyDirection::Rtl;
        tree.styles[usize::from(CHILD)].inset.left = LengthPercentageAuto::auto();
        tree.styles[usize::from(CHILD)].inset.right = LengthPercentageAuto::length(right);
        tree.layout(input);
        assert_eq!(
            tree.styles[usize::from(CHILD)].direction,
            TaffyDirection::Ltr
        );
        assert_eq!(
            tree.layouts[usize::from(GRANDCHILD)].location.x,
            0.0,
            "{display:?}"
        );

        tree.styles[usize::from(CHILD)].direction = TaffyDirection::Rtl;
        tree.layout(input);
        assert_eq!(
            tree.layouts[usize::from(GRANDCHILD)].location.x,
            26.0,
            "{display:?}"
        );
    }
}

#[test]
fn probe_6_aspect_ratio_floor_locks_both_axes_and_grid_tracks_stretch() {
    for (axis, ratio, available, expected) in [
        (
            LayoutAxis::X,
            10.0,
            [Some(60.0), None],
            Size {
                width: 60.0,
                height: 24.0,
            },
        ),
        (
            LayoutAxis::Y,
            0.25,
            [None, Some(60.0)],
            Size {
                width: 24.0,
                height: 60.0,
            },
        ),
    ] {
        let mut known = [None; 2];
        derive_aspect_ratio_known_dimensions(
            AspectRatioSizing {
                ratio: Some(ratio),
                external_axis: axis,
                padding_border_auto: 24.0,
                ..Default::default()
            },
            available,
            &mut known,
        );
        let locked = Size {
            width: known[0],
            height: known[1],
        };
        assert_eq!(locked, expected.map(Some));
        assert_eq!(locked.maybe_apply_aspect_ratio(Some(ratio)), locked);

        // Passing only the clamped derived axis in `known_dimensions` lets Taffy's
        // `maybe_apply_aspect_ratio` back-multiply the extrinsic axis (240px / 96px);
        // locking BOTH axes in `known_dimensions` suppresses the reverse multiplication.
        let (size, single_axis_known, padding) = match axis {
            LayoutAxis::X => (
                Size {
                    width: Dimension::auto(),
                    height: length(24.0),
                },
                Size {
                    width: None,
                    height: Some(24.0),
                },
                Rect {
                    top: length(12.0),
                    bottom: length(12.0),
                    ..Rect::zero()
                },
            ),
            LayoutAxis::Y => (
                Size {
                    width: length(24.0),
                    height: Dimension::auto(),
                },
                Size {
                    width: Some(24.0),
                    height: None,
                },
                Rect {
                    left: length(12.0),
                    right: length(12.0),
                    ..Rect::zero()
                },
            ),
        };
        assert_ne!(
            single_axis_known.maybe_apply_aspect_ratio(Some(ratio)),
            locked
        );
        let mut tree = ProbeTree::new(
            Style {
                display: Display::Grid,
                aspect_ratio: Some(ratio),
                size,
                padding,
                grid_template_columns: grid_tracks(MINMAX_ZERO_FR1_TRACK_SLICE),
                grid_template_rows: grid_tracks(MINMAX_ZERO_FR1_TRACK_SLICE),
                ..Style::DEFAULT
            },
            Style::DEFAULT,
        );
        let input = LayoutInput {
            known_dimensions: single_axis_known,
            ..layout_input(60.0, 60.0)
        };
        let reverse_size = tree.layout(input).size;
        match axis {
            LayoutAxis::X => assert_eq!(reverse_size.width, 240.0),
            LayoutAxis::Y => assert_eq!(reverse_size.height, 96.0),
        }
        assert_eq!(
            tree.layout(LayoutInput {
                known_dimensions: locked,
                ..input
            })
            .size,
            expected
        );
    }

    for (tracks, overflowing_track_width, start_aligned_37px_width) in [
        (AUTO_TRACK_SLICE, 120.0, 37.0),
        (FR1_TRACK_SLICE, 120.0, 80.0),
        (MINMAX_ZERO_FR1_TRACK_SLICE, 80.0, 80.0),
        (CLAMPED_FIT_TRACK_SLICE, 80.0, 37.0),
    ] {
        let mut tree = ProbeTree::new(
            Style {
                display: Display::Grid,
                grid_template_columns: grid_tracks(tracks),
                grid_template_rows: grid_tracks(AUTO_TRACK_SLICE),
                align_content: AlignContent::STRETCH,
                justify_content: AlignContent::STRETCH,
                ..Style::DEFAULT
            },
            Style::DEFAULT,
        );
        for (content, expected) in [(37.0, 80.0), (120.0, overflowing_track_width)] {
            tree.intrinsic_width = content;
            tree.layout(layout_input(80.0, 50.0));
            assert_eq!(
                tree.columns,
                [Line {
                    start: 0.0,
                    end: expected
                }],
                "{tracks:?}"
            );
            assert_eq!(
                tree.layouts[usize::from(CHILD)].size,
                Size {
                    width: expected,
                    height: 50.0
                }
            );
        }
        // Under Start alignment, `1fr` / `minmax(0, 1fr)` still expand to 80px while `auto` / `minmax(0, auto)` hug 37px.
        tree.styles[usize::from(ROOT)].justify_content = AlignContent::START;
        tree.intrinsic_width = 37.0;
        tree.layout(layout_input(80.0, 50.0));
        assert_eq!(
            tree.columns,
            [Line {
                start: 0.0,
                end: start_aligned_37px_width
            }],
            "start-aligned track distinction failed for {tracks:?}"
        );
    }
}
