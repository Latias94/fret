use std::{num::NonZeroU16, time::Duration};

use accesskit_consumer::{NodeRef, Tree};
use fret_a11y::{
    Accessibility, ActionResult, GraftTarget,
    accesskit::{
        Action, ActionData, ActionRequest, AriaCurrent, HasPopup, Invalid, Role, TreeId, TreeUpdate,
    },
};
use fret_base::{PartId, WriteOutcome, WriteRejection};
use fret_core::{
    ActiveInputDevice, EditPhase, InputEvent, KeyStroke, Modifiers, NodeId, PointerButton,
    PointerId, PseudoState, SeatId,
    behaviors::{DismissReason, Layer, LayerKind, Placement},
    input::{InputRoutingVerdict, KeyCode, NavDirection},
    semantics::SemanticActionRequest,
};
use fret_data::{
    DataStore, UiValue, parse_blueprint,
    patch::{MountDelta, MountOptions},
};
use fret_datetime::{
    CalendarLocaleLabels, CalendarOptions, CalendarSelection, CalendarSelectionMode, CalendarState,
    CalendarView, Date, DateConstraint, DateFieldOptions, DateFieldState, DateFilter,
    DateFormatSpec, DatePickerState, DateRange, DateSegment, DateTimePickerError,
    DateTimePickerState, HourCycle, PickerUpdate, Time, TimeFormatSpec, TimePickerOptions,
    TimePickerState, TimeSegment,
    mount::{
        CalendarTarget, DATETIME_TAGS, DateTimeMount, publish_calendar, publish_date_field,
        publish_date_picker, publish_date_time_picker, publish_time_picker,
    },
};
use fret_test::FretTester;

const SKIN: &str = r#"@fret(1)
struct Day {
    date: String; column: Int; day: String; label: String;
    in_current_month: Bool; is_today: Bool; is_disabled: Bool; is_selected: Bool;
    is_range_start: Bool; is_range_end: Bool; is_in_range: Bool;
    is_in_preview_range: Bool; is_focused: Bool;
}
struct Week { key: String; cells: List<Day> }
struct Weekday { short: String; full: String }
struct CalendarView { month: String; label: String; weekdays: List<Weekday>; rows: List<Week> }
struct DateView { open: Bool; draft: String; invalid: Bool; error: String?; value: String? }
struct Segment { key: String; text: String; value: Int; min: Int; max: Int; step: Int; active: Bool }
struct Slot { time: String; label: String }
struct TimeView { value: String; text: String; segments: List<Segment>; slots: List<Slot> }

extern readonly calendar_view: CalendarView = "datetime.calendar"
extern readonly date_view: DateView = "datetime.date"
extern readonly time_view: TimeView = "datetime.time"

skin CalendarDay(today: Bool) {
    when today { bg: #e0efff }
    when .disabled { opacity: 0.45 }
}

component OtherControl() wraps headless::Button {
    row(a11y_label: "Other control") {
        text("Other control", selectable: false, a11y: .decorative)
    }
}

component ValidationAlert(message: String, ...root: Props<A11y>) {
    frame(role: .alert, a11y_label: message, ...root) {
        text(message, selectable: false, a11y: .decorative)
    }
}

component CalendarFixture(view: CalendarView) wraps headless::Calendar {
    col {
        frame(w: 50px, h: 24px) as part previous_month {
            text("Previous", selectable: false, a11y: .decorative)
        }
        frame(w: 50px, h: 24px) as part next_month {
            text("Next", selectable: false, a11y: .decorative)
        }
        col as part grid {
            for week in view.rows key week.key {
                row(item_key: week.key) as part week {
                    for day in week.cells key day.date @bounded(max: 7) {
                        frame(w: 24px, h: 24px, item_key: day.date, skin: CalendarDay(today: day.is_today)) as part day {
                            text(day.day, selectable: false, a11y: .decorative)
                        }
                    }
                }
            }
        }
    }
}

component DatePickerFixture(view: DateView, calendar: CalendarView) wraps headless::DatePicker {
    col {
        text_input(w: 180px, h: 24px, a11y_label: "Start date") as part input
        col(a11y_label: "Choose a start date") as part dialog {
            text(calendar.label, selectable: false, a11y: .decorative)
            CalendarFixture(view: calendar)
        }
        if view.invalid {
            ValidationAlert(message: view.error ?? "")
        }
    }
}

component TimePickerFixture(view: TimeView) wraps headless::TimePicker {
    col {
        frame(w: 40px, h: 24px, a11y_label: "Start hour") as part hour
        frame(w: 40px, h: 24px) as part minute
        frame(w: 40px, h: 24px) as part second
        frame(w: 40px, h: 24px) as part meridiem
        text(view.text, selectable: false, a11y: .decorative)
    }
}

export component PickerSkin() {
    col(bg: #fff) {
        OtherControl()
        DatePickerFixture(view: date_view, calendar: calendar_view)
        TimePickerFixture(view: time_view)
    }
}

export component CalendarSkin() {
    CalendarFixture(view: calendar_view)
}

struct DateSegmentView { key: String; text: String; value: Int?; min: Int; max: Int; step: Int; active: Bool }
struct DateFieldView { value: String?; separator: String; segments: List<DateSegmentView>; invalid: Bool; error: String? }
struct DateTimePickerView { value: String; draft: String?; date: DateFieldView; time: TimeView; calendar: CalendarView; invalid: Bool; error: String? }
extern readonly field_view: DateFieldView = "datetime.field"
extern readonly composite_view: DateTimePickerView = "datetime.composite"

component DateFieldFixture(view: DateFieldView) wraps headless::DateField {
    col(a11y_label: "Start date") {
        row {
            frame(w: 40px, h: 24px) as part date_day {
                text(view.segments[0]?.text ?? "", selectable: false, a11y: .decorative)
            }
            frame(w: 40px, h: 24px) as part month
            frame(w: 40px, h: 24px) as part year
        }
        if view.invalid {
            frame(role: .alert, a11y_label: view.error ?? "") as part error {
                text(view.error ?? "", selectable: false, a11y: .decorative)
            }
        }
    }
}

component DateTimePickerFixture(view: DateTimePickerView) wraps headless::DateTimePicker {
    col {
        row {
            frame(w: 40px, h: 24px) as part year
            frame(w: 40px, h: 24px) as part month
            frame(w: 40px, h: 24px) as part date_day
            frame(w: 40px, h: 24px) as part hour
            frame(w: 40px, h: 24px) as part minute
        }
        if view.date.invalid {
            ValidationAlert(message: view.date.error ?? "") as part date_error: Skin<A11y>
        }
        if view.invalid && !view.date.invalid {
            ValidationAlert(message: view.error ?? "") as part time_error: Skin<A11y>
        }
        frame(w: 110px, h: 24px) as part drill_up {
            text(view.calendar.label, selectable: false, a11y: .decorative)
        }
        frame(w: 50px, h: 24px) as part next_month {
            text("Next", selectable: false, a11y: .decorative)
        }
        col as part grid {
            for week in view.calendar.rows key week.key {
                row(item_key: week.key) as part week {
                    for day in week.cells key day.date @bounded(max: 7) {
                        frame(w: 30px, h: 24px, item_key: day.date) as part day {
                            text(day.day, selectable: false, a11y: .decorative)
                        }
                    }
                }
            }
        }
    }
}

export component SegmentedSkin() {
    col(bg: #fff) {
        DateFieldFixture(view: field_view)
        DateTimePickerFixture(view: composite_view)
    }
}
"#;

fn date(day: i8) -> Date {
    Date::new(2024, 2, day).unwrap()
}

fn lookup<'a>(bridge: &Accessibility, live: &'a Tree, node: NodeId) -> NodeRef<'a> {
    live.state()
        .node_by_tree_local_id(bridge.published_id(node).unwrap(), TreeId::ROOT)
        .unwrap()
}

fn request(node: NodeRef<'_>, action: Action, data: Option<ActionData>) -> ActionRequest {
    let (target_node, target_tree) = node.locate();
    ActionRequest {
        action,
        target_node,
        target_tree,
        data,
    }
}

fn widget(result: ActionResult) -> SemanticActionRequest {
    match result {
        ActionResult::Widget(request) => request,
        other => panic!("expected a controller request, got {other:?}"),
    }
}

fn updates(tester: &mut FretTester, bridge: &mut Accessibility) -> Vec<TreeUpdate> {
    tester.pump(Duration::ZERO).unwrap();
    let mut text = std::mem::take(tester.text_cache());
    let updates = bridge.update(
        &tester.tree,
        tester.root(),
        &mut text,
        GraftTarget {
            tree_id: TreeId::ROOT,
            scale: 1.0,
        },
    );
    *tester.text_cache() = text;
    updates
}

fn apply(tester: &mut FretTester, bridge: &mut Accessibility, live: &mut Tree) {
    let updates = updates(tester, bridge);
    assert!(!updates.is_empty());
    for update in updates {
        live.update_and_process_changes(update, &mut IgnoreChanges);
    }
}

struct IgnoreChanges;

