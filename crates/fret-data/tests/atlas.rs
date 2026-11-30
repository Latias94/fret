#![cfg(feature = "atlas")]

use fret_data::asset::AssetUri;
use fret_data::atlas::ResourceMap;
use fret_render::{NineSliceInsets, TextureId, UvRect};

#[test]
fn tex_packer_hash_uses_each_pages_dimensions_for_region_and_insets() {
    let descriptor = AssetUri::new("@hud/atlases/ui.json").unwrap();
    let map = ResourceMap::from_tex_packer(
        &descriptor,
        br#"{
            "frames": {
                "panel": {
                    "frame": {"x": 32, "y": 8, "w": 16, "h": 16},
                    "page": 3, "pageSize": {"w": 64, "h": 32},
                    "nineSlice": {"left": 2, "top": 3, "right": 4, "bottom": 5}
                },
                "badge": {"frame": {"x": 0, "y": 0, "w": 8, "h": 8},
                          "page": 1, "pageSize": {"w": 8, "h": 8}}
            }
        }"#,
        TextureId(7),
    )
    .unwrap();

    assert_eq!(map.pages()[1].image.as_str(), "@hud/atlases/ui_3.png");
    assert_eq!(map.pages()[1].size, [64, 32]);
    let panel = map.sprite("panel").unwrap();
    assert_eq!(panel.texture, TextureId(8));
    assert_eq!(
        panel.uv,
        UvRect {
            u0: 0.5,
            v0: 0.25,
            u1: 0.75,
            v1: 0.75,
        },
    );
    assert_eq!(
        panel.nine_slice,
        Some(NineSliceInsets {
            left: 2.0,
            top: 3.0,
            right: 4.0,
            bottom: 5.0,
            inset_scale: 1.0,
        })
    );
    let badge = map.sprite("badge").unwrap();
    assert_eq!(badge.texture, TextureId(7));
    assert_eq!(badge.uv, UvRect::FULL);
    assert_eq!(badge.nine_slice, None);
}

#[test]
fn tex_packer_array_rejects_regions_the_sprite_renderer_cannot_represent() {
    let descriptor = AssetUri::new("ui/panels.json").unwrap();
    let parse = |frame| {
        let json = format!(
            r#"{{"pages":[{{"id":0,"width":32,"height":32,"frames":[
                {{"key":"panel","frame":{frame}}}
            ]}}]}}"#
        );
        ResourceMap::from_tex_packer(&descriptor, json.as_bytes(), TextureId(1))
    };
    let map = parse(r#"{"x":0,"y":0,"w":32,"h":32}"#).unwrap();
    assert_eq!(map.pages()[0].image.as_str(), "ui/panels.png");
    assert_eq!(map.sprite("panel").unwrap().uv, UvRect::FULL);
    for frame in [
        r#"{"x":31,"y":0,"w":2,"h":32}"#,
        r#"{"x":4294967295,"y":0,"w":2,"h":32}"#,
        r#"{"x":0,"y":0,"w":32,"h":32},"rotated":true"#,
        r#"{"x":0,"y":0,"w":32,"h":32},"trimmed":true"#,
        r#"{"x":0,"y":0,"w":32,"h":32},"nineSlice":{"left":16,"right":16,"top":2,"bottom":2}"#,
    ] {
        assert!(parse(frame).is_err(), "accepted {frame}");
    }
}

#[test]
fn sprites_iterate_by_name_across_pages() {
    let descriptor = AssetUri::new("ui/panels.json").unwrap();
    let map = ResourceMap::from_tex_packer(
        &descriptor,
        br#"{
            "pages": [
                {"id": 9, "width": 8, "height": 8, "frames": [
                    {"key": "alpha", "frame": {"x": 0, "y": 0, "w": 8, "h": 8}}
                ]},
                {"id": 1, "width": 16, "height": 8, "frames": [
                    {"key": "zeta", "frame": {"x": 0, "y": 0, "w": 8, "h": 8}},
                    {"key": "middle", "frame": {"x": 8, "y": 0, "w": 8, "h": 8}}
                ]}
            ]
        }"#,
        TextureId(7),
    )
    .unwrap();

    let sprites: Vec<_> = map
        .sprites()
        .map(|(name, sprite)| (name, sprite.texture))
        .collect();
    assert_eq!(
        sprites,
        [
            ("alpha", TextureId(8)),
            ("middle", TextureId(7)),
            ("zeta", TextureId(7)),
        ]
    );
}
