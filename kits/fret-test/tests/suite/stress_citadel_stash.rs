#![cfg(feature = "surface-audit")]

use std::{
    cell::Cell,
    collections::HashMap,
    convert::Infallible,
    ops::Range,
    time::{Duration, Instant},
};

use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler};
use fret_a11y::{
    A11yFrame, Accessibility, ActionResult, GraftTarget, VirtualItem, VirtualViewport,
    accesskit::{
        Action, ActionRequest, Affine, Live, NodeId as AccessId, Role, TreeId, TreeUpdate,
    },
};
use fret_base::{NodePool, PoolChange};
use fret_core::{
    FocusMode, NodeId, NodeKind, NodeStyle, SeatId, TransactionSink, UiTree,
    behaviors::PlacementSide,
    layout::{
        FlexDirection, LayoutPass, Length, Overflow, OverflowAnchor, Position, RootSizing,
        ViewportMetrics,
    },
    semantics::{LiveRegion, SemanticsNode, SemanticsNumeric, SemanticsRole},
    text::TextLayoutCache,
};
use fret_game::{
    chat::{ChatOverlay, ChatTiming},
    combat::{Aura, AuraStrip, FeedLane, LootTicker},
    inventory::{CompareTooltip, GridCell, InventoryGrid, InventoryMove, InventoryPlacement},
    stack::{ActivatableStack, InputRoutePolicy},
};
use fret_render::Rect;
use fret_table::{ColumnDef, Row, RowKey, Table, TableRowKey, WindowRequest};

const TARGET: GraftTarget = GraftTarget {
    tree_id: TreeId::ROOT,
    scale: 1.0,
};
const SURFACE: Rect = Rect::new(0.0, 0.0, 960.0, 600.0);
const LOG_ROWS: usize = 100_000;
const LOG_RECT: Rect = Rect::new(0.0, 24.0, 480.0, 160.0);
const ROW_HEIGHT: f32 = 20.0;
const VISIBLE_ROWS: usize = 9;
const OVERSCAN: usize = 12;
const RAID_UNITS: usize = 20;
const AURAS: usize = 24;
const VISIBLE_AURAS: usize = 8;
const GRID: [usize; 2] = [12, 8];
const CELL: f32 = 20.0;
const STASH_RECT: Rect = Rect::new(712.0, 432.0, 240.0, 160.0);
const HOME_CELL: GridCell = GridCell { row: 0, column: 0 };
const WARMUP: usize = 72;
const SAMPLES: usize = 240;
const PAGE_FRAMES: usize = 8;
const FRAME_DT: Duration = Duration::from_nanos(16_666_667);
const POLITE_PERIOD: usize = 61;
const PEAK_LIMIT: Duration = Duration::from_micros(500);

fn place(style: &mut NodeStyle, rect: Rect) {
    style.position = Position::Absolute;
    style.inset.left = Some(Length::Px(rect.x));
    style.inset.top = Length::Px(rect.y);
    style.width = Length::Px(rect.width);
    style.height = Length::Px(rect.height);
}

fn panel(tree: &mut UiTree, parent: NodeId, rect: Rect) -> NodeId {
    tree.spawn_child(
        parent,
        NodeKind::Box,
        NodeStyle::default().with(|style| place(style, rect)),
    )
    .unwrap()
}

fn semantics(tree: &mut UiTree, node: NodeId, data: SemanticsNode) {
    tree.node_mut(node)
        .unwrap()
        .set_semantics(Some(data))
        .unwrap();
}

struct AcceptMove;

impl TransactionSink<InventoryMove> for AcceptMove {
    type Receipt = InventoryMove;
    type Rejection = Infallible;

    fn apply(&mut self, movement: InventoryMove) -> Result<InventoryMove, Infallible> {
        Ok(movement)
    }
}

struct Stash {
    grid: InventoryGrid,
    item: NodeId,
    cards: [NodeId; 2],
}

