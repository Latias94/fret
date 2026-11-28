use fret_core::{ActionId, ActionInterner, Ray3, WorldUiQuad, ray_plane_to_ui_point};

#[test]
fn ray_plane_projects_3d_ray_into_ui_pixels() {
    let quad = WorldUiQuad {
        origin: [0.0, 0.0, -2.0],
        right: [1.0, 0.0, 0.0],
        down: [0.0, -1.0, 0.0],
        width_px: 400.0,
        height_px: 200.0,
        pixels_per_unit: 100.0,
    };
    let hit = ray_plane_to_ui_point(
        Ray3 {
            origin: [0.0, 0.0, 0.0],
            dir: [0.0, 0.0, -1.0],
        },
        quad,
    );
    assert_eq!(hit, Some((200.0, 100.0)));

    let miss = ray_plane_to_ui_point(
        Ray3 {
            origin: [5.0, 0.0, 0.0],
            dir: [0.0, 0.0, -1.0],
        },
        quad,
    );
    assert_eq!(miss, None);
}

#[test]
fn action_names_have_stable_identifiers() {
    let mut actions = ActionInterner::default();
    let open = actions.intern("menu.open");
    assert_ne!(open, actions.intern("menu.close"));
    assert_eq!(actions.intern("menu.open"), open);
    assert_eq!(actions.resolve(open), Some("menu.open"));
    assert_eq!(actions.resolve(ActionId(u32::MAX)), None);
}