impl accesskit_consumer::TreeChangeHandler for IgnoreChanges {
    fn node_added(&mut self, _: &NodeRef<'_>) {}
    fn node_removed(&mut self, _: &NodeRef<'_>) {}
    fn node_updated(&mut self, _: &NodeRef<'_>, _: &NodeRef<'_>) {}
    fn focus_moved(&mut self, _: Option<&NodeRef<'_>>, _: Option<&NodeRef<'_>>) {}
}

#[test]
fn calendar_publication_stays_bounded_across_civil_endpoints() {
    const MONTHS: usize = 12;
    let mut calendar = CalendarState::new(
        Date::MIN,
        CalendarOptions {
            number_of_months: usize::MAX,
            ..Default::default()
        },
    );
    assert_eq!(calendar.month_grids().len(), MONTHS);
    assert_eq!(
        CalendarState::new(
            Date::MIN,
            CalendarOptions {
                number_of_months: 0,
                ..Default::default()
            }
        )
        .month_grids()
        .len(),
        1
    );

    let mut store = DataStore::new();
    let path = store.path("datetime.calendar");
    let labels = CalendarLocaleLabels::default();
    for edge in [Date::MIN, Date::MAX] {
        calendar.focus_date(edge);
        let forward = edge == Date::MAX;
        let viewport_edge = if forward {
            calendar.last_month()
        } else {
            calendar.month()
        };
        assert_eq!(viewport_edge, edge.first_of_month());
        assert!(!calendar.can_navigate_page(forward, false));
        assert_eq!(calendar.month_grids().len(), MONTHS);
        assert!(publish_calendar(&mut store, path, &calendar, &labels));
        let rows = store.get(path).unwrap().as_object().unwrap()["rows"]
            .as_list()
            .unwrap();
        assert_eq!(rows.len(), MONTHS * 6);
        let cells = rows
            .iter()
            .flat_map(|row| row.as_object().unwrap()["cells"].as_list().unwrap());
        let dates: Vec<_> = cells
            .map(|cell| {
                let value = &cell.as_object().unwrap()["date"];
                DateFormatSpec::ISO.parse(value.as_str().unwrap()).unwrap()
            })
            .collect();
        assert!(dates.len() <= MONTHS * 42);
        assert!(dates.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(
            if forward { dates.last() } else { dates.first() },
            Some(&edge)
        );
        assert_eq!(
            calendar
                .month_grids()
                .filter_map(|grid| grid.active_date())
                .collect::<Vec<_>>(),
            [edge]
        );

        let previous_start = calendar.month();
        let _ = calendar.navigate_months(if forward { -1 } else { 1 });
        assert_ne!(calendar.month(), previous_start);
        assert_eq!(calendar.month_grids().len(), MONTHS);
    }
}

#[test]
fn mounted_parts_publish_and_route_actions_through_a_live_accesskit_tree() {
    let labels = CalendarLocaleLabels {
        am: "Morning".into(),
        pm: "Afternoon".into(),
        ..Default::default()
    };
    let mut calendar = CalendarState::new(
        date(29),
        CalendarOptions {
            today: Some(date(29)),
            constraint: DateConstraint {
                filter: Some(DateFilter::Set([date(28)].into())),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    assert!(calendar.set_selection(CalendarSelection::Single(date(29))));
    let mut date = DatePickerState::new(calendar, DateFormatSpec::ISO);
    let mut time = TimePickerState::new(
        Time::new(13, 7, 5, 0).unwrap(),
        TimePickerOptions {
            format: TimeFormatSpec {
                hour_cycle: HourCycle::Hour12,
                show_seconds: true,
            },
            labels: labels.clone(),
            step_minutes: 5,
            slot_interval_minutes: NonZeroU16::new(60),
            ..Default::default()
        },
    )
    .unwrap();
    let mut store = DataStore::new();
    let calendar_path = store.path("datetime.calendar");
    let date_path = store.path("datetime.date");
    let time_path = store.path("datetime.time");
    assert!(publish_calendar(
        &mut store,
        calendar_path,
        date.calendar(),
        &labels
    ));
    assert!(publish_date_picker(&mut store, date_path, &date));
    assert!(publish_time_picker(&mut store, time_path, &time));
    let tags: Vec<_> = fret_base::CONTROL_TAGS
        .iter()
        .chain(DATETIME_TAGS)
        .copied()
        .collect();
    let mut tester = FretTester::mount_with_options(
        parse_blueprint(SKIN).unwrap(),
        "PickerSkin",
        (480.0, 450.0),
        &tags,
        store,
        MountOptions {
            track_changes: true,
            ..Default::default()
        },
    )
    .unwrap();
    let mut mounts = tester
        .with_mount(|tree, _, base, mount| {
            let root = |tag| {
                mount
                    .live_nodes()
                    .find(|&node| mount.tag(node) == Some(tag))
                    .unwrap()
            };
            assert!(base.control(root("base_button")).is_some());
            ["calendar", "date_picker", "time_picker"]
                .map(|tag| DateTimeMount::bind(tree, mount, root(tag)).unwrap())
        })
        .unwrap();
    let input = mounts[1].parts().part(PartId("input")).unwrap();
    let dialog = mounts[1].parts().part(PartId("dialog")).unwrap();
    let minute = mounts[2].time_segment_node(TimeSegment::Minute).unwrap();
    let meridiem = mounts[2].time_segment_node(TimeSegment::Meridiem).unwrap();
    let hour = mounts[2].time_segment_node(TimeSegment::Hour).unwrap();
    let grid = mounts[0].parts().part(PartId("grid")).unwrap();
    let next_month = mounts[0].parts().part(PartId("next_month")).unwrap();
    let project = |tester: &mut FretTester,
                   [calendar_mount, date_mount, time_mount]: &mut [DateTimeMount; 3],
                   date: &DatePickerState,
                   time: &TimePickerState| {
        publish_calendar(&mut tester.store, calendar_path, date.calendar(), &labels);
        publish_date_picker(&mut tester.store, date_path, date);
        publish_time_picker(&mut tester.store, time_path, time);
        tester
            .with_mount(|tree, store, base, mount| {
                base.flush_with_mount_deltas(tree, store, mount, |tree, _, mount, delta| {
                    calendar_mount.sync(tree, mount, delta);
                    date_mount.sync(tree, mount, delta);
                    time_mount.sync(tree, mount, delta);
                })
                .unwrap();
                assert!(calendar_mount.project_calendar(
                    tree,
                    store,
                    mount,
                    date.calendar(),
                    &labels
                ));
                assert!(date_mount.project_date_picker(tree, date));
                assert!(time_mount.project_time_picker(tree, time));
            })
            .unwrap();
    };
    project(&mut tester, &mut mounts, &date, &time);
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let [initial]: [_; 1] = updates(&mut tester, &mut bridge).try_into().unwrap();
    let mut live = Tree::new(initial, true);
    let combo = lookup(&bridge, &live, input);
    assert_eq!(combo.role(), Role::EditableComboBox);
    assert_eq!(combo.data().has_popup(), Some(HasPopup::Dialog));
    assert_eq!(combo.data().is_expanded(), Some(false));
    assert_eq!(combo.data().invalid(), None);
    assert!(mounts[1].bounds(&tester.tree, dialog).is_none());
    let expand = request(combo, Action::Expand, None);
    let action = widget(bridge.action(&mut tester.tree, expand));
    let opened = mounts[1].date_picker_action(&tester.tree, &mut date, action);
    assert!(opened.handled);
    assert_eq!(opened.edits().count(), 0);
    project(&mut tester, &mut mounts, &date, &time);
    apply(&mut tester, &mut bridge, &mut live);

    let combo = lookup(&bridge, &live, input);
    assert_eq!(combo.data().is_expanded(), Some(true));
    let popup = lookup(&bridge, &live, dialog);
    assert_eq!(popup.role(), Role::Dialog);
    let dialog_id = popup.locate().0;
    assert_eq!(combo.data().controls(), &[dialog_id]);
    let accessible_grid = lookup(&bridge, &live, grid);
    assert_eq!(accessible_grid.role(), Role::Grid);
    assert_eq!(accessible_grid.data().row_count(), Some(6));
    assert_eq!(accessible_grid.data().column_count(), Some(7));
    assert_eq!(accessible_grid.children().count(), 6);
    let row = accessible_grid.children().nth(4).unwrap();
    assert_eq!(row.role(), Role::Row);
    assert_eq!(row.data().row_index(), Some(4));
    let selected = row.children().nth(3).unwrap();
    let disabled = row.children().nth(2).unwrap();
    assert_eq!(selected.role(), Role::GridCell);
    assert_eq!(
        selected.label().as_deref(),
        Some("Thursday, February 29, 2024")
    );
    assert_eq!(selected.is_selected(), Some(true));
    assert_eq!(selected.data().aria_current(), Some(AriaCurrent::Date));
    assert_eq!(
        accessible_grid.data().active_descendant(),
        Some(selected.locate().0)
    );
    assert!(disabled.is_disabled());
    assert!(!disabled.data().supports_action(Action::Click));
    let selectable = row.children().nth(1).unwrap();
    assert_ne!(selectable.is_selected(), Some(true));
    let day_click = request(selectable, Action::Click, None);

    let edit_text = request(
        combo,
        Action::SetValue,
        Some(ActionData::Value("2025-02-29".into())),
    );
    let text_action = widget(bridge.action(&mut tester.tree, edit_text));
    assert_ne!(tester.tree.focused(), Some(input));
    let invalid = mounts[1].date_picker_action(&tester.tree, &mut date, text_action);
    assert!(invalid.handled);
    let [begin]: [_; 1] = invalid.edits().collect::<Vec<_>>().try_into().unwrap();
    assert_eq!(begin.phase, EditPhase::Begin);
    assert_eq!(date.edit_session().active_tx(), Some(begin.tx));
    assert!(
        date.handle_key(&KeyCode::Enter, Modifiers::default())
            .edits()
            .next()
            .is_none()
    );
    project(&mut tester, &mut mounts, &date, &time);
    apply(&mut tester, &mut bridge, &mut live);
    let combo = lookup(&bridge, &live, input);
    assert_eq!(combo.data().invalid(), Some(Invalid::True));
    assert_eq!(combo.value().as_deref(), Some("2025-02-29"));

    let day_action = widget(bridge.action(&mut tester.tree, day_click.clone()));
    let calendar_mount = &mounts[0];
    let target = tester
        .with_mount(|tree, store, _, mount| {
            calendar_mount.calendar_action(tree, store, mount, day_action)
        })
        .unwrap()
        .unwrap();
    assert_eq!(target, CalendarTarget::Day(Date::new(2024, 2, 27).unwrap()));
    let bounds = calendar_mount
        .bounds(&tester.tree, day_action.target)
        .unwrap();
    let point = [
        bounds.x + bounds.width / 2.0,
        bounds.y + bounds.height / 2.0,
    ];
    assert_eq!(
        calendar_mount.part_at(&tester.tree, tester.root(), point),
        Some(day_action.target)
    );
    let commit = target.activate_picker(&mut date);
    let mut edits = commit.edits();
    let edit = edits.next().unwrap();
    assert_eq!((edit.tx, edit.phase), (begin.tx, EditPhase::Commit));
    assert!(edits.next().is_none());
    project(&mut tester, &mut mounts, &date, &time);
    apply(&mut tester, &mut bridge, &mut live);
    assert_eq!(
        lookup(&bridge, &live, input).data().is_expanded(),
        Some(false)
    );
    assert_eq!(lookup(&bridge, &live, input).data().invalid(), None);
    assert!(
        live.state()
            .node_by_tree_local_id(dialog_id, TreeId::ROOT)
            .is_none()
    );

    let hour = lookup(&bridge, &live, hour);
    assert_eq!(hour.role(), Role::SpinButton);
    assert_eq!(hour.label().as_deref(), Some("Start hour"));
    assert_eq!(hour.data().min_numeric_value(), Some(1.0));
    assert_eq!(hour.data().max_numeric_value(), Some(12.0));
    let segment = lookup(&bridge, &live, minute);
    assert_eq!(segment.role(), Role::SpinButton);
    assert_eq!(segment.data().numeric_value(), Some(7.0));
    assert_eq!(segment.data().min_numeric_value(), Some(0.0));
    assert_eq!(segment.data().max_numeric_value(), Some(59.0));
    assert_eq!(segment.data().numeric_value_step(), Some(5.0));
    assert_eq!(segment.value().as_deref(), Some("07"));
    assert_eq!(
        lookup(&bridge, &live, meridiem).value().as_deref(),
        Some("Afternoon")
    );
    let increment = request(segment, Action::Increment, None);
    let step = widget(bridge.action(&mut tester.tree, increment));
    assert!(
        mounts[2]
            .time_picker_action(&tester.tree, &mut time, step)
            .handled
    );
    project(&mut tester, &mut mounts, &date, &time);
    apply(&mut tester, &mut bridge, &mut live);
    assert_eq!(
        lookup(&bridge, &live, minute).data().numeric_value(),
        Some(12.0)
    );

    date.set_today(None);
    date.handle_key(
        &KeyCode::Arrow(NavDirection::Down),
        Modifiers {
            alt: true,
            ..Default::default()
        },
    );
    project(&mut tester, &mut mounts, &date, &time);
    apply(&mut tester, &mut bridge, &mut live);
    assert_ne!(lookup(&bridge, &live, dialog).locate().0, dialog_id);
    assert!(matches!(
        bridge.action(&mut tester.tree, day_click),
        ActionResult::Ignored
    ));
    assert_eq!(
        lookup(&bridge, &live, day_action.target).is_selected(),
        Some(true)
    );
    let accessible_grid = lookup(&bridge, &live, grid);
    assert!(
        accessible_grid
            .children()
            .flat_map(|row| row.children())
            .all(|cell| cell.data().aria_current().is_none())
    );

    assert!(tester.tree.set_focus_in(tester.root(), grid));
    let stroke = KeyStroke {
        key: KeyCode::Arrow(NavDirection::Left),
        modifiers: Modifiers::default(),
        physical_key: None,
    };
    let response = tester.dispatch_raw(InputEvent::KeyDown {
        stroke: stroke.clone(),
        repeat: false,
    });
    assert_eq!(response.target, Some(grid));
    assert!(
        date.handle_calendar_key(&stroke.key, stroke.modifiers, true)
            .handled
    );
    assert_eq!(
        date.calendar().focused_date(),
        Date::new(2024, 2, 29).unwrap()
    );
    project(&mut tester, &mut mounts, &date, &time);
    apply(&mut tester, &mut bridge, &mut live);
    let focus = live.state().focus().unwrap();
    assert_eq!(focus.role(), Role::GridCell);
    assert_eq!(
        focus.label().as_deref(),
        Some("Thursday, February 29, 2024")
    );

    let button = lookup(&bridge, &live, next_month);
    assert_eq!(button.role(), Role::Button);
    let next = widget(bridge.action(&mut tester.tree, request(button, Action::Click, None)));
    let target = tester
        .with_mount(|tree, store, _, mount| mounts[0].calendar_action(tree, store, mount, next))
        .unwrap()
        .unwrap();
    assert_eq!(
        target,
        CalendarTarget::Page {
            forward: true,
            larger: false
        }
    );
    assert!(target.activate_picker(&mut date).handled);
    project(&mut tester, &mut mounts, &date, &time);
    apply(&mut tester, &mut bridge, &mut live);
    assert_eq!(
        lookup(&bridge, &live, grid).label().as_deref(),
        Some("March 2024")
    );
    assert!(
        tester
            .with_mount(
                |tree, store, _, mount| mounts[0].calendar_action(tree, store, mount, day_action)
            )
            .unwrap()
            .is_none()
    );

    let calendar = CalendarState::new(
        Date::new(2024, 1, 15).unwrap(),
        CalendarOptions {
            constraint: DateConstraint {
                min_date: Some(Date::new(2024, 3, 1).unwrap()),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    let mut blocked = DatePickerState::new(calendar, DateFormatSpec::ISO);
    blocked.open_calendar();
    project(&mut tester, &mut mounts, &blocked, &time);
    apply(&mut tester, &mut bridge, &mut live);
    assert_eq!(
        lookup(&bridge, &live, grid).data().active_descendant(),
        None
    );
    let confirm = blocked.handle_calendar_key(&KeyCode::Enter, Modifiers::default(), false);
    assert!(confirm.handled);
    assert_eq!(confirm.edits().count(), 0);
    assert!(blocked.is_open());

    let anchor = self::date(27);
    let endpoint = self::date(25);
    let calendar = CalendarState::new(
        anchor,
        CalendarOptions {
            selection_mode: CalendarSelectionMode::Range,
            constraint: DateConstraint {
                min_span: Some(2),
                filter: Some(DateFilter::Set([self::date(29)].into())),
                exclude_disabled: true,
                ..Default::default()
            },
            ..Default::default()
        },
    );
    let mut range = DatePickerState::new(calendar, DateFormatSpec::ISO);
    range.open_calendar();
    range.click_date(anchor);
    project(&mut tester, &mut mounts, &range, &time);
    apply(&mut tester, &mut bridge, &mut live);
    let crossed = lookup(&bridge, &live, grid)
        .children()
        .flat_map(|row| row.children())
        .find(|cell| cell.label().as_deref() == Some("Friday, March 1, 2024"))
        .unwrap();
    assert!(crossed.is_disabled());
    assert!(!crossed.data().supports_action(Action::Click));
    let (id, tree_id) = crossed.locate();
    let mounted_target = bridge.published_node(tree_id, id).unwrap();
    assert!(
        tester
            .with_mount(|tree, store, _, mount| {
                mounts[0].calendar_target(tree, store, mount, mounted_target)
            })
            .unwrap()
            .is_none()
    );
    let crossed_request = request(crossed, Action::Click, None);
    assert!(matches!(
        bridge.action(&mut tester.tree, crossed_request),
        ActionResult::Ignored
    ));

    assert!(tester.tree.set_focus_in(tester.root(), grid));
    let dispatch_grid_key = |tester: &mut FretTester, picker: &mut DatePickerState, key| {
        let stroke = KeyStroke::logical(key, Modifiers::default());
        let response = tester.dispatch_raw(InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: false,
        });
        assert_eq!(response.target, Some(grid));
        assert!(response.consumed);
        let update = picker.handle_calendar_key(&stroke.key, stroke.modifiers, false);
        tester.dispatch_raw(InputEvent::KeyUp { stroke });
        assert!(update.handled);
        update
    };
    let moved = dispatch_grid_key(&mut tester, &mut range, KeyCode::Arrow(NavDirection::Left));
    assert_eq!(moved.edits().count(), 0);
    assert_eq!(range.calendar().focused_date(), endpoint);
    assert_eq!(
        range.calendar().selection(),
        CalendarSelection::RangePending(anchor)
    );
    project(&mut tester, &mut mounts, &range, &time);
    apply(&mut tester, &mut bridge, &mut live);

    let active = live.state().focus().unwrap();
    let (active_id, active_tree) = active.locate();
    assert_eq!(
        lookup(&bridge, &live, grid).data().active_descendant(),
        Some(active_id)
    );
    assert_eq!(active.role(), Role::GridCell);
    assert_eq!(active.label().as_deref(), Some("Sunday, February 25, 2024"));
    assert!(!active.is_disabled());
    assert!(active.data().supports_action(Action::Click));
    let active_node = bridge.published_node(active_tree, active_id).unwrap();
    assert_eq!(
        tester.tree.state_attr(active_node, "data-focused"),
        Some("true")
    );
    assert_eq!(
        tester.tree.state_attr(active_node, "data-preview"),
        Some("true")
    );

    let confirmed = dispatch_grid_key(&mut tester, &mut range, KeyCode::Enter);
    let expected = CalendarSelection::Range(DateRange::new(anchor, endpoint));
    let commit = confirmed.edits().next().unwrap();
    assert_eq!((commit.phase, commit.value), (EditPhase::Commit, expected));
    assert_eq!(range.value(), expected);
    assert!(!range.is_open());
}

#[test]
fn wrapped_editor_keeps_core_preedit_and_commits_the_raw_draft() {
    let skin = r#"@fret(1)
component Editor() wraps headless::DatePicker {
    col {
        col {
            text("Start date", selectable: false)
            text_input(w: 160px, h: 24px) as part input
        }
        col as part dialog { text("Choose a date", selectable: false) }
    }
}
export component Wrapped() {
    row { Editor() }
}
"#;
    let mut calendar = CalendarState::new(date(20), CalendarOptions::default());
    calendar.set_selection(CalendarSelection::Single(date(20)));
    let mut picker = DatePickerState::new(calendar, DateFormatSpec::ISO);
    let mut tester = FretTester::mount(
        parse_blueprint(skin).unwrap(),
        "Wrapped",
        (320.0, 120.0),
        DATETIME_TAGS,
    )
    .unwrap();
    let mut date_mount = tester
        .with_mount(|tree, _, _, mount| {
            let root = mount
                .live_nodes()
                .find(|&node| mount.tag(node) == Some("date_picker"))
                .unwrap();
            DateTimeMount::bind(tree, mount, root).unwrap()
        })
        .unwrap();
    let input = date_mount.parts().part(PartId("input")).unwrap();
    assert!(date_mount.project_date_picker(&mut tester.tree, &picker));
    tester.pump(Duration::ZERO).unwrap();
    assert!(tester.tree.set_focus_in(tester.root(), input));
    let stroke = KeyStroke {
        key: KeyCode::Arrow(NavDirection::Down),
        modifiers: Modifiers {
            alt: true,
            ..Default::default()
        },
        physical_key: None,
    };
    let open = tester.dispatch_raw(InputEvent::KeyDown {
        stroke: stroke.clone(),
        repeat: false,
    });
    assert_eq!(open.target, Some(input));
    let opened = picker.handle_key(&stroke.key, stroke.modifiers);
    assert!(opened.handled);
    assert_eq!(opened.edits().count(), 0);
    assert!(picker.is_open());
    let begin = picker.input("2024-02-").edits().next().unwrap();
    assert_eq!(begin.phase, EditPhase::Begin);
    assert!(tester.tree.set_text_selection_utf16(input, [0, 10]));
    let preedit = tester.dispatch_raw(InputEvent::ImePreedit {
        text: "２０２４-2".into(),
        selection_utf16: None,
    });
    assert!(preedit.consumed);
    assert_eq!(preedit.verdict, InputRoutingVerdict::Ime);
    picker.begin_composition();
    picker.input(date_mount.editor_text(&tester.tree).unwrap());
    let marked = tester.tree.marked_range_utf16(input).unwrap();
    let revision = tester.tree.text_edit(input).unwrap().doc_revision();
    let external = CalendarSelection::Single(date(24));
    let cancel = picker
        .sync_external(external)
        .unwrap()
        .edits()
        .next()
        .unwrap();
    assert_eq!((cancel.tx, cancel.phase), (begin.tx, EditPhase::Cancel));
    assert!(date_mount.project_date_picker(&mut tester.tree, &picker));
    assert_eq!(date_mount.editor_text(&tester.tree), Some("２０２４-2"));
    assert_eq!(tester.tree.marked_range_utf16(input), Some(marked));
    assert_eq!(
        tester.tree.text_edit(input).unwrap().doc_revision(),
        revision
    );
    let enter = KeyStroke {
        key: KeyCode::Enter,
        modifiers: Modifiers::default(),
        physical_key: None,
    };
    let ime_confirm = tester.dispatch_raw(InputEvent::KeyDown {
        stroke: enter.clone(),
        repeat: false,
    });
    assert!(ime_confirm.ime_owned);
    assert!(!picker.handle_key(&enter.key, enter.modifiers).handled);
    assert!(
        tester
            .dispatch_raw(InputEvent::TextCommit("2024-2-27".into()))
            .consumed
    );
    tester.dispatch_raw(InputEvent::KeyUp {
        stroke: enter.clone(),
    });
    let composition = picker.commit_composition(date_mount.editor_text(&tester.tree).unwrap());
    assert_eq!(composition.edits().next().unwrap().baseline, external);
    assert!(date_mount.project_date_picker(&mut tester.tree, &picker));
    assert_eq!(date_mount.editor_text(&tester.tree), Some("2024-2-27"));
    assert_eq!(
        tester
            .dispatch_raw(InputEvent::KeyDown {
                stroke: enter.clone(),
                repeat: false
            })
            .target,
        Some(input)
    );
    let commit = picker
        .handle_key(&enter.key, enter.modifiers)
        .edits()
        .next()
        .unwrap();
    assert_eq!(
        (commit.phase, commit.value),
        (EditPhase::Commit, CalendarSelection::Single(date(27)))
    );
    assert!(date_mount.project_date_picker(&mut tester.tree, &picker));
    assert!(tester.tree.marked_range_utf16(input).is_none());
    assert_eq!(date_mount.editor_text(&tester.tree), Some("2024-02-27"));
    let dialog = date_mount.parts().part(PartId("dialog")).unwrap();
    assert!(!tester.tree.is_available(dialog));
    date_mount.detach(&mut tester.tree);
    assert!(tester.tree.is_available(dialog));
}

#[test]
fn mounted_pickers_settle_atomic_semantic_edits_and_ignore_old_bindings() {
    let skin = r#"@fret(1)
component DateEditor() wraps headless::DatePicker {
    col { text_input(w: 160px, h: 24px) as part input }
}
component TimeEditor() wraps headless::TimePicker {
    col {
        frame(w: 40px, h: 24px) as part hour
        frame(w: 40px, h: 24px) as part minute
    }
}
export component Pickers() {
    col {
        DateEditor()
        TimeEditor()
    }
}
"#;
    let mut tester = FretTester::mount(
        parse_blueprint(skin).unwrap(),
        "Pickers",
        (320.0, 120.0),
        DATETIME_TAGS,
    )
    .unwrap();
    let [date_mount, mut time_mount] = tester
        .with_mount(|tree, _, _, mount| {
            ["date_picker", "time_picker"].map(|tag| {
                let root = mount
                    .live_nodes()
                    .find(|&node| mount.tag(node) == Some(tag))
                    .unwrap();
                DateTimeMount::bind(tree, mount, root).unwrap()
            })
        })
        .unwrap();
    let input = date_mount.parts().part(PartId("input")).unwrap();
    let minute = time_mount.time_segment_node(TimeSegment::Minute).unwrap();
    let selection = |day| CalendarSelection::Single(date(day));
    let clock = |minute| Time::new(13, minute, 0, 0).unwrap();
    let mut calendar = CalendarState::new(date(20), CalendarOptions::default());
    assert!(calendar.set_selection(selection(20)));
    let mut date_picker = DatePickerState::new(calendar, DateFormatSpec::ISO);
    let mut time_picker = TimePickerState::new(clock(7), TimePickerOptions::default()).unwrap();
    assert!(
        date_mount
            .bind_date_picker_edits(&tester.tree, &mut date_picker)
            .is_some()
    );
    assert!(
        time_mount
            .bind_time_picker_edits(&tester.tree, &mut time_picker)
            .is_some()
    );
    assert!(date_mount.project_date_picker(&mut tester.tree, &date_picker));
    assert!(time_mount.project_time_picker(&mut tester.tree, &time_picker));
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let [initial]: [_; 1] = updates(&mut tester, &mut bridge).try_into().unwrap();
    let mut live = Tree::new(initial, true);
    let rejection = WriteOutcome::Rejected(WriteRejection {
        code: "rejected".into(),
        message: "The host declined the change.".into(),
    });

    let set_date = |tester: &mut FretTester,
                    picker: &mut DatePickerState,
                    bridge: &Accessibility,
                    live: &Tree,
                    draft: &str| {
        let set = request(
            lookup(bridge, live, input),
            Action::SetValue,
            Some(ActionData::Value(draft.into())),
        );
        let action = widget(bridge.action(&mut tester.tree, set));
        date_mount.date_picker_action(&tester.tree, picker, action)
    };
    assert_ne!(tester.tree.focused(), Some(input));
    let invalid = set_date(&mut tester, &mut date_picker, &bridge, &live, "2025-02-29");
    assert!(invalid.handled);
    assert_eq!(invalid.edits().count(), 0);
    assert!(!date_picker.edit_session().is_active());
    assert!(date_mount.project_date_picker(&mut tester.tree, &date_picker));
    apply(&mut tester, &mut bridge, &mut live);
    let first = atomic_commit(set_date(
        &mut tester,
        &mut date_picker,
        &bridge,
        &live,
        "2024-02-22",
    ));
    assert_eq!(first.baseline, selection(20));
    assert_eq!(first.value, selection(22));
    assert_eq!(date_picker.value(), selection(20));
    assert_eq!(date_picker.draft(), "2024-02-22");
    assert!(!date_picker.edit_session().is_active());
    let root = tester.root();
    assert!(tester.tree.set_focus_in(root, input));
    assert!(date_mount.project_date_picker(&mut tester.tree, &date_picker));
    apply(&mut tester, &mut bridge, &mut live);
    let newer = set_date(&mut tester, &mut date_picker, &bridge, &live, " 2024-2-24 ");
    assert_eq!(
        newer.edits().map(|edit| edit.phase).collect::<Vec<_>>(),
        [EditPhase::Begin, EditPhase::Live]
    );
    assert!(
        date_mount
            .settle_date_picker(
                &tester.tree,
                &mut date_picker,
                first.key.unwrap(),
                rejection.clone()
            )
            .unwrap()
    );
    assert!(
        !date_mount
            .settle_date_picker(
                &tester.tree,
                &mut date_picker,
                first.key.unwrap(),
                rejection
            )
            .unwrap()
    );
    assert_eq!(date_picker.draft(), " 2024-2-24 ");
    assert!(date_picker.edit_session().is_active());
    let newer = date_picker.commit().edits().next().unwrap();
    assert!(
        date_mount
            .observe_date_picker(&tester.tree, &mut date_picker, selection(23), 2)
            .unwrap()
    );
    assert_eq!(date_picker.draft(), "2024-02-24");
    assert!(
        date_mount
            .settle_date_picker(
                &tester.tree,
                &mut date_picker,
                newer.key.unwrap(),
                WriteOutcome::Accepted {
                    canonical: selection(25),
                    revision: 3,
                }
            )
            .unwrap()
    );
    assert_eq!(date_picker.value(), selection(25));
    assert_eq!(date_picker.draft(), "2024-02-25");

    assert_ne!(tester.tree.focused(), Some(minute));
    let mut edits = Vec::new();
    for (action, data, result) in [
        (Action::Increment, None, clock(8)),
        (Action::Decrement, None, clock(7)),
        (
            Action::SetValue,
            Some(ActionData::NumericValue(24.0)),
            clock(24),
        ),
    ] {
        let request = request(lookup(&bridge, &live, minute), action, data);
        let action = widget(bridge.action(&mut tester.tree, request));
        let edit =
            atomic_commit(time_mount.time_picker_action(&tester.tree, &mut time_picker, action));
        assert_eq!(edit.value, result);
        assert_eq!(time_picker.displayed(), result);
        assert_eq!(time_picker.value(), clock(7));
        assert!(!time_picker.edit_session().is_active());
        edits.push(edit.key.unwrap());
        assert!(time_mount.project_time_picker(&mut tester.tree, &time_picker));
        apply(&mut tester, &mut bridge, &mut live);
    }
    assert!(time_mount.observe_time_picker(&tester.tree, &mut time_picker, clock(30), 12));
    assert_eq!(time_picker.displayed(), clock(24));
    assert!(time_mount.settle_time_picker(
        &tester.tree,
        &mut time_picker,
        edits[2],
        WriteOutcome::Accepted {
            canonical: clock(25),
            revision: 11,
        }
    ));
    assert!(time_mount.settle_time_picker(
        &tester.tree,
        &mut time_picker,
        edits[0],
        WriteOutcome::Conflict {
            current: clock(9),
            revision: 10,
        }
    ));
    assert_eq!(time_picker.value(), clock(30));
    assert_eq!(time_picker.displayed(), clock(30));

    time_picker.step(true);
    assert!(time_picker.edit_session().is_active());
    let reset_tx = time_picker.edit_session().active_tx().unwrap();
    tester
        .with_mount(|tree, _, _, mount| {
            let delta = MountDelta {
                sessions_reset: vec![minute],
                ..Default::default()
            };
            assert!(time_mount.sync(tree, mount, &delta));
        })
        .unwrap();
    let reject = WriteOutcome::Rejected(WriteRejection {
        code: "stale".into(),
        message: "Stale binding.".into(),
    });
    assert!(!time_mount.settle_time_picker(
        &tester.tree,
        &mut time_picker,
        edits[1],
        reject.clone()
    ));
    let cancel = time_mount
        .bind_time_picker_edits(&tester.tree, &mut time_picker)
        .unwrap();
    let cancelled = cancel.edits().next().unwrap();
    assert_eq!(
        (cancelled.tx, cancelled.phase),
        (reset_tx, EditPhase::Cancel)
    );
    assert!(!time_mount.settle_time_picker(&tester.tree, &mut time_picker, edits[1], reject));
    assert_eq!(time_picker.displayed(), clock(30));
    assert!(time_mount.observe_time_picker(&tester.tree, &mut time_picker, clock(35), 1));
    assert_eq!(time_picker.value(), clock(35));
}

fn atomic_commit<T: Copy + std::fmt::Debug + PartialEq>(
    update: PickerUpdate<T>,
) -> fret_datetime::PickerEdit<T> {
    assert!(update.handled);
    let [begin, commit]: [_; 2] = update.edits().collect::<Vec<_>>().try_into().unwrap();
    assert_eq!(
        (begin.phase, commit.phase),
        (EditPhase::Begin, EditPhase::Commit)
    );
    assert_eq!(begin.tx, commit.tx);
    assert_eq!(begin.key, commit.key);
    assert_eq!(begin.baseline, commit.baseline);
    commit
}

#[test]
fn date_picker_browsing_preserves_pending_commit_ownership() {
    let source = r#"@fret(1)
export component Picker() wraps headless::DatePicker {
    col { text_input as part input }
}
"#;
    let mut tester = FretTester::mount(
        parse_blueprint(source).unwrap(),
        "Picker",
        (300.0, 160.0),
        DATETIME_TAGS,
    )
    .unwrap();
    let mounted = tester
        .with_mount(|tree, _, _, mount| {
            let node = mount
                .live_nodes()
                .find(|&node| mount.tag(node) == Some("date_picker"))
                .unwrap();
            DateTimeMount::bind(tree, mount, node).unwrap()
        })
        .unwrap();
    let baseline = CalendarSelection::Single(date(20));
    let pending = CalendarSelection::Single(date(22));
    let mut calendar = CalendarState::new(date(20), CalendarOptions::default());
    assert!(calendar.set_selection(baseline));
    let mut picker = DatePickerState::new(calendar, DateFormatSpec::ISO);
    assert!(
        mounted
            .bind_date_picker_edits(&tester.tree, &mut picker)
            .is_some()
    );
    assert_eq!(picker.open_calendar().edits().count(), 0);
    let commit = atomic_commit(picker.click_date(date(22)));
    assert_eq!((commit.baseline, commit.value), (baseline, pending));
    assert!(!picker.is_open());
    assert_eq!(picker.open_calendar().edits().count(), 0);
    assert_eq!(
        picker
            .handle_calendar_key(&KeyCode::PageDown, Modifiers::default(), false)
            .edits()
            .count(),
        0
    );
    let browsed = picker.calendar().month();
    assert_ne!(browsed, date(22).first_of_month());
    assert_eq!(picker.calendar().selection(), pending);
    assert!(
        mounted
            .settle_date_picker(
                &tester.tree,
                &mut picker,
                commit.key.unwrap(),
                WriteOutcome::Rejected(WriteRejection {
                    code: "rejected".into(),
                    message: "Date no longer available".into(),
                })
            )
            .unwrap()
    );
    assert_eq!(picker.calendar().month(), browsed);
    assert_eq!(picker.calendar().selection(), baseline);
    assert_eq!(picker.draft(), "2024-02-20");
    assert!(!picker.edit_session().is_active());
    assert_eq!(
        picker
            .handle_key(&KeyCode::Enter, Modifiers::default())
            .edits()
            .count(),
        0
    );
    assert_eq!(picker.blur().edits().count(), 0);
    assert_eq!(picker.value(), baseline);
}

#[test]
fn mounted_calendar_reveals_keyboard_focus_once_and_names_each_page_step() {
    let labels = CalendarLocaleLabels::default();
    let mut calendar = CalendarState::new(date(1), CalendarOptions::default());
    let mut store = DataStore::new();
    let path = store.path("datetime.calendar");
    assert!(publish_calendar(&mut store, path, &calendar, &labels));
    let skin = SKIN.replacen(
        "col as part grid",
        "scroll_view(axis: .y, h: 48px) as part grid",
        1,
    );
    let mut tester = FretTester::mount_with_options(
        parse_blueprint(&skin).unwrap(),
        "CalendarSkin",
        (480.0, 450.0),
        DATETIME_TAGS,
        store,
        MountOptions {
            track_changes: true,
            ..Default::default()
        },
    )
    .unwrap();
    let mut mounted = tester
        .with_mount(|tree, _, _, mount| {
            let node = mount
                .live_nodes()
                .find(|&node| mount.tag(node) == Some("calendar"))
                .unwrap();
            DateTimeMount::bind(tree, mount, node).unwrap()
        })
        .unwrap();
    let grid = mounted.parts().part(PartId("grid")).unwrap();
    let prev = mounted.parts().part(PartId("previous_month")).unwrap();
    let next = mounted.parts().part(PartId("next_month")).unwrap();
    let project =
        |tester: &mut FretTester, mounted: &mut DateTimeMount, calendar: &CalendarState| {
            publish_calendar(&mut tester.store, path, calendar, &labels);
            tester
                .with_mount(|tree, store, base, mount| {
                    base.flush_with_mount_deltas(tree, store, mount, |tree, _, mount, delta| {
                        mounted.sync(tree, mount, delta);
                    })
                    .unwrap();
                    assert!(mounted.project_calendar(tree, store, mount, calendar, &labels));
                })
                .unwrap();
            tester.pump(Duration::ZERO).unwrap();
        };
    project(&mut tester, &mut mounted, &calendar);
    assert!(tester.tree.set_focus_in(tester.root(), grid));
    let active =
        |tree: &fret_core::UiTree| tree.semantic_node(grid).unwrap().active_descendant.unwrap();
    let first = active(&tester.tree);
    assert!(tester.tree.set_scroll_offset(grid, [0.0, 72.0]));
    project(&mut tester, &mut mounted, &calendar);
    assert_eq!(tester.tree.scroll_offset(grid)[1], 72.0);
    calendar.handle_key(
        &KeyCode::Arrow(NavDirection::Right),
        Modifiers::default(),
        false,
    );
    project(&mut tester, &mut mounted, &calendar);
    project(&mut tester, &mut mounted, &calendar);
    assert_ne!(active(&tester.tree), first);
    assert!(tester.tree.scroll_offset(grid)[1] < 72.0);
    assert_eq!(tester.tree.focused(), Some(grid));
    assert!(tester.tree.set_scroll_offset(grid, [0.0, 72.0]));
    project(&mut tester, &mut mounted, &calendar);
    assert_eq!(tester.tree.scroll_offset(grid)[1], 72.0);
    for (view, previous, following) in [
        (CalendarView::Day, "Previous month", "Next month"),
        (CalendarView::Month, "Previous year", "Next year"),
        (CalendarView::Year, "Previous decade", "Next decade"),
    ] {
        calendar.set_view(view);
        project(&mut tester, &mut mounted, &calendar);
        for (node, label) in [(prev, previous), (next, following)] {
            assert_eq!(
                tester.tree.semantic_node(node).unwrap().label.as_deref(),
                Some(label)
            );
        }
    }
}

#[test]
fn controlled_date_picker_waits_for_open_and_dismissal_receipts() {
    let source = r#"@fret(1)
extern readonly popup_open: Bool = "datetime.open"
export component Picker() wraps headless::DatePicker {
    col {
        text_input(w: 100px, h: 24px) as part input
        frame(w: 120px, h: 48px, bg: #405060, visible: popup_open) as part dialog
    }
}
"#;
    for (kind, outside_reason) in [
        (LayerKind::Popover, DismissReason::PointerDownOutside),
        (LayerKind::Modal, DismissReason::Backdrop),
    ] {
        let mut store = DataStore::new();
        let open = store.path("datetime.open");
        assert!(store.set(open, false.into()));
        let mut tester = FretTester::mount_with_store(
            parse_blueprint(source).unwrap(),
            "Picker",
            (300.0, 160.0),
            DATETIME_TAGS,
            store,
        )
        .unwrap();
        let mounted = tester
            .with_mount(|tree, _, _, mount| {
                let node = mount
                    .live_nodes()
                    .find(|&node| mount.tag(node) == Some("date_picker"))
                    .unwrap();
                DateTimeMount::bind(tree, mount, node).unwrap()
            })
            .unwrap();
        let input = mounted.parts().part(PartId("input")).unwrap();
        let dialog = mounted.parts().part(PartId("dialog")).unwrap();
        let mut picker = DatePickerState::new(
            CalendarState::new(date(20), CalendarOptions::default()),
            DateFormatSpec::ISO,
        );
        assert!(mounted.bind_date_picker_open(&tester.tree, &mut picker));
        let root = tester.root();
        for (reason, accepted) in [(DismissReason::Escape, false), (outside_reason, true)] {
            if !picker.is_open() {
                assert_eq!(picker.open_calendar().edits().count(), 0);
                let stale = picker.open_request().unwrap();
                assert!(stale.open());
                assert!(!picker.is_open());
                assert!(
                    mounted
                        .settle_date_picker_open(&tester.tree, &mut picker, stale, false)
                        .is_some()
                );
                assert!(!picker.is_open());
                picker.open_calendar();
                let request = picker.open_request().unwrap();
                assert!(
                    mounted
                        .settle_date_picker_open(&tester.tree, &mut picker, stale, true)
                        .is_none()
                );
                assert!(
                    mounted
                        .settle_date_picker_open(&tester.tree, &mut picker, request, true)
                        .is_some()
                );
                assert!(tester.store.set(open, true.into()));
                assert!(tester.tree.set_focus_in(root, input));
                tester.pump(Duration::ZERO).unwrap();
                tester
                    .tree
                    .open_layer(
                        root,
                        Layer::new(dialog, kind).with(|layer| {
                            layer.anchor = Some(input);
                            layer.placement = Some(Placement::default());
                            layer.dismiss_on_escape = true;
                            layer.dismiss_on_backdrop = true;
                            layer.dismiss_on_blur = true;
                            layer.hide_on_close = true;
                        }),
                    )
                    .unwrap();
                assert!(mounted.project_date_picker(&mut tester.tree, &picker));
                tester.pump(Duration::ZERO).unwrap();
            }
            let opening = tester.tree.layer_open_generation(dialog).unwrap();
            if reason == DismissReason::Escape {
                if kind == LayerKind::Popover {
                    tester.dispatch_raw(InputEvent::WindowFocus(false));
                    let [blur]: [_; 1] = tester
                        .tree
                        .drain_dismiss_attempts()
                        .collect::<Vec<_>>()
                        .try_into()
                        .unwrap();
                    assert_eq!(blur.reason, DismissReason::Blur);
                    assert!(
                        mounted
                            .settle_date_picker_dismissal(
                                &mut tester.tree,
                                &mut picker,
                                blur,
                                false
                            )
                            .is_some()
                    );
                    assert_eq!(tester.tree.layer_open_generation(dialog), Some(opening));
                    tester.dispatch_raw(InputEvent::WindowFocus(true));
                    assert!(tester.tree.set_focus_in(root, input));
                }
                let stroke = KeyStroke::logical(KeyCode::Escape, Modifiers::default());
                tester.dispatch_raw(InputEvent::KeyDown {
                    stroke: stroke.clone(),
                    repeat: false,
                });
                picker.handle_key(&stroke.key, stroke.modifiers);
                tester.dispatch_raw(InputEvent::KeyUp { stroke });
            } else {
                let id = PointerId::Mouse;
                let point = [285.0, 145.0];
                let button = PointerButton::Primary;
                tester.dispatch_raw(InputEvent::PointerDown { id, point, button });
                tester.dispatch_raw(InputEvent::PointerUp { id, point, button });
            }
            picker.blur();
            assert!(picker.is_open());
            assert_eq!(tester.tree.layer_open_generation(dialog), Some(opening));
            let [attempt]: [_; 1] = tester
                .tree
                .drain_dismiss_attempts()
                .collect::<Vec<_>>()
                .try_into()
                .unwrap();
            assert!(attempt.reason == reason);
            assert!(
                mounted
                    .settle_date_picker_dismissal(&mut tester.tree, &mut picker, attempt, accepted)
                    .is_some()
            );
            assert_eq!(picker.is_open(), !accepted);
            assert_eq!(
                tester.tree.layer_open_generation(dialog),
                (!accepted).then_some(opening)
            );
            assert!(
                mounted
                    .settle_date_picker_dismissal(&mut tester.tree, &mut picker, attempt, true)
                    .is_none()
            );
            if accepted {
                assert!(tester.store.set(open, false.into()));
                assert!(mounted.project_date_picker(&mut tester.tree, &picker));
                tester.pump(Duration::ZERO).unwrap();
                assert!(!tester.tree.layers().contains(dialog));
            }
        }
    }
}

fn segment_edge<T: Copy>(
    tester: &mut FretTester,
    segment: NodeId,
    key: KeyCode,
    edit: impl FnOnce(&fret_core::UiTree, &KeyStroke) -> PickerUpdate<T>,
) -> PickerUpdate<T> {
    assert_eq!(tester.tree.focused(), Some(segment));
    let stroke = KeyStroke::logical(key, Modifiers::default());
    let response = tester.dispatch_raw(InputEvent::KeyDown {
        stroke: stroke.clone(),
        repeat: false,
    });
    assert_eq!(response.target, Some(segment));
    assert!(response.consumed);
    assert_eq!(tester.tree.input_control_key(), Some(segment));
    let update = edit(&tester.tree, &stroke);
    assert!(update.handled);
    tester.dispatch_raw(InputEvent::KeyUp { stroke });
    assert_eq!(tester.tree.focused(), Some(segment));
    update
}

#[test]
fn date_field_keeps_an_inflight_edit_when_an_auxiliary_error_part_changes() {
    let skin = r#"@fret(1)
extern readonly errors: List<String> = "datetime.errors"
export component Field() wraps headless::DateField {
    col {
        frame(w: 40px, h: 24px) as part date_day
        frame(w: 40px, h: 24px) as part month
        frame(w: 40px, h: 24px) as part year
        for message in errors key message {
            text(message, a11y_role: .alert) as part error
        }
    }
}
"#;
    let mut store = DataStore::new();
    let errors = store.path("datetime.errors");
    assert!(store.set(errors, Vec::<UiValue>::new().into()));
    let mut ui = FretTester::mount_with_options(
        parse_blueprint(skin).unwrap(),
        "Field",
        (180.0, 80.0),
        DATETIME_TAGS,
        store,
        MountOptions {
            track_changes: true,
            ..Default::default()
        },
    )
    .unwrap();
    let mut mounted = ui
        .with_mount(|tree, _, _, mount| {
            let root = mount
                .live_nodes()
                .find(|&node| mount.tag(node) == Some("date_field"))
                .unwrap();
            DateTimeMount::bind(tree, mount, root).unwrap()
        })
        .unwrap();
    let today = date(20);
    let mut field = DateFieldState::new(Some(today), today, DateFieldOptions::default()).unwrap();
    mounted.bind_date_field_edits(&ui.tree, &mut field).unwrap();
    let day = mounted.parts().part(PartId("date_day")).unwrap();
    let occupant = ui.tree.occupant_id(day).unwrap();
    assert!(mounted.parts().part(PartId("error")).is_none());
    field.set_active_segment(DateSegment::Day);
    for (revision, messages) in [(1, vec!["Invalid date".into()]), (2, Vec::new())] {
        assert!(
            field
                .handle_key(
                    &KeyCode::Arrow(NavDirection::Up),
                    Modifiers::default(),
                    false
                )
                .handled
        );
        let commit = field
            .commit()
            .edits()
            .find(|edit| edit.phase == EditPhase::Commit)
            .unwrap();
        let show = !messages.is_empty();
        assert!(ui.store.set(errors, messages.into()));
        ui.with_mount(|tree, store, base, mount| {
            base.flush_with_mount_deltas(tree, store, mount, |tree, _, mount, delta| {
                mounted.sync(tree, mount, delta);
            })
            .unwrap();
        })
        .unwrap();
        assert!(occupant.is_live_in(&ui.tree));
        assert_eq!(mounted.parts().part(PartId("error")).is_some(), show);
        mounted.bind_date_field_edits(&ui.tree, &mut field).unwrap();
        assert!(
            mounted
                .settle_date_field(
                    &ui.tree,
                    &mut field,
                    commit.key.unwrap(),
                    WriteOutcome::Accepted {
                        canonical: commit.value,
                        revision
                    },
                )
                .unwrap()
        );
        assert_eq!(field.value(), commit.value);
    }
}

#[test]
fn secondary_gamepad_routes_to_the_focused_segment_and_detaching_unhides_meridiem() {
    let skin = r#"@fret(1)
export component Clock() wraps headless::TimePicker {
    row {
        frame(w: 40px, h: 24px) as part hour
        frame(w: 40px, h: 24px) as part minute
        frame(w: 40px, h: 24px) as part meridiem
    }
}
"#;
    let mut ui = FretTester::mount_with_options(
        parse_blueprint(skin).unwrap(),
        "Clock",
        (200.0, 80.0),
        DATETIME_TAGS,
        DataStore::new(),
        MountOptions {
            track_changes: true,
            ..Default::default()
        },
    )
    .unwrap();
    let mut mounted = ui
        .with_mount(|tree, _, _, mount| {
            let root = mount
                .live_nodes()
                .find(|&node| mount.tag(node) == Some("time_picker"))
                .unwrap();
            DateTimeMount::bind(tree, mount, root).unwrap()
        })
        .unwrap();
    let mut state = TimePickerState::new(
        Time::new(9, 30, 0, 0).unwrap(),
        TimePickerOptions {
            format: TimeFormatSpec {
                hour_cycle: HourCycle::Hour24,
                show_seconds: false,
            },
            ..Default::default()
        },
    )
    .unwrap();
    mounted
        .bind_time_picker_edits(&ui.tree, &mut state)
        .unwrap();
    assert!(mounted.project_time_picker(&mut ui.tree, &state));
    let minute = mounted.time_segment_node(TimeSegment::Minute).unwrap();
    let meridiem = mounted.time_segment_node(TimeSegment::Meridiem).unwrap();
    let occupant = ui.tree.occupant_id(meridiem).unwrap();
    assert!(!ui.tree.eligibility(meridiem).is_painted());
    let seat = SeatId(4);
    assert!(ui.tree.set_focus_for_seat(ui.root(), seat, minute));
    let direction = NavDirection::Up;
    let response = ui.dispatch_raw(InputEvent::Navigate {
        direction,
        seat,
        device: ActiveInputDevice::Gamepad,
    });
    assert_eq!((response.target, response.seat), (Some(minute), seat));
    assert!(response.consumed);
    let stroke = KeyStroke::logical(KeyCode::Arrow(direction), Modifiers::default());
    assert!(
        !mounted
            .time_picker_key(&ui.tree, &mut state, minute, &stroke, false)
            .handled
    );
    let update = mounted.time_picker_key_for_seat(
        &ui.tree,
        &mut state,
        minute,
        &stroke,
        false,
        response.seat,
    );
    assert!(update.handled);
    assert_eq!(
        update.edits().last().unwrap().value,
        Time::new(9, 31, 0, 0).unwrap()
    );

    mounted.detach(&mut ui.tree);
    assert!(occupant.is_live_in(&ui.tree));
    assert!(ui.tree.eligibility(meridiem).is_painted());
}

#[test]
fn date_picker_leaves_layer_exit_and_reopen_to_presence() {
    let skin = r#"@fret(1)
extern readonly popup_open: Bool = "datetime.open"
keyframes leave { from { opacity: 1.0 } to { opacity: 0.0 } }
export component Picker() wraps headless::DatePicker {
    col &surface @portal_host(space: .local, clip: .surface, modal: .surface) {
        text_input &opener(w: 160px, h: 24px) as part input
        if popup_open {
            frame &popup(w: 120px, h: 48px, bg: #405060) as part dialog
                @portal(to: &surface)
                @anchor_to(&opener, placement: .bottom_start)
                @animation(frames: leave, duration: 120ms, curve: .linear, track: "leave", phase: .exit)
        }
    }
}
"#;
    let mut store = DataStore::new();
    let open = store.path("datetime.open");
    assert!(store.set(open, false.into()));
    let mut tester = FretTester::mount_with_store(
        parse_blueprint(skin).unwrap(),
        "Picker",
        (300.0, 160.0),
        DATETIME_TAGS,
        store,
    )
    .unwrap();
    let mut mounted = tester
        .with_mount(|tree, _, _, mount| {
            let root = mount
                .live_nodes()
                .find(|&node| mount.tag(node) == Some("date_picker"))
                .unwrap();
            DateTimeMount::bind(tree, mount, root).unwrap()
        })
        .unwrap();
    let mut picker = DatePickerState::new(
        CalendarState::new(date(20), CalendarOptions::default()),
        DateFormatSpec::ISO,
    );
    let project =
        |tester: &mut FretTester, mounted: &mut DateTimeMount, picker: &DatePickerState| {
            let _ = tester.store.set(open, picker.is_open().into());
            tester
                .with_mount(|tree, store, base, mount| {
                    base.flush_with_mount_deltas(tree, store, mount, |tree, _, mount, delta| {
                        mounted.sync(tree, mount, delta);
                    })
                    .unwrap();
                    assert!(mounted.project_date_picker(tree, picker));
                })
                .unwrap();
            tester.pump(Duration::ZERO).unwrap();
        };

    project(&mut tester, &mut mounted, &picker);
    picker.open_calendar();
    project(&mut tester, &mut mounted, &picker);
    let dialog = mounted.parts().part(PartId("dialog")).unwrap();
    let first_open = tester.tree.layer_open_generation(dialog).unwrap();
    tester.settle(Duration::from_millis(16), 60).unwrap();
    assert_eq!(tester.tree.style(dialog).unwrap().opacity, 1.0);

    picker.handle_key(&KeyCode::Escape, Modifiers::default());
    project(&mut tester, &mut mounted, &picker);
    assert!(tester.tree.is_exiting_snapshot(dialog));
    assert!(tester.tree.layers().contains(dialog));
    assert!(!tester.tree.is_available(dialog));
    assert_eq!(tester.tree.layer_open_generation(dialog), None);
    tester.pump(Duration::from_millis(60)).unwrap();
    let fading = tester.tree.style(dialog).unwrap().opacity;
    assert!((0.0..1.0).contains(&fading) && fading > 0.0);

    picker.open_calendar();
    project(&mut tester, &mut mounted, &picker);
    assert_eq!(mounted.parts().part(PartId("dialog")), Some(dialog));
    assert!(!tester.tree.is_exiting_snapshot(dialog));
    assert!(
        tester
            .tree
            .layer_open_generation(dialog)
            .is_some_and(|generation| generation != first_open)
    );
    let reopened = tester.tree.style(dialog).unwrap().opacity;
    tester.settle(Duration::from_millis(16), 60).unwrap();
    picker.revert();
    project(&mut tester, &mut mounted, &picker);
    tester.settle(Duration::from_millis(16), 60).unwrap();
    assert!(!tester.tree.layers().contains(dialog));
    assert!(
        (reopened - fading).abs() < 0.01,
        "reopened opacity {reopened} did not resume exit opacity {fading}"
    );
}

#[test]
fn mounted_date_segments_and_composite_drilldown_share_live_semantics_and_receipts() {
    let mut field = DateFieldState::new(
        Some(date(28)),
        date(29),
        DateFieldOptions {
            format: DateFormatSpec::DMY,
            labels: ["Année".into(), "Mois".into(), "Jour".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let baseline = Date::new(2024, 2, 1)
        .unwrap()
        .to_datetime(Time::new(9, 15, 0, 0).unwrap());
    let mut composite = DateTimePickerState::new(
        baseline,
        DateFieldOptions::default(),
        CalendarOptions {
            number_of_months: 2,
            paged_navigation: true,
            ..Default::default()
        },
        TimePickerOptions::default(),
    )
    .unwrap();
    let labels = CalendarLocaleLabels::default();
    let mut store = DataStore::new();
    let field_path = store.path("datetime.field");
    let composite_path = store.path("datetime.composite");
    publish_date_field(&mut store, field_path, &field);
    publish_date_time_picker(&mut store, composite_path, &composite, &labels);
    let mut tester = FretTester::mount_with_options(
        parse_blueprint(SKIN).unwrap(),
        "SegmentedSkin",
        (560.0, 520.0),
        DATETIME_TAGS,
        store,
        MountOptions {
            track_changes: true,
            ..Default::default()
        },
    )
    .unwrap();
    let [mut field_mount, mut composite_mount] = tester
        .with_mount(|tree, _, _, mount| {
            ["date_field", "date_time_picker"].map(|tag| {
                let root = mount
                    .live_nodes()
                    .find(|&node| mount.tag(node) == Some(tag))
                    .unwrap();
                DateTimeMount::bind(tree, mount, root).unwrap()
            })
        })
        .unwrap();
    field_mount
        .bind_date_field_edits(&tester.tree, &mut field)
        .unwrap();
    composite_mount
        .bind_date_time_picker_edits(&tester.tree, &mut composite)
        .unwrap();
    let project = |tester: &mut FretTester,
                   field_mount: &mut DateTimeMount,
                   composite_mount: &mut DateTimeMount,
                   field: &DateFieldState,
                   composite: &DateTimePickerState| {
        publish_date_field(&mut tester.store, field_path, field);
        publish_date_time_picker(&mut tester.store, composite_path, composite, &labels);
        tester
            .with_mount(|tree, store, base, mount| {
                base.flush_with_mount_deltas(tree, store, mount, |tree, _, mount, delta| {
                    field_mount.sync(tree, mount, delta);
                    composite_mount.sync(tree, mount, delta);
                })
                .unwrap();
                assert!(field_mount.project_date_field(tree, field));
                assert!(
                    composite_mount
                        .project_date_time_picker(tree, store, mount, composite, &labels)
                );
            })
            .unwrap();
    };
    project(
        &mut tester,
        &mut field_mount,
        &mut composite_mount,
        &field,
        &composite,
    );
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let [initial]: [_; 1] = updates(&mut tester, &mut bridge).try_into().unwrap();
    let mut live = Tree::new(initial, true);

    let field_day = field_mount.date_segment_node(DateSegment::Day).unwrap();
    let group = lookup(&bridge, &live, field_mount.parts().root());
    assert_eq!(group.role(), Role::Group);
    assert_eq!(group.label().as_deref(), Some("Start date"));
    let spin = lookup(&bridge, &live, field_day);
    assert_eq!(spin.role(), Role::SpinButton);
    assert_eq!(spin.label().as_deref(), Some("Jour"));
    assert_eq!(spin.value().as_deref(), Some("28"));
    assert_eq!(spin.data().numeric_value(), Some(28.0));
    assert_eq!(spin.data().min_numeric_value(), Some(1.0));
    assert_eq!(spin.data().max_numeric_value(), Some(29.0));
    assert_eq!(spin.data().numeric_value_step(), Some(1.0));
    for action in [Action::Increment, Action::Decrement, Action::SetValue] {
        assert!(spin.data().supports_action(action));
    }
    let set = request(spin, Action::SetValue, Some(ActionData::NumericValue(29.0)));
    let set = widget(bridge.action(&mut tester.tree, set));
    let edit = atomic_commit(field_mount.date_field_action(&tester.tree, &mut field, set));
    assert_eq!(
        (edit.baseline, edit.value),
        (Some(date(28)), Some(date(29)))
    );
    assert!(
        field_mount
            .settle_date_field(
                &tester.tree,
                &mut field,
                edit.key.unwrap(),
                WriteOutcome::Accepted {
                    canonical: Some(date(29)),
                    revision: 1
                }
            )
            .unwrap()
    );
    assert_eq!(field.value(), Some(date(29)));

    assert!(tester.tree.set_focus_in(tester.root(), field_day));
    let stroke = KeyStroke {
        key: KeyCode::Backspace,
        modifiers: Modifiers::default(),
        physical_key: None,
    };
    let response = tester.dispatch_raw(InputEvent::KeyDown {
        stroke: stroke.clone(),
        repeat: false,
    });
    assert_eq!(response.target, Some(field_day));
    field.handle_key(&stroke.key, stroke.modifiers, false);
    tester.dispatch_raw(InputEvent::KeyUp { stroke });
    assert!(field.blur().edits().next().is_none());
    project(
        &mut tester,
        &mut field_mount,
        &mut composite_mount,
        &field,
        &composite,
    );
    apply(&mut tester, &mut bridge, &mut live);
    assert_eq!(
        lookup(&bridge, &live, field_day).value().as_deref(),
        Some("dd")
    );
    assert_eq!(
        lookup(&bridge, &live, field_mount.parts().root())
            .data()
            .invalid(),
        Some(Invalid::True)
    );
    let error = field_mount.parts().part(PartId("error")).unwrap();
    let error = lookup(&bridge, &live, error);
    assert_eq!(error.role(), Role::Alert);
    let error_id = error.locate().0;
    let focused = live.state().focus().unwrap();
    assert_eq!(focused.locate(), lookup(&bridge, &live, field_day).locate());
    assert_eq!(focused.data().invalid(), Some(Invalid::True));
    assert_eq!(focused.data().error_message(), Some(error_id));

    let month = field_mount.date_segment_node(DateSegment::Month).unwrap();
    assert!(tester.tree.set_focus_in(tester.root(), month));
    assert!(field_mount.project_date_field(&mut tester.tree, &field));
    apply(&mut tester, &mut bridge, &mut live);
    let focused = live.state().focus().unwrap();
    assert_eq!(focused.locate(), lookup(&bridge, &live, month).locate());
    assert_eq!(focused.data().invalid(), Some(Invalid::True));
    assert_eq!(focused.data().error_message(), Some(error_id));
    let day = lookup(&bridge, &live, field_day);
    assert_eq!(day.data().invalid(), None);
    assert_eq!(day.data().error_message(), None);

    assert!(tester.tree.set_focus_in(tester.root(), field_day));
    let [home]: [_; 1] = segment_edge(&mut tester, field_day, KeyCode::Home, |tree, stroke| {
        field_mount.date_field_key(tree, &mut field, field_day, stroke, false)
    })
    .edits()
    .collect::<Vec<_>>()
    .try_into()
    .unwrap();
    assert_eq!((home.phase, home.value), (EditPhase::Live, Some(date(1))));
    assert_eq!(field.value(), Some(date(29)));
    project(
        &mut tester,
        &mut field_mount,
        &mut composite_mount,
        &field,
        &composite,
    );
    apply(&mut tester, &mut bridge, &mut live);
    for node in [field_day, month, field_mount.parts().root()] {
        let node = lookup(&bridge, &live, node);
        assert_eq!(node.data().invalid(), None);
        assert_eq!(node.data().error_message(), None);
    }
    assert!(
        live.state()
            .node_by_tree_local_id(error_id, TreeId::ROOT)
            .is_none()
    );
    let home_commit = field.commit().edits().next().unwrap();
    assert_eq!(
        (home_commit.tx, home_commit.key, home_commit.phase),
        (home.tx, home.key, EditPhase::Commit)
    );
    assert!(
        field_mount
            .settle_date_field(
                &tester.tree,
                &mut field,
                home_commit.key.unwrap(),
                WriteOutcome::Accepted {
                    canonical: Some(date(1)),
                    revision: 2
                },
            )
            .unwrap()
    );

    for (revision, baseline, end) in [
        (2, date(1), date(29)),
        (
            4,
            Date::new(2025, 2, 1).unwrap(),
            Date::new(2025, 2, 28).unwrap(),
        ),
    ] {
        assert!(
            field_mount
                .observe_date_field(&tester.tree, &mut field, Some(baseline), revision)
                .unwrap()
        );
        let [begin, live_edit]: [_; 2] =
            segment_edge(&mut tester, field_day, KeyCode::End, |tree, stroke| {
                field_mount.date_field_key(tree, &mut field, field_day, stroke, false)
            })
            .edits()
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        assert_eq!(
            (begin.phase, begin.baseline),
            (EditPhase::Begin, Some(baseline))
        );
        assert_eq!(
            (live_edit.tx, live_edit.phase, live_edit.value),
            (begin.tx, EditPhase::Live, Some(end))
        );
        assert_eq!(field.value(), Some(baseline));
        assert!(field_mount.project_date_field(&mut tester.tree, &field));
        apply(&mut tester, &mut bridge, &mut live);
        let spin = live.state().focus().unwrap();
        assert_eq!(spin.data().numeric_value(), Some(f64::from(end.day())));
        assert_eq!(spin.data().max_numeric_value(), Some(f64::from(end.day())));
        let commit = field.commit().edits().next().unwrap();
        assert_eq!(
            (commit.tx, commit.key, commit.phase, commit.value),
            (begin.tx, begin.key, EditPhase::Commit, Some(end))
        );
        assert!(
            field_mount
                .settle_date_field(
                    &tester.tree,
                    &mut field,
                    commit.key.unwrap(),
                    WriteOutcome::Accepted {
                        canonical: Some(end),
                        revision: revision + 1
                    },
                )
                .unwrap()
        );
        assert_eq!(field.value(), Some(end));
    }
    let accepted = field.value();
    let field_root = field_mount.parts().root();
    tester
        .tree
        .set_pseudo_state(field_root, PseudoState::READ_ONLY, true);
    assert!(field_mount.project_date_field(&mut tester.tree, &field));
    let stroke = KeyStroke::logical(KeyCode::Home, Modifiers::default());
    let response = tester.dispatch_raw(InputEvent::KeyDown {
        stroke: stroke.clone(),
        repeat: false,
    });
    assert_eq!(response.target, Some(field_day));
    let update = field_mount.date_field_key(&tester.tree, &mut field, field_day, &stroke, false);
    assert!(!update.handled);
    assert_eq!(update.edits().count(), 0);
    assert_eq!(field.displayed(), accepted);
    tester.dispatch_raw(InputEvent::KeyUp { stroke });
    tester
        .tree
        .set_pseudo_state(field_root, PseudoState::READ_ONLY, false);

    let grid = composite_mount.parts().part(PartId("grid")).unwrap();
    let drill_up = composite_mount.parts().part(PartId("drill_up")).unwrap();
    let minute = composite_mount
        .time_segment_node(TimeSegment::Minute)
        .unwrap();
    let grid_node = lookup(&bridge, &live, grid);
    assert_eq!(grid_node.data().row_count(), Some(12));
    assert_eq!(grid_node.data().column_count(), Some(7));
    assert_eq!(grid_node.children().count(), 12);
    let march_cells: Vec<_> = grid_node
        .children()
        .flat_map(|row| row.children())
        .filter(|cell| cell.label().as_deref() == Some("Friday, March 1, 2024"))
        .map(|cell| cell.locate().0)
        .collect();
    assert_eq!(march_cells.len(), 1);
    assert!(tester.tree.set_focus_in(tester.root(), minute));
    let increment = request(lookup(&bridge, &live, minute), Action::Increment, None);
    let increment = widget(bridge.action(&mut tester.tree, increment));
    let update = tester
        .with_mount(|tree, store, _, mount| {
            composite_mount.date_time_picker_action(tree, store, mount, &mut composite, increment)
        })
        .unwrap();
    let begin = update.edits().next().unwrap();
    assert_eq!(begin.phase, EditPhase::Begin);
    assert_eq!(composite.value(), baseline);
    assert_eq!(composite.displayed().unwrap().minute(), 16);

    assert!(tester.tree.set_focus_in(tester.root(), grid));
    let next = composite_mount.parts().part(PartId("next_month")).unwrap();
    let next = widget(bridge.action(
        &mut tester.tree,
        request(lookup(&bridge, &live, next), Action::Click, None),
    ));
    let page = tester
        .with_mount(|tree, store, _, mount| {
            composite_mount.date_time_picker_action(tree, store, mount, &mut composite, next)
        })
        .unwrap();
    assert!(page.handled);
    assert_eq!(page.edits().count(), 0);
    project(
        &mut tester,
        &mut field_mount,
        &mut composite_mount,
        &field,
        &composite,
    );
    apply(&mut tester, &mut bridge, &mut live);
    let page_grid = lookup(&bridge, &live, grid);
    assert_eq!(page_grid.label().as_deref(), Some("April 2024 – May 2024"));
    assert_eq!(page_grid.data().row_count(), Some(12));
    assert_eq!(
        live.state().focus().unwrap().label().as_deref(),
        Some("Monday, April 1, 2024")
    );
    assert_eq!(composite.edit_session().active_tx(), Some(begin.tx));
    assert_eq!(
        composite_mount
            .bind_date_time_picker_edits(&tester.tree, &mut composite)
            .unwrap()
            .edits()
            .count(),
        0
    );

    let drill = request(lookup(&bridge, &live, drill_up), Action::Click, None);
    let drill = widget(bridge.action(&mut tester.tree, drill));
    tester
        .with_mount(|tree, store, _, mount| {
            assert!(
                composite_mount
                    .date_time_picker_action(tree, store, mount, &mut composite, drill)
                    .handled
            );
        })
        .unwrap();
    assert_eq!(composite.calendar().view(), CalendarView::Month);
    project(
        &mut tester,
        &mut field_mount,
        &mut composite_mount,
        &field,
        &composite,
    );
    apply(&mut tester, &mut bridge, &mut live);
    let grid_node = lookup(&bridge, &live, grid);
    assert_eq!(grid_node.data().row_count(), Some(3));
    assert_eq!(grid_node.data().column_count(), Some(4));
    assert_eq!(
        live.state().focus().unwrap().label().as_deref(),
        Some("April")
    );
    let march = grid_node
        .children()
        .next()
        .unwrap()
        .children()
        .nth(2)
        .unwrap();
    let march = widget(bridge.action(&mut tester.tree, request(march, Action::Click, None)));
    tester
        .with_mount(|tree, store, _, mount| {
            assert!(
                composite_mount
                    .date_time_picker_action(tree, store, mount, &mut composite, march)
                    .handled
            );
        })
        .unwrap();
    project(
        &mut tester,
        &mut field_mount,
        &mut composite_mount,
        &field,
        &composite,
    );
    apply(&mut tester, &mut bridge, &mut live);
    let grid_node = lookup(&bridge, &live, grid);
    let march_day = grid_node.data().active_descendant().unwrap();
    let march_day = live
        .state()
        .node_by_tree_local_id(march_day, TreeId::ROOT)
        .unwrap();
    assert_eq!(march_day.label().as_deref(), Some("Friday, March 1, 2024"));
    assert_eq!(march_day.data().column_index(), Some(4));
    let day = widget(bridge.action(&mut tester.tree, request(march_day, Action::Click, None)));
    let edit = tester
        .with_mount(|tree, store, _, mount| {
            composite_mount.date_time_picker_action(tree, store, mount, &mut composite, day)
        })
        .unwrap();
    assert_eq!(
        edit.edits()
            .map(|edit| (edit.tx, edit.phase))
            .collect::<Vec<_>>(),
        [(begin.tx, EditPhase::Live)]
    );
    let commit = composite.blur().edits().next().unwrap();
    assert_eq!(commit.tx, begin.tx);
    assert_eq!(commit.key, begin.key);
    assert_eq!(commit.value.to_string(), "2024-03-01T09:16:00");
    assert_eq!(composite.value(), baseline);
    let key = commit.key.unwrap();
    let canonical = commit
        .value
        .date()
        .to_datetime(Time::new(9, 20, 0, 0).unwrap());
    assert!(
        composite_mount
            .settle_date_time_picker(
                &tester.tree,
                &mut composite,
                key,
                WriteOutcome::Accepted {
                    canonical,
                    revision: 2
                }
            )
            .unwrap()
    );
    assert!(
        !composite_mount
            .settle_date_time_picker(
                &tester.tree,
                &mut composite,
                key,
                WriteOutcome::Accepted {
                    canonical: baseline,
                    revision: 3
                }
            )
            .unwrap()
    );
    assert_eq!(composite.value(), canonical);
    assert_eq!(composite.date_field().value(), Some(canonical.date()));
    assert_eq!(composite.time_picker().value(), canonical.time());
    project(
        &mut tester,
        &mut field_mount,
        &mut composite_mount,
        &field,
        &composite,
    );
    apply(&mut tester, &mut bridge, &mut live);
    assert_eq!(
        lookup(&bridge, &live, minute).data().numeric_value(),
        Some(20.0)
    );
}

#[test]
fn mounted_composite_routes_date_and_time_errors_to_the_focused_subfield() {
    let clock = |minute| Time::new(9, minute, 0, 0).unwrap();
    let baseline = date(20).to_datetime(clock(30));
    let mut state = DateTimePickerState::new(
        baseline,
        DateFieldOptions::default(),
        CalendarOptions::default(),
        TimePickerOptions {
            min_time: Some(clock(15)),
            max_time: Some(clock(45)),
            ..Default::default()
        },
    )
    .unwrap();
    let labels = CalendarLocaleLabels::default();
    let field = DateFieldState::new(None, date(1), DateFieldOptions::default()).unwrap();
    let mut store = DataStore::new();
    let field_path = store.path("datetime.field");
    let path = store.path("datetime.composite");
    assert!(publish_date_field(&mut store, field_path, &field));
    assert!(publish_date_time_picker(&mut store, path, &state, &labels));
    let mut tester = FretTester::mount_with_options(
        parse_blueprint(SKIN).unwrap(),
        "SegmentedSkin",
        (560.0, 520.0),
        DATETIME_TAGS,
        store,
        MountOptions {
            track_changes: true,
            ..Default::default()
        },
    )
    .unwrap();
    let mut mounted = tester
        .with_mount(|tree, _, _, mount| {
            let root = mount
                .live_nodes()
                .find(|&node| mount.tag(node) == Some("date_time_picker"))
                .unwrap();
            DateTimeMount::bind(tree, mount, root).unwrap()
        })
        .unwrap();
    assert_eq!(
        mounted
            .bind_date_time_picker_edits(&tester.tree, &mut state)
            .unwrap()
            .edits()
            .count(),
        0
    );
    let day = mounted.date_segment_node(DateSegment::Day).unwrap();
    let minute = mounted.time_segment_node(TimeSegment::Minute).unwrap();
    let project =
        |tester: &mut FretTester, mounted: &mut DateTimeMount, state: &DateTimePickerState| {
            publish_date_time_picker(&mut tester.store, path, state, &labels);
            tester
                .with_mount(|tree, store, base, mount| {
                    base.flush_with_mount_deltas(tree, store, mount, |tree, _, mount, delta| {
                        mounted.sync(tree, mount, delta);
                    })
                    .unwrap();
                    assert!(mounted.project_date_time_picker(tree, store, mount, state, &labels));
                })
                .unwrap();
        };
    project(&mut tester, &mut mounted, &state);
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let [initial]: [_; 1] = updates(&mut tester, &mut bridge).try_into().unwrap();
    let mut live = Tree::new(initial, true);
    let root = tester.root();
    let key = |tester: &mut FretTester,
               mounted: &DateTimeMount,
               state: &mut DateTimePickerState,
               node,
               key| {
        let stroke = KeyStroke::logical(key, Modifiers::default());
        let response = tester.dispatch_raw(InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: false,
        });
        assert_eq!(response.target, Some(node));
        let update = mounted.date_time_picker_key(&tester.tree, state, node, &stroke, false);
        assert!(update.handled);
        tester.dispatch_raw(InputEvent::KeyUp { stroke });
        update
    };
    let check = |bridge: &Accessibility,
                 live: &Tree,
                 segment,
                 error: Option<fret_a11y::accesskit::NodeId>| {
        let spin = lookup(bridge, live, segment);
        assert_eq!(spin.role(), Role::SpinButton);
        assert_eq!(spin.data().invalid(), error.map(|_| Invalid::True));
        assert_eq!(spin.data().error_message(), error);
    };

    assert!(tester.tree.set_focus_in(root, day));
    let update = key(&mut tester, &mounted, &mut state, day, KeyCode::Backspace);
    let [begin]: [_; 1] = update.edits().collect::<Vec<_>>().try_into().unwrap();
    assert_eq!((begin.phase, begin.baseline), (EditPhase::Begin, baseline));
    assert_eq!(
        key(&mut tester, &mounted, &mut state, day, KeyCode::Enter)
            .edits()
            .count(),
        0
    );
    assert!(matches!(
        state.validation(),
        Some(DateTimePickerError::Date(_))
    ));
    project(&mut tester, &mut mounted, &state);
    apply(&mut tester, &mut bridge, &mut live);
    let date_error = lookup(
        &bridge,
        &live,
        mounted.parts().part(PartId("date_error")).unwrap(),
    );
    assert_eq!(date_error.role(), Role::Alert);
    let date_error_id = date_error.locate().0;
    check(&bridge, &live, day, Some(date_error_id));
    check(&bridge, &live, minute, None);

    assert!(tester.tree.set_focus_in(root, minute));
    project(&mut tester, &mut mounted, &state);
    apply(&mut tester, &mut bridge, &mut live);
    check(&bridge, &live, day, None);
    check(&bridge, &live, minute, None);

    assert!(tester.tree.set_focus_in(root, day));
    let [end]: [_; 1] = segment_edge(&mut tester, day, KeyCode::End, |tree, stroke| {
        mounted.date_time_picker_key(tree, &mut state, day, stroke, false)
    })
    .edits()
    .collect::<Vec<_>>()
    .try_into()
    .unwrap();
    let leap_day = date(29).to_datetime(clock(30));
    assert_eq!(
        (end.tx, end.phase, end.value),
        (begin.tx, EditPhase::Live, leap_day)
    );
    project(&mut tester, &mut mounted, &state);
    apply(&mut tester, &mut bridge, &mut live);
    check(&bridge, &live, day, None);
    assert!(
        live.state()
            .node_by_tree_local_id(date_error_id, TreeId::ROOT)
            .is_none()
    );

    assert!(tester.tree.set_focus_in(root, minute));
    let set = request(
        lookup(&bridge, &live, minute),
        Action::SetValue,
        Some(ActionData::NumericValue(10.0)),
    );
    let set = widget(bridge.action(&mut tester.tree, set));
    let update = tester
        .with_mount(|tree, store, _, mount| {
            mounted.date_time_picker_action(tree, store, mount, &mut state, set)
        })
        .unwrap();
    assert!(update.handled);
    assert_eq!(update.edits().count(), 0);
    assert_eq!(state.displayed(), Some(date(29).to_datetime(clock(10))));
    assert_eq!(
        state.validation(),
        Some(DateTimePickerError::TimeOutOfRange)
    );
    assert_eq!(
        key(&mut tester, &mounted, &mut state, minute, KeyCode::Enter)
            .edits()
            .count(),
        0
    );
    assert_eq!(state.value(), baseline);
    project(&mut tester, &mut mounted, &state);
    apply(&mut tester, &mut bridge, &mut live);
    let time_error = lookup(
        &bridge,
        &live,
        mounted.parts().part(PartId("time_error")).unwrap(),
    );
    assert_eq!(time_error.role(), Role::Alert);
    let time_error_id = time_error.locate().0;
    check(&bridge, &live, minute, Some(time_error_id));
    check(&bridge, &live, day, None);

    let [home]: [_; 1] = segment_edge(&mut tester, minute, KeyCode::Home, |tree, stroke| {
        mounted.date_time_picker_key(tree, &mut state, minute, stroke, false)
    })
    .edits()
    .collect::<Vec<_>>()
    .try_into()
    .unwrap();
    assert_eq!(
        (home.tx, home.phase, home.value),
        (begin.tx, EditPhase::Live, date(29).to_datetime(clock(15)))
    );
    project(&mut tester, &mut mounted, &state);
    apply(&mut tester, &mut bridge, &mut live);
    check(&bridge, &live, minute, None);
    check(&bridge, &live, day, None);
    assert!(
        live.state()
            .node_by_tree_local_id(time_error_id, TreeId::ROOT)
            .is_none()
    );
    let [commit]: [_; 1] = key(&mut tester, &mounted, &mut state, minute, KeyCode::Enter)
        .edits()
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    assert_eq!(
        (commit.tx, commit.key, commit.phase, commit.value),
        (begin.tx, begin.key, EditPhase::Commit, home.value)
    );
    assert_eq!(state.value(), baseline);
    assert!(
        mounted
            .settle_date_time_picker(
                &tester.tree,
                &mut state,
                commit.key.unwrap(),
                WriteOutcome::Accepted {
                    canonical: commit.value,
                    revision: 1
                }
            )
            .unwrap()
    );
    assert_eq!(state.value(), home.value);
}

#[test]
fn mounted_time_picker_jumps_to_segment_bounds_and_honors_edit_eligibility() {
    let clock = |minute| Time::new(9, minute, 20, 0).unwrap();
    let mut state = TimePickerState::new(
        clock(30),
        TimePickerOptions {
            format: TimeFormatSpec {
                hour_cycle: HourCycle::Hour24,
                show_seconds: true,
            },
            min_time: Some(Time::new(9, 15, 5, 0).unwrap()),
            max_time: Some(Time::new(9, 45, 50, 0).unwrap()),
            step_minutes: 7,
            ..Default::default()
        },
    )
    .unwrap();
    let skin = r#"@fret(1)
export component Clock() wraps headless::TimePicker {
    row {
        frame(w: 40px, h: 24px) as part hour
        frame(w: 40px, h: 24px) as part minute
        frame(w: 40px, h: 24px) as part second
    }
}
"#;
    let mut tester = FretTester::mount(
        parse_blueprint(skin).unwrap(),
        "Clock",
        (200.0, 80.0),
        DATETIME_TAGS,
    )
    .unwrap();
    let mounted = tester
        .with_mount(|tree, _, _, mount| {
            let root = mount
                .live_nodes()
                .find(|&node| mount.tag(node) == Some("time_picker"))
                .unwrap();
            DateTimeMount::bind(tree, mount, root).unwrap()
        })
        .unwrap();
    assert_eq!(
        mounted
            .bind_time_picker_edits(&tester.tree, &mut state)
            .unwrap()
            .edits()
            .count(),
        0
    );
    assert!(mounted.project_time_picker(&mut tester.tree, &state));
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let [initial]: [_; 1] = updates(&mut tester, &mut bridge).try_into().unwrap();
    let mut live = Tree::new(initial, true);
    let minute = mounted.time_segment_node(TimeSegment::Minute).unwrap();
    let root = tester.root();
    assert!(tester.tree.set_focus_in(root, minute));
    let [begin, home]: [_; 2] = segment_edge(&mut tester, minute, KeyCode::Home, |tree, stroke| {
        mounted.time_picker_key(tree, &mut state, minute, stroke, false)
    })
    .edits()
    .collect::<Vec<_>>()
    .try_into()
    .unwrap();
    assert_eq!((begin.phase, begin.baseline), (EditPhase::Begin, clock(30)));
    assert_eq!(
        (home.tx, home.phase, home.value),
        (begin.tx, EditPhase::Live, clock(15))
    );
    let [end]: [_; 1] = segment_edge(&mut tester, minute, KeyCode::End, |tree, stroke| {
        mounted.time_picker_key(tree, &mut state, minute, stroke, false)
    })
    .edits()
    .collect::<Vec<_>>()
    .try_into()
    .unwrap();
    assert_eq!(
        (end.tx, end.phase, end.value),
        (begin.tx, EditPhase::Live, clock(45))
    );
    assert_eq!(state.value(), clock(30));
    assert!(mounted.project_time_picker(&mut tester.tree, &state));
    apply(&mut tester, &mut bridge, &mut live);
    assert_eq!(
        live.state().focus().unwrap().data().numeric_value(),
        Some(45.0)
    );

    let [commit]: [_; 1] = state
        .commit()
        .edits()
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    assert_eq!(
        (commit.tx, commit.key, commit.phase, commit.value),
        (begin.tx, begin.key, EditPhase::Commit, clock(45))
    );
    assert!(mounted.settle_time_picker(
        &tester.tree,
        &mut state,
        commit.key.unwrap(),
        WriteOutcome::Accepted {
            canonical: clock(42),
            revision: 1,
        }
    ));
    assert_eq!(state.value(), clock(42));
    assert_eq!(state.displayed(), clock(42));
    assert!(mounted.project_time_picker(&mut tester.tree, &state));
    apply(&mut tester, &mut bridge, &mut live);
    let before = lookup(&bridge, &live, minute);
    assert_eq!(before.data().numeric_value(), Some(42.0));
    let increment = request(before, Action::Increment, None);

    for (node, state_flag, retains_focus) in [
        (mounted.parts().root(), PseudoState::READ_ONLY, true),
        (minute, PseudoState::DISABLED, false),
    ] {
        assert!(tester.tree.set_focus_in(root, minute) || tester.tree.focused() == Some(minute));
        tester.tree.set_pseudo_state(node, state_flag, true);
        assert!(mounted.project_time_picker(&mut tester.tree, &state));
        apply(&mut tester, &mut bridge, &mut live);
        let segment = lookup(&bridge, &live, minute);
        assert_eq!(segment.is_disabled(), !retains_focus);
        assert!(!segment.data().supports_action(Action::Increment));
        assert_eq!(
            bridge.action(&mut tester.tree, increment.clone()),
            ActionResult::Ignored
        );
        for key in [KeyCode::Home, KeyCode::End] {
            let stroke = KeyStroke::logical(key, Modifiers::default());
            let response = tester.dispatch_raw(InputEvent::KeyDown {
                stroke: stroke.clone(),
                repeat: false,
            });
            assert_eq!(response.target == Some(minute), retains_focus);
            let update = mounted.time_picker_key(&tester.tree, &mut state, minute, &stroke, false);
            assert!(!update.handled);
            assert_eq!(update.edits().count(), 0);
            tester.dispatch_raw(InputEvent::KeyUp { stroke });
        }
        assert!(!state.edit_session().is_active());
        assert_eq!(state.displayed(), clock(42));
        tester.tree.set_pseudo_state(node, state_flag, false);
    }
}