impl Stash {
    fn new(tree: &mut UiTree, root: NodeId) -> Self {
        let inventory = panel(tree, root, STASH_RECT);
        semantics(
            tree,
            inventory,
            SemanticsNode::new(SemanticsRole::Grid).with(|node| {
                node.label = Some("Stash".into());
                node.size_of_set = Some(GRID[1]);
            }),
        );
        let item = panel(tree, inventory, Rect::default());
        let cards = ["Relic", "Equipped relic"].map(|label| {
            let card = panel(tree, root, Rect::default());
            semantics(
                tree,
                card,
                SemanticsNode::new(SemanticsRole::Tooltip).with(|node| {
                    node.label = Some(label.into());
                }),
            );
            card
        });
        let mut grid = InventoryGrid::new(GRID[0], GRID[1]).unwrap();
        grid.set_item(1, InventoryPlacement::new(HOME_CELL, [2, 3]))
            .unwrap();
        grid.set_item(
            2,
            InventoryPlacement::new(GridCell { row: 3, column: 5 }, [2, 2]),
        )
        .unwrap();
        Self { grid, item, cards }
    }

    fn project(&mut self, tree: &mut UiTree, page: usize) {
        let right_edge = !page.is_multiple_of(2);
        let from = self.grid.placement(1).unwrap();
        if page > 0 {
            let to = if right_edge {
                GridCell { row: 6, column: 9 }
            } else {
                HOME_CELL
            };
            assert!(self.grid.pick(SeatId::PRIMARY));
            assert!(self.grid.rotate());
            assert!(self.grid.set_cursor(to));
            let preview = self.grid.preview().unwrap();
            assert_eq!(preview.fit, Ok(()));
            let receipt = self.grid.place(&mut AcceptMove).unwrap().unwrap();
            assert_eq!((receipt.from, receipt.to), (from, preview.placement));
            assert_eq!(self.grid.occupant(from.anchor), None);
        }
        let item = self.grid.placement(1).unwrap();
        let [width, height] = item.footprint();
        assert_eq!([width, height], if right_edge { [3, 2] } else { [2, 3] });
        assert_eq!(
            self.grid.occupant(GridCell {
                row: item.anchor.row + height - 1,
                column: item.anchor.column + width - 1,
            }),
            Some(1)
        );
        let rect = Rect::new(
            item.anchor.column as f32 * CELL,
            item.anchor.row as f32 * CELL,
            width as f32 * CELL,
            height as f32 * CELL,
        );
        tree.node_mut(self.item)
            .unwrap()
            .edit_style(|style| place(style, rect))
            .unwrap();
        let anchor = Rect::new(
            rect.x + STASH_RECT.x,
            rect.y + STASH_RECT.y,
            rect.width,
            rect.height,
        );
        let tooltip = CompareTooltip::place(anchor, SURFACE, [90.0, 48.0], [96.0, 66.0], 4.0)
            .expect("comparison cards fit on one side of the stash item");
        assert_eq!(
            tooltip.side,
            if right_edge {
                PlacementSide::Left
            } else {
                PlacementSide::Right
            }
        );
        assert_eq!(tooltip.primary.y, tooltip.comparison.y);
        if right_edge {
            assert!(
                tooltip.primary.y < anchor.y,
                "bottom edge must flip alignment"
            );
        }
        assert!(tooltip.primary.intersection(tooltip.comparison).is_none());
        for (card, bounds) in self
            .cards
            .into_iter()
            .zip([tooltip.primary, tooltip.comparison])
        {
            assert_eq!(bounds.intersection(SURFACE), Some(bounds));
            assert!(bounds.intersection(anchor).is_none());
            tree.node_mut(card)
                .unwrap()
                .edit_style(|style| place(style, bounds))
                .unwrap();
        }
        semantics(
            tree,
            self.item,
            SemanticsNode::new(SemanticsRole::GridCell).with(|node| {
                node.label = Some(format!("Relic ({width} by {height})").into());
                node.described_by = Some(self.cards[0]);
            }),
        );
    }
}

struct RaidUnit {
    meter: NodeId,
    icons: [NodeId; VISIBLE_AURAS],
    strip: AuraStrip<usize>,
}

