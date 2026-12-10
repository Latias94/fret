use fret_a11y::accesskit::Role;
use fret_core::{
    InputEvent, KeyCode, KeyStroke, NavDirection, NodeId, NodeKind, PointerButton, PointerId,
    SeatId, UiAction, WakeDemand, input::PointerPhase, semantics::AriaCurrent,
};
use fret_render::BorderStyle;
use fret_test::FretTester;

use super::{
    Projection, accept, advance, center, commit, control, focus, frame, mount, mount_at,
    move_pointer, node, parts, press, set, timer_wake,
};

const TABS: &str = r#"@fret(1)
import "@fret-ui/app/themes/light.fret"
import { Tabs } from "@fret-ui/app/components/tabs.fret"
extern picked: RowKey?
extern activation: String
extern direction: String
export template Main {
    col { width: 100%; height: 100%; padding: 8px; direction: direction
        Tabs(selected <=> picked, activation: activation, label: "Workspace", items: [
            { id: "alpha", label: "Architecture and workspace dependencies", content: "Architecture" },
            { id: "disabled", label: "Unavailable administration", disabled: true },
            { id: "beta", label: "Internationalization and accessibility preferences", content: "Preferences" },
            { id: "gamma", label: "Saved configurations and permissions", content: "Configurations" },
        ]) {
            root { width: 280px; min-width: 0px }
        }
    }
}
"#;

#[track_caller]
fn keyed_part(ui: &FretTester, tag: &str, name: &'static str, key: &str) -> NodeId {
    let mut matches = ui
        .tree
        .node_ids()
        .filter_map(|node| ui.base.control(node).and_then(|id| ui.base.state(id)))
        .filter(|state| state.spec().tag == tag)
        .flat_map(|state| {
            parts(state, name).filter(move |&node| state.part_key(node) == Some(key))
        });
    let result = matches
        .next()
        .unwrap_or_else(|| panic!("missing {tag} {name} for {key}"));
    assert!(matches.next().is_none(), "duplicate {tag} {name} for {key}");
    result
}

#[test]
fn narrow_two_x_tabs_roam_and_distinguish_the_pending_preview_from_selection() {
    for (activation, direction, forward) in [
        ("manual", "ltr", NavDirection::Right),
        ("automatic", "rtl", NavDirection::Left),
    ] {
        let mut ui = mount_at(
            TABS,
            &[
                ("picked", "alpha".into()),
                ("activation", activation.into()),
                ("direction", direction.into()),
            ],
            (320.0, 320.0),
            |env| {
                *env = env.with_font_scale(2.0);
                env.high_contrast = true;
            },
        );
        let strip = node(&ui, "tabs_list");
        let alpha = keyed_part(&ui, "tabs", "tab", "alpha");
        let beta = keyed_part(&ui, "tabs", "tab", "beta");
        let disabled = keyed_part(&ui, "tabs", "tab", "disabled");
        let alpha_panel = keyed_part(&ui, "tabs", "panel", "alpha");
        let beta_panel = keyed_part(&ui, "tabs", "panel", "beta");
        assert!(ui.tree.local_bounds(strip).unwrap().width <= 320.0);
        let strip_limit = ui.tree.scroll_limit(strip)[0];
        let overflows = if direction == "rtl" {
            strip_limit < 0.0
        } else {
            strip_limit > 0.0
        };
        assert!(
            overflows,
            "long labels overflow the narrow strip (dir={direction}, limit={strip_limit:?})",
        );
        focus(&mut ui, alpha);
        let dispatch_key = |ui: &mut FretTester, key| {
            let stroke = KeyStroke::logical(key, Default::default());
            assert!(
                ui.dispatch(InputEvent::KeyDown {
                    stroke: stroke.clone(),
                    repeat: false
                })
                .consumed
            );
            ui.dispatch(InputEvent::KeyUp { stroke });
        };
        dispatch_key(&mut ui, KeyCode::Arrow(forward));
        assert_eq!(ui.tree.focused(), Some(beta));
        let native = Projection::new(&ui);
        assert_eq!(native.update.focus, native.id(beta));
        assert!(native.node(disabled).is_disabled());
        if activation == "manual" {
            assert!(ui.take_output().actions.is_empty());
            assert_eq!(ui.tree.state_attr(beta, "data-state"), Some("idle"));
            dispatch_key(&mut ui, KeyCode::Enter);
        }

        let write = commit(&mut ui, "picked", "beta".into());
        assert_eq!(ui.tree.state_attr(beta, "data-state"), Some("pending"));
        // Resolve the initial edit projection before the next clocked frame retires the preview.
        ui.with_mount(|tree, store, _, mount| mount.flush(tree, store))
            .unwrap()
            .unwrap();
        ui.layout();
        assert_eq!(ui.tree.state_attr(alpha, "data-state"), Some("selected"));
        assert_eq!(
            ui.tree
                .style(beta)
                .unwrap()
                .decoration
                .unwrap()
                .border_style,
            BorderStyle::Dashed
        );
        assert_ne!(
            ui.tree.style(alpha).unwrap().background,
            ui.tree.style(beta).unwrap().background
        );
        let native = Projection::new(&ui);
        assert_eq!(native.node(alpha).is_selected(), Some(true));
        assert_eq!(native.node(beta).is_selected(), Some(false));
        assert_eq!(native.node(alpha).controls(), [native.id(alpha_panel)]);
        assert!(native.bridge.published_id(beta_panel).is_none());

        advance(&mut ui, 100);
        assert_eq!(ui.tree.state_attr(beta, "data-state"), Some("idle"));
        assert!(control(&ui, "tabs").edit_key().is_some());
        assert_eq!(Projection::new(&ui).node(alpha).is_selected(), Some(true));
        accept(&mut ui, &write, "beta".into());
        assert_eq!(ui.tree.state_attr(beta, "data-state"), Some("selected"));
        let native = Projection::new(&ui);
        assert_eq!(native.node(beta).is_selected(), Some(true));
        assert_eq!(native.node(beta).controls(), [native.id(beta_panel)]);
        assert!(native.bridge.published_id(alpha_panel).is_none());
        assert!(ui.take_output().actions.is_empty());
    }
}

