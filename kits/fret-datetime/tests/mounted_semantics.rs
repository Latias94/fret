use std::{num::NonZeroU16, time::Duration};

use accesskit_consumer::{NodeRef, Tree};
use fret_a11y::{
    Accessibility, ActionResult, GraftTarget,
    accesskit::{
        Action, ActionData, ActionRequest, AriaCurrent, HasPopup, Invalid, NodeId as AccessId,
        Role, TreeId, TreeUpdate,
    },
};
use fret_base::PartId;
use fret_core::{
    EditPhase, InputEvent, KeyStroke, Modifiers, NodeId, UiTree,
    input::{InputRoutingVerdict, KeyCode, NavDirection},
    semantics::SemanticActionRequest,
};
use fret_data::{DataStore, parse_blueprint, patch::MountOptions};
use fret_datetime::{
    CalendarLocaleLabels, CalendarOptions, CalendarSelection, CalendarState, Date, DateConstraint,
    DateFilter, DateFormatSpec, DatePickerState, HourCycle, Time, TimeFormatSpec,
    TimePickerOptions, TimePickerState, TimeSegment,
    mount::{
        CalendarTarget, DATETIME_TAGS, DateTimeMount, publish_calendar, publish_date_picker,
        publish_time_picker,
    },
};
use fret_test::FretTester;

const SKIN: &str = r#"@fret(1)
struct Day {
    date: String; column: Number; day: String; label: String;
    in_current_month: Bool; is_today: Bool; is_disabled: Bool; is_selected: Bool;
    is_range_start: Bool; is_range_end: Bool; is_in_range: Bool;
    is_in_preview_range: Bool; is_focused: Bool;
}
struct Week { key: String; cells: List<Day> }
struct Weekday { short: String; full: String }
struct CalendarView { month: String; label: String; weekdays: List<Weekday>; rows: List<Week> }
struct DateView { open: Bool; draft: String; invalid: Bool; error: String?; value: String? }
struct Segment { key: String; text: String; value: Number; min: Number; max: Number; step: Number; active: Bool }
struct Slot { time: String; label: String }
struct TimeView { value: String; text: String; segments: List<Segment>; slots: List<Slot> }

extern readonly calendar_view: CalendarView = "datetime.calendar"
extern readonly date_view: DateView = "datetime.date"
extern readonly time_view: TimeView = "datetime.time"