impl RaidUnit {
    fn new(tree: &mut UiTree, root: NodeId, index: usize) -> Self {
        let unit = panel(
            tree,
            root,
            Rect::new(
                20.0 + (index % 4) as f32 * 222.0,
                20.0 + (index / 4) as f32 * 50.0,
                212.0,
                44.0,
            ),
        );
        semantics(
            tree,
            unit,
            SemanticsNode::new(SemanticsRole::Group).with(|node| {
                node.label = Some(format!("Raid unit {}", index + 1).into());
                node.description =
                    Some(format!("{} additional auras", AURAS - VISIBLE_AURAS).into());
            }),
        );
        let meter = panel(tree, unit, Rect::new(0.0, 0.0, 200.0, 12.0));
        let icons = std::array::from_fn(|slot| {
            panel(tree, unit, Rect::new(slot as f32 * 22.0, 16.0, 20.0, 20.0))
        });
        let mut strip = AuraStrip::new(VISIBLE_AURAS, 1.0);
        for key in 0..AURAS {
            strip.upsert(Aura {
                key,
                priority: 0,
                remaining: Some(60.0),
            });
        }
        let unit = Self {
            meter,
            icons,
            strip,
        };
        unit.project(tree, 100.0);
        unit
    }

    fn project(&self, tree: &mut UiTree, health: f64) {
        semantics(
            tree,
            self.meter,
            SemanticsNode::new(SemanticsRole::Meter).with(|node| {
                node.label = Some("Health".into());
                node.numeric = Some(SemanticsNumeric {
                    value: health,
                    min: 0.0,
                    max: 100.0,
                    step: 1.0,
                });
            }),
        );
        assert_eq!(
            self.strip.visible().len() + self.strip.overflow_count(),
            AURAS
        );
        for (icon, aura) in self.icons.into_iter().zip(self.strip.visible()) {
            semantics(
                tree,
                icon,
                SemanticsNode::new(SemanticsRole::Image).with(|node| {
                    node.label = Some(format!("Aura {}", aura.aura.key + 1).into());
                    if aura.data_expiring {
                        node.description = Some("Expiring".into());
                    }
                }),
            );
        }
    }
}

struct CombatLog {
    owner: NodeId,
    latest: NodeId,
    table: Table,
    keys: Vec<RowKey>,
    slots: NodePool<RowKey>,
    visible: Range<usize>,
}

