use std::time::Duration;

use fret_data::DataStore;
use fret_datetime::{
    CalendarLocaleLabels, CalendarOptions, CalendarState, Date, mount::publish_calendar,
};
use fret_render::BorderStyle;
use fret_test::FretTester;

use super::{LiveAccess, bind_date, click, date_part, mount, present};

#[test]
fn calendar_navigation_has_a_dashed_edge_at_the_range_limit_in_high_contrast() {
    let start = Date::new(Date::MAX.year(), 11, 14).unwrap();
    let mut calendar = CalendarState::new(start, CalendarOptions::default());
    let labels = CalendarLocaleLabels::default();
    let mut store = DataStore::new();
    let path = store.path("month");
    assert!(publish_calendar(&mut store, path, &calendar, &labels));
    let mut ui = mount(
        r#"@fret(1)

import { light } from "@fret_ui/app/themes/light.fret"

import { high_contrast } from "@fret_ui/app/themes/high_contrast.fret"

import { Calendar, CalendarView } from "@fret_ui/app/components/calendar.fret"

extern readonly month: CalendarView

export component Main() {
    Calendar(view: month)
}
"#,
        store,
        true,
    );
    present(&mut ui);
    let mut binding = bind_date(&mut ui, "calendar");
    let next = date_part(&binding, "next_month");
    let mut project = |ui: &mut FretTester, calendar: &CalendarState| {
        ui.pump_with_mount_deltas(Duration::ZERO, |tree, _, mount, delta| {
            binding.sync(tree, mount, delta);
        })
        .unwrap();
        ui.with_mount(|tree, store, _, mounted| {
            assert!(binding.project_calendar(tree, store, mounted, calendar, &labels));
        })
        .unwrap();
        present(ui);
    };
    project(&mut ui, &calendar);
    let enabled = ui.tree.style(next).unwrap();
    let mut live = LiveAccess::new(&ui);
    assert!(!live.node(next).data().is_disabled());
    assert_eq!(click(&mut ui, next), Some(next));
    calendar.navigate_page(true, false);
    assert!(publish_calendar(&mut ui.store, path, &calendar, &labels));
    project(&mut ui, &calendar);
    let disabled = ui.tree.style(next).unwrap();
    assert_eq!(enabled.opacity, disabled.opacity);
    assert_ne!(
        enabled.decoration.map(|paint| paint.border_style),
        Some(BorderStyle::Dashed)
    );
    assert_eq!(
        disabled.decoration.unwrap().border_style,
        BorderStyle::Dashed
    );
    assert!(disabled.border_width > 0.0 && disabled.border_color.a > 0.0);
    live.replay(&ui);
    assert!(live.node(next).data().is_disabled());
    assert_eq!(click(&mut ui, next), None);
}