style (.calendar-day[data-today="true"]) { bg: #e0efff }
style (.calendar-day:disabled) { opacity: 0.45 }

template PickerSkin {
    let calendar_data: CalendarView = calendar_view
    let date_data: DateView = date_view
    let time_data: TimeView = time_view
    col {
        bg: #fff
        base_button { text("Other control") }
        date_picker {
            text_input @part(input) { aria-label: "Start date"; width: 180px; height: 24px }
            box @part(dialog) {
                aria-label: "Choose a start date"
                col {
                    text(calendar_data.label)
                    calendar {
                        flex-direction: "column"
                        box @part(next-month) { width: 50px; height: 24px; text("Next") }
                        box @part(grid) {
                            flex-direction: "column"
                            for week in (calendar_data.rows) key (week.key) @bounded(max: 6) {
                                row @part(week) {
                                    item-key: week.key
                                    for day in (week.cells) key (day.date) @bounded(max: 7) {
                                        box @part(day) {
                                            class: "calendar-day"
                                            item-key: day.date; width: 24px; height: 24px
                                            text(day.day)
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if (date_data.invalid ?? false) { text(date_data.error ?? "") }
        }
        time_picker {
            box @part(hour) { width: 40px; height: 24px; aria-label: "Start hour" }
            box @part(minute) { width: 40px; height: 24px }
            box @part(second) { width: 40px; height: 24px }
            box @part(meridiem) { width: 40px; height: 24px }
            text(time_data.text)
        }
    }
}
"#;

fn date(day: i8) -> Date {
    Date::new(2024, 2, day).unwrap()
}

fn lookup<'a>(tree: &UiTree, live: &'a Tree, node: NodeId) -> NodeRef<'a> {
    live.state()
        .node_by_tree_local_id(access_id(tree, node), TreeId::ROOT)
        .unwrap()
}

fn access_id(tree: &UiTree, node: NodeId) -> AccessId {
    AccessId(tree.semantics_id(node))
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
        &date.calendar().grid(),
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
    let next_month = mounts[0].parts().part(PartId("next-month")).unwrap();
    let project = |tester: &mut FretTester,
                   [calendar_mount, date_mount, time_mount]: &mut [DateTimeMount; 3],
                   date: &DatePickerState,
                   time: &TimePickerState| {
        publish_calendar(
            &mut tester.store,
            calendar_path,
            &date.calendar().grid(),
            &labels,
        );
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
                    &date.calendar().grid(),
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
    let combo = lookup(&tester.tree, &live, input);
    assert_eq!(combo.role(), Role::EditableComboBox);
    assert_eq!(combo.data().has_popup(), Some(HasPopup::Dialog));
    assert_eq!(combo.data().is_expanded(), Some(false));
    assert_eq!(combo.data().invalid(), None);
    assert!(mounts[1].bounds(&tester.tree, dialog).is_none());
    let expand = request(combo, Action::Expand, None);
    let action = widget(bridge.action(&mut tester.tree, expand));
    assert_eq!(
        mounts[1]
            .date_picker_action(&tester.tree, &mut date, action)
            .edits()
            .next()
            .unwrap()
            .phase,
        EditPhase::Begin
    );
    project(&mut tester, &mut mounts, &date, &time);
    apply(&mut tester, &mut bridge, &mut live);

    let combo = lookup(&tester.tree, &live, input);
    assert_eq!(combo.data().is_expanded(), Some(true));
    let popup = lookup(&tester.tree, &live, dialog);
    assert_eq!(popup.role(), Role::Dialog);
    assert_eq!(combo.data().controls(), &[access_id(&tester.tree, dialog)]);
    let accessible_grid = lookup(&tester.tree, &live, grid);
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
    assert!(
        mounts[1]
            .date_picker_action(&tester.tree, &mut date, text_action)
            .handled
    );
    date.handle_key(&KeyCode::Enter, Modifiers::default());
    project(&mut tester, &mut mounts, &date, &time);
    apply(&mut tester, &mut bridge, &mut live);
    let combo = lookup(&tester.tree, &live, input);
    assert_eq!(combo.data().invalid(), Some(Invalid::True));
    assert_eq!(combo.value().as_deref(), Some("2025-02-29"));

    let day_action = widget(bridge.action(&mut tester.tree, day_click));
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
    assert_eq!(
        target
            .activate_picker(&mut date)
            .edits()
            .next()
            .unwrap()
            .phase,
        EditPhase::Commit
    );
    project(&mut tester, &mut mounts, &date, &time);
    apply(&mut tester, &mut bridge, &mut live);
    assert_eq!(
        lookup(&tester.tree, &live, input).data().is_expanded(),
        Some(false)
    );
    assert_eq!(lookup(&tester.tree, &live, input).data().invalid(), None);
    assert!(
        live.state()
            .node_by_tree_local_id(access_id(&tester.tree, dialog), TreeId::ROOT)
            .is_none()
    );

    let hour = lookup(&tester.tree, &live, hour);
    assert_eq!(hour.role(), Role::SpinButton);
    assert_eq!(hour.label().as_deref(), Some("Start hour"));
    assert_eq!(hour.data().min_numeric_value(), Some(1.0));
    assert_eq!(hour.data().max_numeric_value(), Some(12.0));
    let segment = lookup(&tester.tree, &live, minute);
    assert_eq!(segment.role(), Role::SpinButton);
    assert_eq!(segment.data().numeric_value(), Some(7.0));
    assert_eq!(segment.data().min_numeric_value(), Some(0.0));
    assert_eq!(segment.data().max_numeric_value(), Some(59.0));
    assert_eq!(segment.data().numeric_value_step(), Some(5.0));
    assert_eq!(segment.value().as_deref(), Some("07"));
    assert_eq!(
        lookup(&tester.tree, &live, meridiem).value().as_deref(),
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
        lookup(&tester.tree, &live, minute).data().numeric_value(),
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
    assert_eq!(
        lookup(&tester.tree, &live, day_action.target).is_selected(),
        Some(true)
    );
    let accessible_grid = lookup(&tester.tree, &live, grid);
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

    let button = lookup(&tester.tree, &live, next_month);
    assert_eq!(button.role(), Role::Button);
    let next = widget(bridge.action(&mut tester.tree, request(button, Action::Click, None)));
    let target = tester
        .with_mount(|tree, store, _, mount| mounts[0].calendar_action(tree, store, mount, next))
        .unwrap()
        .unwrap();
    assert_eq!(target, CalendarTarget::NavigateMonths(1));
    assert!(target.activate_picker(&mut date).handled);
    project(&mut tester, &mut mounts, &date, &time);
    apply(&mut tester, &mut bridge, &mut live);
    assert_eq!(
        lookup(&tester.tree, &live, grid).label().as_deref(),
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
}

#[test]
fn wrapped_editor_keeps_core_preedit_and_commits_the_raw_draft() {
    let skin = r#"@fret(1)
template Wrapped {
    row {
        date_picker {
            col { text("Start date"); text_input @part(input) { width: 160px; height: 24px } }
            col @part(dialog) { text("Choose a date") }
        }
    }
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
    let date_mount = tester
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
    let begin = picker
        .handle_key(&stroke.key, stroke.modifiers)
        .edits()
        .next()
        .unwrap();
    assert!(picker.is_open());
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
}