impl CombatLog {
    fn new(tree: &mut UiTree, root: NodeId) -> Self {
        let latest = panel(tree, root, Rect::new(0.0, 0.0, LOG_RECT.width, LOG_RECT.y));
        let owner = panel(tree, root, LOG_RECT);
        tree.node_mut(owner)
            .unwrap()
            .edit_style(|style| {
                style.flex_direction = FlexDirection::Column;
                style.overflow_y = Overflow::Scroll;
                style.overflow_anchor = OverflowAnchor::None;
                style.focus_mode = FocusMode::All;
            })
            .unwrap();
        semantics(
            tree,
            owner,
            SemanticsNode::new(SemanticsRole::Table).with(|node| {
                node.label = Some("Combat log".into());
            }),
        );
        let keys: Vec<RowKey> = (0..LOG_ROWS)
            .map(|index| index.to_string().into())
            .collect();
        let mut table = Table::new(vec![ColumnDef::new("message", LOG_RECT.width)]).unwrap();
        assert!(table.set_row_height(ROW_HEIGHT));
        table
            .set_rows(keys.iter().cloned().map(Row::new).collect())
            .unwrap();
        tree.spawn_child(
            owner,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(LOG_RECT.width);
                style.height = Length::Px(LOG_ROWS as f32 * ROW_HEIGHT);
                style.flex_shrink = 0.0;
            }),
        )
        .unwrap();
        Self {
            owner,
            latest,
            table,
            keys,
            slots: NodePool::default(),
            visible: 0..0,
        }
    }

    fn reconcile(&mut self, tree: &mut UiTree, scroll: f64) {
        let window = self.table.window_at(WindowRequest {
            viewport: [f64::from(LOG_RECT.width), f64::from(LOG_RECT.height)],
            scroll: [0.0, scroll],
            ..WindowRequest::default()
        });
        assert_eq!(window.row_count(), LOG_ROWS);
        assert_eq!(window.scroll[1], scroll);
        assert_eq!(window.rows.len(), VISIBLE_ROWS);
        let first = window.rows[0].index;
        self.visible = first..first + VISIBLE_ROWS;
        let keys = &self.keys;
        let owner = self.owner;
        let order = window.rows.iter().map(|row| {
            let TableRowKey::Data(key) = &row.row.key else {
                panic!("the combat log must contain only data rows");
            };
            assert!(row.visible);
            assert_eq!(key, &keys[row.index]);
            key.clone()
        });
        self.slots.reconcile(tree, order, |tree, change| {
            let PoolChange::Bind { key, node, .. } = change else {
                return;
            };
            let index = key.parse::<usize>().unwrap();
            let row = &window.rows[index - first];
            tree.append_child(owner, node).unwrap();
            let mut slot = tree.node_mut(node).unwrap();
            slot.set_kind(NodeKind::Text(combat_message(index).into()))
                .unwrap();
            slot.edit_style(|style| {
                place(
                    style,
                    Rect::new(
                        0.0,
                        (row.y + scroll) as f32,
                        LOG_RECT.width,
                        row.height as f32,
                    ),
                );
            })
            .unwrap();
            let mut data = SemanticsNode::new(SemanticsRole::Row);
            data.label = Some(format!("Combat event {}", index + 1).into());
            data.live = Some(LiveRegion::Polite);
            slot.set_semantics(Some(data)).unwrap();
        });
        assert_eq!(self.slots.len(), VISIBLE_ROWS);
    }

    fn stage(&self, tree: &UiTree, bridge: &mut Accessibility) -> usize {
        let reads = Cell::new(0);
        let item = |index: usize| {
            reads.set(reads.get() + 1);
            Some(VirtualItem {
                key: self.keys[index].as_str().into(),
                node: self.slots.get(&self.keys[index]),
            })
        };
        bridge.set_virtual_viewport(
            tree,
            VirtualViewport {
                container: self.owner,
                total_count: LOG_ROWS,
                visible: self.visible.clone(),
                fixed_nodes: &[],
                a11y_focused_item: item(0).map(|item| (0, item)),
            },
            item,
        );
        reads.get()
    }
}

fn combat_message(index: usize) -> String {
    format!(
        "Combat {}: unit {} landed a hit",
        index + 1,
        index % RAID_UNITS + 1
    )
}

fn active_bridge() -> Accessibility {
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    bridge
}

struct IgnoreChanges;