const CLOSABLE_TABS: &str = r#"@fret(1)
import "@fret-ui/app/themes/light.fret"
import { Tabs, TabItem } from "@fret-ui/app/components/tabs.fret"
extern picked: RowKey?
extern middle: Bool
action close_tab(RowKey) = "tabs.close"
export template Main {
    let extra: List<TabItem> = middle ? [{ id: "draft", label: "Draft", closable: true }] : []
    col { width: 100%; height: 100%; padding: 8px
        Tabs(selected <=> picked, items: [
            { id: "notes", label: "Notes" }, ...extra,
            { id: "locked", label: "Locked", disabled: true },
            { id: "settings", label: "Settings" },
        ]) { on close(key) => emit close_tab(key) }
    }
}
"#;

#[test]
fn closing_an_active_tab_requests_its_key_and_restores_focus_to_the_enabled_successor() {
    let mut ui = mount(
        CLOSABLE_TABS,
        &[("picked", "draft".into()), ("middle", true.into())],
    );
    let draft = keyed_part(&ui, "tabs", "tab", "draft");
    let close = keyed_part(&ui, "tabs", "close", "draft");
    let settings = keyed_part(&ui, "tabs", "tab", "settings");
    focus(&mut ui, draft);
    Projection::new(&ui).invoke(&mut ui, close);
    let actions = ui.take_output().actions;
    let [
        UiAction::Trigger {
            action,
            payload: Some(key),
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("exactly one tab close request: {actions:?}")
    };
    assert_eq!(
        ui.store.action_interner().resolve(*action),
        Some("tabs.close")
    );
    assert_eq!(key.as_str(), Some("draft"));
    assert_eq!(Projection::new(&ui).node(draft).is_selected(), Some(true));

    set(&mut ui, "middle", false);
    assert!(ui.tree.kind(draft).is_none());
    assert_eq!(ui.tree.focused(), Some(settings));
    let fallback = commit(&mut ui, "picked", "settings".into());
    accept(&mut ui, &fallback, "settings".into());
    let native = Projection::new(&ui);
    assert_eq!(native.node(settings).is_selected(), Some(true));
    assert_eq!(native.update.focus, native.id(settings));
    assert!(ui.take_output().actions.is_empty());
}

const NESTED_ACCORDIONS: &str = r#"@fret(1)
import "@fret-ui/app/themes/light.fret"
import { Accordion } from "@fret-ui/app/components/accordion.fret"
export template Main {
    col { width: 100%; height: 100%; padding: 12px
        button("Secondary seat") { key: "peer"; width: 180px; height: 28px }
        Accordion(items: [
            { id: "outer_first", label: "Overview" },
            { id: "outer_last", label: "Advanced" },
        ], expanded: "outer_last") {
            slot content(section) {
                if (section.id == "outer_last") {
                    Accordion(items: [
                        { id: "inner_first", label: "Audio" },
                        { id: "inner_last", label: "Video" },
                        { id: "inner_disabled", label: "Unavailable", disabled: true },
                    ], expanded: "inner_first", heading_level: 4)
                }
            }
        }
    }
}
"#;

#[test]
fn nested_accordion_home_end_stays_in_its_own_group_and_preserves_the_other_seat() {
    let mut ui = mount_at(NESTED_ACCORDIONS, &[], (320.0, 360.0), |env| {
        env.reduced_motion = Some(true)
    });
    let inner_first = keyed_part(&ui, "accordion", "trigger", "inner_first");
    let inner_last = keyed_part(&ui, "accordion", "trigger", "inner_last");
    let outer_first = keyed_part(&ui, "accordion", "trigger", "outer_first");
    let outer_last = keyed_part(&ui, "accordion", "trigger", "outer_last");
    let peer = node(&ui, "peer");
    let second = SeatId(2);
    assert!(ui.tree.set_focus_for_seat(ui.root(), second, peer));
    focus(&mut ui, inner_first);
    for (key, expected) in [(KeyCode::End, inner_last), (KeyCode::Home, inner_first)] {
        assert!(press(&mut ui, key).consumed);
        assert_eq!(ui.tree.focused(), Some(expected));
        let native = Projection::new(&ui);
        assert_eq!(native.update.focus, native.id(expected));
        assert_eq!(native.node(outer_last).is_expanded(), Some(true));
        assert_eq!(native.node(inner_first).is_expanded(), Some(true));
        assert_eq!(ui.tree.focused_for_seat(second), Some(peer));
    }
    focus(&mut ui, outer_first);
    assert!(press(&mut ui, KeyCode::End).consumed);
    assert_eq!(ui.tree.focused(), Some(outer_last));
    assert_eq!(ui.tree.focused_for_seat(second), Some(peer));
    assert!(ui.take_output().actions.is_empty());
}

const CAROUSEL: &str = r#"@fret(1)
import "@fret-ui/app/themes/light.fret"
import { Carousel } from "@fret-ui/app/components/carousel.fret"
extern page: Int
export template Main {
    col { width: 100%; height: 100%; padding: 16px; gap: 16px
        Carousel(page <=> page, autoplay: 120, wrap: true, slides: [
            { id: "a", label: "Intro" }, { id: "b", label: "Details" },
        ])
        button("Outside") { key: "outside"; width: 140px; height: 32px }
    }
}
"#;

fn assert_page(ui: &FretTester, current: i64) {
    assert_eq!(
        control(ui, "carousel").accepted_value().as_i64(),
        Some(current)
    );
    let status = node(ui, "pagination_page");
    assert!(
        matches!(ui.tree.kind(status), Some(NodeKind::Text(text)) if text == &format!("{current} / 2"))
    );
    let dots = parts(control(ui, "carousel"), "dot").collect::<Vec<_>>();
    assert_eq!(dots.len(), 2);
    let native = Projection::new(ui);
    for (index, dot) in dots.into_iter().enumerate() {
        assert_eq!(native.node(dot).role(), Role::Button);
        let active = ui
            .tree
            .semantic_node(dot)
            .unwrap()
            .properties
            .and_then(|properties| properties.current);
        assert_eq!(
            active,
            (index as i64 + 1 == current).then_some(AriaCurrent::Page)
        );
    }
}

#[test]
fn carousel_user_pause_stays_parked_through_hover_focus_and_window_blur() {
    let mut ui = mount(CAROUSEL, &[("page", 1_i64.into())]);
    let next = node(&ui, "carousel_next");
    let outside = node(&ui, "outside");
    let carousel = ui.base.part_owner(next).unwrap().control;
    assert!(matches!(
        timer_wake(&ui),
        WakeDemand::OneShotDeadline { .. }
    ));
    assert!(
        ui.base
            .set_carousel_autoplay_paused(&mut ui.tree, carousel, true)
    );
    let at = center(&ui, next);
    move_pointer(&mut ui, PointerId::Mouse, at, at);
    focus(&mut ui, next);
    for focused in [false, true] {
        ui.dispatch(InputEvent::WindowFocus(focused));
        advance(&mut ui, 300);
        assert_eq!(timer_wake(&ui), WakeDemand::Parked);
        assert!(ui.take_output().actions.is_empty());
    }
    focus(&mut ui, outside);
    let away = center(&ui, outside);
    move_pointer(&mut ui, PointerId::Mouse, at, away);
    advance(&mut ui, 300);
    assert_eq!(ui.base.carousel_autoplay_paused(carousel), Some(true));
    assert_eq!(timer_wake(&ui), WakeDemand::Parked);
    assert!(ui.motion_settlement().settled);
    assert_page(&ui, 1);

    assert!(
        ui.base
            .set_carousel_autoplay_paused(&mut ui.tree, carousel, false)
    );
    assert_eq!(ui.base.carousel_autoplay_paused(carousel), Some(false));
    let WakeDemand::OneShotDeadline { deadline_ns } = timer_wake(&ui) else {
        panic!("resume must schedule one deadline")
    };
    assert_eq!(deadline_ns - ui.tree.frame_monotonic_ns(), 120_000_000);
    advance(&mut ui, 119);
    assert!(ui.take_output().actions.is_empty());
    assert_page(&ui, 1);
    advance(&mut ui, 1);
    let write = commit(&mut ui, "page", 2_i64.into());
    assert_page(&ui, 1);
    accept(&mut ui, &write, 2_i64.into());
    assert_page(&ui, 2);
}

const CAROUSEL_SCROLL: &str = r#"@fret(1)
import "@fret-ui/app/themes/light.fret"
import { Carousel } from "@fret-ui/app/components/carousel.fret"
import { ScrollArea } from "@fret-ui/app/components/scroll_area.fret"
extern page: Int
export template Main {
    col { width: 100%; height: 100%; padding: 16px; direction: "rtl"
        ScrollArea(label: "Gallery scroll") {
            root { width: 330px; height: 200px }
            col { height: 520px; flex-shrink: 0
                Carousel(page <=> page, slides: [{ id: "a", label: "Intro" }, { id: "b", label: "Details" }]) {
                    slot content(slide) {
                        box { width: 100%; height: 112px
                            text(slide.label) { pointer-filter: "ignore-tree" }
                        }
                    }
                }
                text("Further information")
            }
        }
    }
}
"#;

#[test]
fn rtl_carousel_yields_vertical_touch_to_scroll_and_uses_horizontal_touch_for_pages() {
    let mut ui = mount(CAROUSEL_SCROLL, &[("page", 1_i64.into())]);
    let viewport = node(&ui, "scroll_area_viewport");
    let slide = parts(control(&ui, "carousel"), "slide")
        .find(|&node| ui.tree.state_attr(node, "data-active") == Some("true"))
        .expect("active carousel slide");
    let start = center(&ui, slide);
    let id = PointerId::Touch(1);
    let down = PointerPhase::Down(PointerButton::Primary);
    let up = PointerPhase::Up(PointerButton::Primary);
    assert!(ui.tree.resolved_layout_direction(slide).is_rtl());
    assert!(ui.tree.scroll_limit(viewport)[1] > 0.0);
    ui.dispatch(down.at(id, start));
    let scroll_end = [start[0], start[1] - 48.0];
    move_pointer(&mut ui, id, start, scroll_end);
    assert_eq!(ui.tree.pointer_capture(id).unwrap().target, viewport);
    ui.dispatch(up.at(id, scroll_end));
    frame(&mut ui);
    assert!(ui.tree.scroll_offset(viewport)[1] > 0.0);
    assert!(ui.take_output().actions.is_empty());
    assert_page(&ui, 1);

    assert!(ui.tree.set_scroll_offset(viewport, [0.0, 0.0]));
    frame(&mut ui);
    let start = center(&ui, slide);
    ui.dispatch(down.at(id, start));
    let next = [start[0] + 68.0, start[1]];
    move_pointer(&mut ui, id, start, next);
    ui.dispatch(up.at(id, next));
    frame(&mut ui);
    let write = commit(&mut ui, "page", 2_i64.into());
    accept(&mut ui, &write, 2_i64.into());
    assert_page(&ui, 2);
    assert_eq!(ui.tree.scroll_offset(viewport), [0.0, 0.0]);
    assert!(ui.tree.pointer_capture(id).is_none());
}

#[test]
fn disabling_file_dropzone_during_external_hover_blocks_the_drop() {
    let mut ui = mount(
        r#"@fret(1)
import "@fret-ui/app/themes/light.fret"
import { FileDropzone } from "@fret-ui/app/components/file_dropzone.fret"
extern locked: Bool
export template Main {
    FileDropzone(disabled: locked)
}
"#,
        &[("locked", false.into())],
    );
    let zone = node(&ui, "file_dropzone");
    let point = super::center(&ui, zone);
    let paths = vec!["sample.png".into()];
    ui.dispatch(InputEvent::ExternalFileHover {
        paths: paths.clone(),
        point,
    });
    frame(&mut ui);
    assert!(
        ui.tree
            .pseudo_state(zone)
            .contains(fret_core::PseudoState::DRAG_OVER)
    );
    set(&mut ui, "locked", true);
    assert!(
        !ui.tree
            .pseudo_state(zone)
            .contains(fret_core::PseudoState::DRAG_OVER)
    );
    ui.dispatch(InputEvent::ExternalFileDrop {
        paths: paths.clone(),
        point,
    });
    assert!(ui.take_output().actions.is_empty());

    set(&mut ui, "locked", false);
    ui.dispatch(InputEvent::ExternalFileHover {
        paths: paths.clone(),
        point,
    });
    ui.dispatch(InputEvent::ExternalFileDrop {
        paths: paths.clone(),
        point,
    });
    let [
        UiAction::ExternalFileDrop {
            target,
            paths: received,
            ..
        },
    ]: [_; 1] = ui.take_output().actions.try_into().unwrap()
    else {
        panic!("the enabled drop must emit exactly one file-list action");
    };
    assert_eq!(target, zone);
    assert_eq!(received, paths);
}

#[test]
fn controlled_collapsible_restores_focus_before_its_contents_stop_painting() {
    let mut ui = mount_at(
        r#"@fret(1)
import "@fret-ui/app/themes/light.fret"
import { Collapsible } from "@fret-ui/app/components/accordion.fret"
extern shown: Bool
export template Main {
    col { width: 100%; gap: 8px
        Collapsible(open <=> shown, label: "Settings") {
            button("Inside") { key: "inside"; height: 36px }
        }
    }
}
"#,
        &[("shown", true.into())],
        super::SIZE,
        |env| env.reduced_motion = Some(true),
    );
    let trigger = node(&ui, "collapsible_toggle");
    let inside = node(&ui, "inside");
    focus(&mut ui, inside);
    let native = Projection::new(&ui);
    assert_eq!(native.update.focus, native.id(inside));
    set(&mut ui, "shown", false);
    let native = Projection::new(&ui);
    assert_eq!(native.node(trigger).is_expanded(), Some(false));
    assert_eq!(ui.tree.focused(), Some(trigger));
    assert_eq!(native.update.focus, native.id(trigger));
    assert!(!ui.tree.is_painted(inside));
    assert!(ui.take_output().actions.is_empty());
}

#[test]
fn shrinking_pagination_retires_focused_page_and_tabs_to_a_live_destination() {
    let mut ui = mount(
        r#"@fret(1)
import "@fret-ui/app/themes/light.fret"
import { Pagination } from "@fret-ui/app/components/pagination.fret"
extern page: Int
extern count: Int
export template Main {
    Pagination(page <=> page, page_count: count)
}
"#,
        &[("page", 6_i64.into()), ("count", 6_i64.into())],
    );
    let page = |ui: &FretTester, label| super::one(ui, fret_test::Finder::Label(label));
    let removed = page(&ui, "Page 6");
    focus(&mut ui, removed);
    set(&mut ui, "count", 2_i64);
    assert!(ui.tree.kind(removed).is_none());
    assert_ne!(ui.tree.focused(), Some(removed));
    assert!(
        matches!(ui.tree.kind(node(&ui, "pagination_page")), Some(NodeKind::Text(value)) if value.as_str() == "2 / 2")
    );
    assert_eq!(
        Projection::new(&ui)
            .node(page(&ui, "Page 2"))
            .aria_current(),
        Some(fret_a11y::accesskit::AriaCurrent::Page)
    );
    press(&mut ui, KeyCode::Tab);
    let recovered = ui.tree.focused().expect("Tab recovers a live page target");
    let native = Projection::new(&ui);
    assert_eq!(native.update.focus, native.id(recovered));
    assert!(!native.node(recovered).is_disabled());
    assert!(ui.take_output().actions.is_empty());
}
