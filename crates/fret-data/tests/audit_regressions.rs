#![cfg(feature = "source")]

use fret_core::{
    CursorIcon, SeatId, UiTree,
    layout::{LayoutPass, ViewportMetrics},
    paint::{PaintCache, extract_draw_list},
    text::TextLayoutCache,
};
use fret_data::{
    DataStore, UiValue,
    runtime::{BundleMountOptions, FretBundle},
};
use fret_render::{Color, DrawCmd, DrawList};

fn compile_app(source: &str) -> FretBundle {
    FretBundle::compile_single_module(source)
        .unwrap_or_else(|error| panic!("compile failed: {error:?}"))
}

#[test]
fn parent_disabled_inheritance_survives_child_disabled_false_in_style_cascade() {
    let bundle = compile_app(
        r#"@fret(1)
export component App() {
    col &parent(disabled: true) {
        frame &child(w: 40dp, h: 40dp, disabled: false, opacity: 1.0) {
            when .disabled {
                opacity: 0.25
            }
        }
    }
}
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = bundle
        .mount("App", &mut tree, &mut store, BundleMountOptions::default())
        .unwrap();
    let child = mounted.named_node("child").unwrap();
    assert_eq!(tree.style(child).unwrap().opacity, 0.25);
}

#[test]
fn pixel_snap_keywords_string_cursor_and_reduced_motion_reduce_project_cleanly() {
    let bundle = compile_app(
        r#"@fret(1)
keyframes pulse {
    from { opacity: 0.5 }
    to { opacity: 1.0 }
}

export component App() {
    col {
        frame &none_snap(w: 40dp, h: 40dp, pixel_snap: .none, cursor: "pointer")
            @animation(frames: pulse, duration: 100ms, track: "in", reduced_motion: .reduce)
        frame &auto_snap(w: 40dp, h: 40dp, pixel_snap: .auto)
    }
}
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = bundle
        .mount("App", &mut tree, &mut store, BundleMountOptions::default())
        .unwrap();
    let none_snap = mounted.named_node("none_snap").unwrap();
    let auto_snap = mounted.named_node("auto_snap").unwrap();
    assert_eq!(tree.style(none_snap).unwrap().pixel_snap, Some(false));
    assert_eq!(
        tree.style(none_snap).unwrap().cursor,
        Some(CursorIcon::Pointer)
    );
    assert_eq!(tree.style(auto_snap).unwrap().pixel_snap, None);
}

#[test]
fn border_width_updates_do_not_clobber_independent_border_color_precedence() {
    let bundle = compile_app(
        r#"@fret(1)
export component App() {
    frame &card(
        w: 80dp,
        h: 40dp,
        border_width: 2dp,
        border_start_color: #ff0000,
        border_left_color: #0000ff,
        border_start_width: 4dp,
    )
}
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = bundle
        .mount("App", &mut tree, &mut store, BundleMountOptions::default())
        .unwrap();
    let card = mounted.named_node("card").unwrap();
    let mut text = TextLayoutCache::new();
    tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 200.0])));
    let mut cache = PaintCache::new();
    let mut list = DrawList::new();
    extract_draw_list(&tree, mounted.root(), &mut text, &mut cache, 1.0, &mut list);
    let border_colors = list
        .commands()
        .iter()
        .find_map(|command| match command {
            DrawCmd::SdfQuad {
                paint: Some(paint), ..
            } => list
                .quad_paint(*paint)
                .and_then(|quad| quad.decoration)
                .and_then(|id| list.decoration(id))
                .and_then(|decoration| decoration.border_colors),
            _ => None,
        })
        .expect("painted quad with per-edge border_colors");
    let left = border_colors.left;
    assert!(
        left.b > 0.9 && left.r < 0.1,
        "border_left_color (#0000ff) must stay winner over earlier border_start_color (#ff0000) despite later border_start_width; got {left:?}"
    );
    let _ = card;
}

#[test]
fn record_spread_allows_subsequent_explicit_field_override() {
    let bundle = compile_app(
        r#"@fret(1)
struct ThemeChip {
    label: String
    tint: Color
}

export component App() {
    let base: ThemeChip = { label: "base", tint: #ff0000 }
    let next: ThemeChip = { ...base, tint: #00ff00 }
    frame &chip(w: 40dp, h: 40dp, bg: next.tint)
}
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = bundle
        .mount("App", &mut tree, &mut store, BundleMountOptions::default())
        .unwrap();
    let chip = mounted.named_node("chip").unwrap();
    assert_eq!(
        tree.style(chip).unwrap().background,
        Color::from_srgb8(0x00, 0xff, 0x00, 0xff)
    );
}

#[test]
fn visual_from_rtl_wins_over_local_ltr_and_tracks_source_direction_changes() {
    let bundle = compile_app(
        r#"@fret(1)
extern flip: Bool = "dir.flip"

export component App() {
    col {
        frame &src(w: 20dp, h: 20dp, direction: flip ? .rtl : .ltr)
        frame &dst(w: 20dp, h: 20dp, direction: .ltr, opacity: 1.0)
            @visual_from(&src, .rtl) {
            when .rtl {
                opacity: 0.5
            }
        }
    }
}
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let flip = store.path("dir.flip");
    assert!(store.set(flip, UiValue::Bool(true)));
    let mut mounted = bundle
        .mount(
            "App",
            &mut tree,
            &mut store,
            BundleMountOptions {
                extern_paths: &[flip],
                ..Default::default()
            },
        )
        .unwrap();
    let dst = mounted.named_node("dst").unwrap();
    assert_eq!(tree.style(dst).unwrap().opacity, 0.5);

    assert!(store.set(flip, UiValue::Bool(false)));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(dst).unwrap().opacity, 1.0);
}

#[test]
fn retained_input_seat_reload_reports_delta_and_cross_tree_scope_query_is_rejected() {
    let v1 = compile_app(
        r#"@fret(1)
export component App() {
    col &hud @input_seat(.hud) {
        row &panel(w: 40dp, h: 20dp)
    }
}
"#,
    );
    let v2 = compile_app(
        r#"@fret(1)
export component App() {
    col &hud @input_seat(.hud) {
        row &panel(w: 40dp, h: 20dp) @input_seat(.player)
    }
}
"#,
    );
    let mut tree = UiTree::new();
    let other_tree = UiTree::new();
    let mut store = DataStore::new();
    let hud_seat = SeatId::PRIMARY;
    let player_seat = SeatId(2);
    let roles = [("hud".into(), hud_seat), ("player".into(), player_seat)];
    let options = BundleMountOptions {
        input_roles: &roles,
        presentation_seat: hud_seat,
        ..Default::default()
    };
    let mut mounted = v1.mount("App", &mut tree, &mut store, options).unwrap();
    let panel = mounted.named_node("panel").unwrap();
    let _ = mounted.take_delta();
    assert_eq!(mounted.input_scope_seat(&tree, panel), Some(hud_seat));
    assert_eq!(mounted.input_scope_seat(&other_tree, panel), None);

    mounted
        .reload(&v2, "App", &mut tree, &mut store, options)
        .unwrap();
    let delta = mounted.take_delta();
    assert!(
        delta.props_changed.contains(&panel),
        "retained node gaining @input_seat must appear in props_changed delta: {delta:?}"
    );
    assert_eq!(mounted.input_scope_seat(&tree, panel), Some(player_seat));
}