impl TreeChangeHandler for IgnoreChanges {
    fn node_added(&mut self, _: &NodeRef<'_>) {}
    fn node_updated(&mut self, _: &NodeRef<'_>, _: &NodeRef<'_>) {}
    fn node_removed(&mut self, _: &NodeRef<'_>) {}
    fn focus_moved(&mut self, _: Option<&NodeRef<'_>>, _: Option<&NodeRef<'_>>) {}
}

fn only_update(updates: Vec<TreeUpdate>) -> TreeUpdate {
    let [update] = updates.try_into().expect("one native window update");
    update
}

fn flatten(root: NodeRef<'_>) -> Vec<NodeRef<'_>> {
    let mut ordered = Vec::new();
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        pending.extend(node.children().rev());
        ordered.push(node);
    }
    ordered
}

fn assert_parity(
    tick: usize,
    live: &Tree,
    live_nodes: &[NodeRef<'_>],
    fresh: &Tree,
    deferred_scroll: Option<(AccessId, f64)>,
) {
    let fresh_nodes = flatten(fresh.state().root());
    let live_nodes: Vec<_> = live_nodes
        .iter()
        .filter(|node| !node.data().is_live_atomic())
        .collect();
    assert_eq!(
        live_nodes.len(),
        fresh_nodes.len(),
        "tree size at tick {tick}"
    );
    let ids: HashMap<_, _> = fresh_nodes
        .iter()
        .zip(&live_nodes)
        .map(|(fresh, current)| (fresh.locate().0, current.locate().0))
        .collect();
    let scroll_layer = deferred_scroll.map(|(owner, offset)| {
        let owner_node = fresh
            .state()
            .node_by_tree_local_id(owner, TreeId::ROOT)
            .unwrap();
        (owner, owner_node.data().children()[0], offset)
    });
    for (fresh, current) in fresh_nodes.iter().zip(&live_nodes) {
        let mut expected = fresh.data().clone();
        if !expected.children().is_empty() {
            expected.set_children(
                expected
                    .children()
                    .iter()
                    .map(|id| ids[id])
                    .collect::<Vec<_>>(),
            );
        }
        if current.locate() == live.state().root().locate() {
            let mut envelope = current.data().clone();
            envelope.set_children(
                current
                    .children()
                    .filter(|child| !child.data().is_live_atomic())
                    .map(|child| child.locate().0)
                    .collect::<Vec<_>>(),
            );
            assert_eq!(envelope, expected, "window at tick {tick}");
            continue;
        }
        if !expected.described_by().is_empty() {
            expected.set_described_by(
                expected
                    .described_by()
                    .iter()
                    .map(|id| ids[id])
                    .collect::<Vec<_>>(),
            );
        }
        if let Some(id) = expected.active_descendant() {
            expected.set_active_descendant(ids[&id]);
        }
        if let Some(id) = expected.previous_on_line() {
            expected.set_previous_on_line(ids[&id]);
        }
        if let Some(id) = expected.next_on_line() {
            expected.set_next_on_line(ids[&id]);
        }
        if fresh.role() == Role::Meter {
            expected.set_numeric_value(100.0);
        }
        if let Some((owner, layer, offset)) = scroll_layer {
            let id = fresh.locate().0;
            if id == owner {
                expected.set_scroll_y(offset);
            } else if id == layer {
                expected.set_transform(Affine::translate((0.0, -offset)));
            }
        }
        assert_eq!(
            *current.data(),
            expected,
            "{:?} at tick {tick}",
            current.role()
        );
    }
    assert_eq!(
        live.state().focus_in_tree().locate().0,
        ids[&fresh.state().focus_in_tree().locate().0]
    );
}

fn host_model() -> String {
    if let Ok(host) = std::env::var("FRET_CITADEL_HOST") {
        return host;
    }
    if cfg!(target_os = "macos")
        && let Ok(output) = std::process::Command::new("sysctl")
            .args(["-n", "hw.model", "machdep.cpu.brand_string"])
            .output()
        && output.status.success()
    {
        return String::from_utf8_lossy(&output.stdout)
            .lines()
            .collect::<Vec<_>>()
            .join(" / ");
    }
    if let Ok(cpuinfo) = std::fs::read_to_string("/proc/cpuinfo")
        && let Some(model) = cpuinfo.lines().find_map(|line| {
            let (field, value) = line.split_once(':')?;
            (field.trim() == "model name").then(|| value.trim())
        })
    {
        return model.to_owned();
    }
    std::env::var("PROCESSOR_IDENTIFIER").unwrap_or_else(|_| "unspecified".into())
}

#[test]
fn citadel_stash_reconciles_a_100k_combat_log_at_60_hz() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(SURFACE.width);
            style.height = Length::Px(SURFACE.height);
        }),
    );
    let mut stash = Stash::new(&mut tree, root);
    let mut raid: [RaidUnit; RAID_UNITS] =
        std::array::from_fn(|index| RaidUnit::new(&mut tree, root, index));
    let ticker = panel(&mut tree, root, Rect::new(20.0, 302.0, 480.0, 70.0));
    let lanes = [FeedLane::Regular, FeedLane::HighRarity];
    let loot_nodes = ["Loot", "Rare loot"].map(|label| {
        let node = tree
            .spawn_child(ticker, NodeKind::Box, NodeStyle::default())
            .unwrap();
        semantics(
            &mut tree,
            node,
            SemanticsNode::new(SemanticsRole::Group).with(|data| {
                data.label = Some(label.into());
            }),
        );
        node
    });
    let mut loot = LootTicker::new(4, 2);
    let chat_root = panel(
        &mut tree,
        root,
        Rect::new(20.0, 368.0, LOG_RECT.width, LOG_RECT.y + LOG_RECT.height),
    );
    let mut log = CombatLog::new(&mut tree, chat_root);
    let mut stack = ActivatableStack::new(&mut tree, root, InputRoutePolicy::GAME_ONLY).unwrap();
    let mut chat = ChatOverlay::new(
        &mut tree,
        &stack,
        chat_root,
        ChatTiming {
            hold_seconds: 1.0,
            fade_in_seconds: 0.0,
            fade_out_seconds: 0.25,
        },
    )
    .unwrap();
    assert!(chat.set_open(&mut tree, &mut stack, true).unwrap());
    let mut text = TextLayoutCache::new();
    text.register_font_bytes(ttf_noto_sans::REGULAR);
    let layout = |tree: &mut UiTree, text: &mut TextLayoutCache| {
        tree.layout(
            LayoutPass::new(ViewportMetrics::new([SURFACE.width, SURFACE.height]))
                .for_root(root, RootSizing::Surface)
                .with_text(text, 1.0),
        );
    };
    stash.project(&mut tree, 0);
    log.reconcile(&mut tree, 1.0);
    layout(&mut tree, &mut text);
    assert!(tree.set_accessibility_focus(root, log.owner));
    let _ = tree.set_scroll_offset(log.owner, [0.0, 1.0]);

    let mut bridge = active_bridge();
    assert!(log.stage(&tree, &mut bridge) <= VISIBLE_ROWS + 2 * OVERSCAN + 1);
    let mut consumer = Tree::new(
        only_update(bridge.update_with_dt(&tree, root, &mut text, TARGET, A11yFrame::default())),
        true,
    );
    let pinned = consumer.state().focus_in_tree().locate().0;
    assert_eq!(consumer.state().focus_in_tree().data().row_index(), Some(0));
    let owner = bridge.published_id(log.owner).unwrap();
    let scroll_layer = consumer
        .state()
        .node_by_tree_local_id(owner, TreeId::ROOT)
        .unwrap()
        .data()
        .children()[0];
    let mut cursor = tree.subscribe_a11y();
    let mut peak = (Duration::ZERO, 0);
    let mut max_live = 0;
    let mut max_sent = 0;
    let mut coalesced_loot = false;
    let mut last_exposures = HashMap::new();
    let mut visible_exposures = HashMap::new();
    let pages = [0, 1, 49_999, LOG_ROWS - VISIBLE_ROWS, 1, 0];

    for tick in 1..=WARMUP + SAMPLES {
        let phase = tick % PAGE_FRAMES;
        let page = tick / PAGE_FRAMES;
        let first = pages[page % pages.len()];
        let band_start = (first as f64) * f64::from(ROW_HEIGHT) + 1.0;
        let offset = band_start + phase as f64;
        let scrolling = phase != 0 && phase < PAGE_FRAMES - 1;
        let deferred = scrolling && phase < 6;
        if phase == 0 {
            stash.project(&mut tree, page);
            log.reconcile(&mut tree, offset);
            layout(&mut tree, &mut text);
        }
        assert_eq!(log.visible, first..first + VISIBLE_ROWS);
        let _ = tree.set_scroll_offset(log.owner, [0.0, offset as f32]);
        assert_eq!(f64::from(tree.scroll_offset(log.owner)[1]), offset);

        let message = combat_message(LOG_ROWS - WARMUP - SAMPLES + tick - 1);
        chat.notify_message();
        chat.tick(&stack, FRAME_DT.as_secs_f32());
        assert!(chat.project(&stack).open);
        assert_eq!(chat.project(&stack).opacity, 1.0);
        semantics(
            &mut tree,
            log.latest,
            SemanticsNode::new(SemanticsRole::Text).with(|node| {
                node.label = Some(message.as_str().into());
            }),
        );
        tree.announce(root, &message, LiveRegion::Polite);
        for (index, unit) in raid.iter_mut().enumerate() {
            unit.strip.tick(FRAME_DT.as_secs_f32());
            if index == tick % RAID_UNITS {
                unit.strip.upsert(Aura {
                    key: (tick / RAID_UNITS) % AURAS,
                    priority: tick as i32,
                    remaining: Some(60.0),
                });
            }
            unit.project(&mut tree, (99 - (tick + index) % 31) as f64);
        }
        loot.tick(FRAME_DT.as_secs_f32());
        let lane = lanes[usize::from(tick.is_multiple_of(7))];
        let key = (tick / 2) % 11;
        let item = ["Shard", "Relic"][lane as usize];
        assert!(loot.record(lane, key, item, 1, 0.4));
        coalesced_loot |= loot.entries(lane).any(|entry| entry.count > 1);
        for (node, lane) in loot_nodes.into_iter().zip(lanes) {
            let text = loot
                .entries(lane)
                .map(|entry| format!("{} {} ×{}", entry.payload, entry.key, entry.count))
                .collect::<Vec<_>>()
                .join(", ");
            let mut data = tree.authored_semantics(node).unwrap().clone();
            data.description = Some(text.into());
            semantics(&mut tree, node, data);
        }
        let dirty = cursor
            .pull(&tree)
            .expect("semantics journal must keep up")
            .count();
        assert!(dirty <= 96, "{dirty} dirty nodes at tick {tick}");

        let start = Instant::now();
        let reads = if phase == 0 {
            log.stage(&tree, &mut bridge)
        } else {
            0
        };
        let updates = bridge.update_with_dt(
            &tree,
            root,
            &mut text,
            TARGET,
            A11yFrame {
                dt: FRAME_DT,
                scrolling,
                ..A11yFrame::default()
            },
        );
        let projection = start.elapsed();
        assert!(
            reads <= VISIBLE_ROWS + 2 * OVERSCAN + 1,
            "{reads} viewport reads at tick {tick}"
        );
        assert!(updates.len() <= 1 && updates.iter().all(|update| update.tree.is_none()));
        let sent: Vec<_> = updates.iter().flat_map(|update| &update.nodes).collect();
        max_sent = max_sent.max(sent.len());
        let delta_limit = if phase == 0 { 96 } else { 16 };
        assert!(
            sent.len() <= delta_limit,
            "{} emitted nodes at tick {tick}, limit {delta_limit}",
            sent.len()
        );
        assert!(
            sent.iter().all(|(_, node)| node.role() != Role::Meter),
            "unfocused health update at tick {tick}"
        );
        if phase != 0 {
            assert!(
                sent.iter().all(|(_, node)| node.role() != Role::TextRun),
                "scroll re-emitted text at tick {tick}"
            );
            let scroll_updates = sent
                .iter()
                .filter(|(id, _)| [owner, scroll_layer].contains(id))
                .count();
            assert_eq!(
                scroll_updates,
                if deferred { 0 } else { 2 },
                "scroll lane at tick {tick}"
            );
        }

        let start = Instant::now();
        for update in updates {
            consumer.update_and_process_changes(update, &mut IgnoreChanges);
        }
        let sync = projection + start.elapsed();
        if tick > WARMUP && sync > peak.0 {
            peak = (sync, tick);
        }

        let nodes = flatten(consumer.state().root());
        max_live = max_live.max(nodes.len());
        assert!(
            nodes.len() <= 500,
            "{} live nodes at tick {tick}",
            nodes.len()
        );
        assert!(
            nodes.iter().any(|node| node.role() == Role::TextRun),
            "expected shaped combat text"
        );
        let log_node = consumer
            .state()
            .node_by_tree_local_id(owner, TreeId::ROOT)
            .unwrap();
        assert_eq!(log_node.data().row_count(), Some(LOG_ROWS));
        assert_eq!(log_node.data().description(), Some("100000 rows"));
        assert_eq!(
            log_node.data().scroll_y(),
            Some(if deferred { band_start } else { offset })
        );
        assert_eq!(log_node.data().active_descendant(), Some(pinned));
        assert_eq!(consumer.state().focus_in_tree().locate().0, pinned);
        let announcements: Vec<_> = nodes
            .iter()
            .filter(|node| node.data().is_live_atomic() || node.data().live() == Some(Live::Polite))
            .collect();
        assert_eq!(
            announcements.len(),
            usize::from(tick.is_multiple_of(POLITE_PERIOD)),
            "live lane at tick {tick}"
        );
        if let Some(summary) = announcements.first() {
            assert!(summary.data().is_live_atomic() && summary.data().bounds().is_none());
            assert_eq!(summary.role(), Role::Status);
            assert_eq!(summary.data().live(), Some(Live::Polite));
            assert_eq!(summary.data().label(), Some(message.as_str()));
        }
        let exposures: HashMap<_, _> = nodes
            .iter()
            .filter_map(|node| {
                node.data()
                    .row_index()
                    .map(|index| (index, node.locate().0))
            })
            .collect();
        let expected_rows =
            log.visible.start.saturating_sub(OVERSCAN)..(log.visible.end + OVERSCAN).min(LOG_ROWS);
        let expected_count = expected_rows.len() + usize::from(!expected_rows.contains(&0));
        assert_eq!(
            exposures.len(),
            expected_count,
            "exposed rows at tick {tick}"
        );
        assert_eq!(
            nodes.iter().filter(|node| node.role() == Role::Row).count(),
            expected_count,
            "duplicate or unindexed combat rows at tick {tick}"
        );
        assert!(
            expected_rows
                .into_iter()
                .all(|index| exposures.contains_key(&index))
        );
        for (&index, &id) in &exposures {
            if let Some(prior) = last_exposures.insert(index, id) {
                if visible_exposures.contains_key(&index) {
                    assert_eq!(prior, id, "continuous row {index} at tick {tick}");
                } else {
                    assert_ne!(prior, id, "retired row {index} reused an AccessKit ID");
                }
            }
        }
        if phase == 0 && first == 49_999 {
            let index = first - OVERSCAN;
            let request = ActionRequest {
                action: Action::ScrollIntoView,
                target_node: exposures[&index],
                target_tree: TreeId::ROOT,
                data: None,
            };
            let ActionResult::RevealVirtual(reveal) = bridge.action(&mut tree, request) else {
                panic!("the overscan sentinel must request its logical row");
            };
            assert_eq!(reveal.container, log.owner);
            assert_eq!(
                bridge.virtual_reveal_key(&tree, reveal),
                Some(log.keys[index].as_str())
            );
        }
        visible_exposures = exposures;

        let mut fresh = active_bridge();
        assert!(log.stage(&tree, &mut fresh) <= VISIBLE_ROWS + 2 * OVERSCAN + 1);
        let reference = Tree::new(
            only_update(fresh.update(&tree, root, &mut text, TARGET)),
            true,
        );
        assert_parity(
            tick,
            &consumer,
            &nodes,
            &reference,
            deferred.then(|| (fresh.published_id(log.owner).unwrap(), band_start)),
        );
    }

    assert!(coalesced_loot);
    let host = host_model();
    let mode = if cfg!(debug_assertions) {
        "debug"
    } else {
        "optimized"
    };
    eprintln!(
        "citadel-stash host={host:?} os={} arch={} gpu=none mode={mode} \
         surface=960x600@1 log=480x160 rows={LOG_ROWS} visible={VISIBLE_ROWS} overscan_per_side={OVERSCAN} \
         warmup_ticks={WARMUP} sampled_ticks={}..={} hz=60 \
         scope=viewport+projection+consumer peak_us={:.2} peak_tick={} live_max={max_live} emitted_max={max_sent}",
        std::env::consts::OS,
        std::env::consts::ARCH,
        WARMUP + 1,
        WARMUP + SAMPLES,
        peak.0.as_secs_f64() * 1_000_000.0,
        peak.1,
    );
    if !cfg!(debug_assertions) {
        assert!(
            peak.0 < PEAK_LIMIT,
            "citadel-stash peak {:?} at tick {} exceeded {PEAK_LIMIT:?}",
            peak.0,
            peak.1
        );
    }
}
