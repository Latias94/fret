#![cfg(feature = "atlas")]

use std::fmt::Write;

use fret_data::asset::AssetUri;
use fret_data::atlas::{AtlasPage, AtlasRect, AtlasSlice, AtlasSprite, ResourceMap};
use fret_render::{Affine2d, NineSliceInsets, Rect, UvRect};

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
    )
    .unwrap();

    assert_eq!(map.pages()[1].image.as_str(), "@hud/atlases/ui_3.png");
    assert_eq!(map.pages()[1].size, [64, 32]);
    let panel = map.sprite("panel").unwrap();
    assert_eq!(panel.page, 1);
    assert_eq!(panel.source_size, [16, 16]);
    let panel = map
        .placement("panel", Rect::new(8.0, 4.0, 80.0, 60.0))
        .unwrap();
    assert_eq!(panel.bounds, Rect::new(8.0, 4.0, 80.0, 60.0));
    assert_eq!(panel.transform, Affine2d::IDENTITY);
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
    let badge = map
        .placement("badge", Rect::new(0.0, 0.0, 8.0, 8.0))
        .unwrap();
    assert_eq!(badge.page, 0);
    assert_eq!(badge.uv, UvRect::FULL);
    assert_eq!(badge.nine_slice, None);
}

#[test]
fn tex_packer_rejects_invalid_geometry_and_slice_caps() {
    let descriptor = AssetUri::new("ui/panels.json").unwrap();
    let parse = |frame| {
        let json = format!(
            r#"{{"pages":[{{"id":0,"width":32,"height":32,"frames":[
                {{"key":"panel","frame":{frame}}}
            ]}}]}}"#
        );
        ResourceMap::from_tex_packer(&descriptor, json.as_bytes())
    };
    let map = parse(r#"{"x":0,"y":0,"w":32,"h":32}"#).unwrap();
    assert_eq!(map.pages()[0].image.as_str(), "ui/panels.png");
    for frame in [
        r#"{"x":0,"y":0,"w":0,"h":32}"#,
        r#"{"x":31,"y":0,"w":2,"h":32}"#,
        r#"{"x":4294967295,"y":0,"w":2,"h":32}"#,
        r#"{"x":0,"y":0,"w":32,"h":32},"trimmed":true"#,
        r#"{"x":0,"y":0,"w":8,"h":6},"rotated":true,"trimmed":true,
            "sourceSize":{"w":16,"h":16},"spriteSourceSize":{"x":2,"y":4,"w":8,"h":6}"#,
        r#"{"x":0,"y":0,"w":6,"h":8},"trimmed":true,
            "sourceSize":{"w":16,"h":16},"spriteSourceSize":{"x":2,"y":9,"w":6,"h":8}"#,
        r#"{"x":0,"y":0,"w":6,"h":8},"trimmed":false,
            "sourceSize":{"w":16,"h":16},"spriteSourceSize":{"x":2,"y":4,"w":6,"h":8}"#,
        r#"{"x":0,"y":0,"w":32,"h":32},"nineSlice":{"left":16,"right":16,"top":2,"bottom":2}"#,
        r#"{"x":0,"y":0,"w":32,"h":32},"threeSlice":{"axis":"vertical","start":31,"end":1}"#,
        r#"{"x":0,"y":0,"w":32,"h":32},"threeSlice":{"axis":"horizontal","start":1,"end":2},
            "nineSlice":{"left":2,"right":2,"top":2,"bottom":2}"#,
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
    )
    .unwrap();

    let sprites: Vec<_> = map
        .sprites()
        .map(|(name, sprite)| (name, sprite.page))
        .collect();
    assert_eq!(sprites, [("alpha", 1), ("middle", 0), ("zeta", 0)]);
}

#[test]
fn trimmed_rotated_sprite_round_trips_with_draw_placement_and_three_slice() {
    let descriptor = AssetUri::new("@game/hud/atlases/ui.json").unwrap();
    let map = ResourceMap::from_tex_packer(
        &descriptor,
        br#"{
            "pages": [{"id": 8, "width": 32, "height": 16, "image": "../images/panel.png",
                "frames": [{"key": "panel", "frame": {"x": 8, "y": 4, "w": 8, "h": 6},
                    "rotated": true, "trimmed": true, "sourceSize": {"w": 16, "h": 16},
                    "spriteSourceSize": {"x": 2, "y": 4, "w": 6, "h": 8},
                    "threeSlice": {"axis": "horizontal", "start": 1, "end": 2}}]}]
        }"#,
    )
    .unwrap();
    assert_eq!(map.pages()[0].image.as_str(), "@game/hud/images/panel.png");
    let panel = map.sprite("panel").unwrap();
    assert_eq!(panel.source_size, [16, 16]);
    assert_eq!(panel.trim_offset, [2, 4]);
    assert!(panel.rotated && panel.is_trimmed());
    assert_eq!(
        panel.slice,
        Some(AtlasSlice::Horizontal { left: 1, right: 2 })
    );

    let cooked = serde_json::to_value(&map).unwrap();
    assert_eq!(cooked["sprites"]["panel"]["page"], 0);
    assert!(cooked["sprites"]["panel"].get("texture").is_none());
    assert!(cooked["pages"][0].get("texture").is_none());
    let restored: ResourceMap = serde_json::from_value(cooked).unwrap();
    assert_eq!(restored, map.clone());

    let placed = restored
        .placement("panel", Rect::new(100.0, 200.0, 80.0, 64.0))
        .unwrap();
    assert_eq!(placed.page, 0);
    assert_eq!(placed.bounds, Rect::new(0.0, 0.0, 32.0, 30.0));
    assert_eq!(placed.transform.point([0.0, 0.0]), [110.0, 248.0]);
    assert_eq!(placed.transform.point([32.0, 0.0]), [110.0, 216.0]);
    assert_eq!(placed.transform.point([0.0, 30.0]), [140.0, 248.0]);
    assert_eq!(placed.transform.point([32.0, 30.0]), [140.0, 216.0]);
    assert_eq!(
        placed.uv,
        UvRect {
            u0: 0.25,
            v0: 0.25,
            u1: 0.5,
            v1: 0.625
        }
    );
    assert_eq!(
        placed.nine_slice,
        Some(NineSliceInsets {
            top: 1.0,
            bottom: 2.0,
            ..Default::default()
        })
    );
}

#[test]
fn builder_and_cooked_deserialization_validate_the_same_atlas() {
    assert!(ResourceMap::builder().build().is_err());
    let mut builder = ResourceMap::builder();
    let image = AssetUri::new("ui/panels.png").unwrap();
    assert!(
        builder
            .add_page(AtlasPage {
                image: image.clone(),
                size: [0, 16]
            })
            .is_err()
    );
    let page = builder
        .add_page(AtlasPage {
            image,
            size: [16, 16],
        })
        .unwrap();
    assert_eq!(page, 0);
    let sprite = AtlasSprite {
        page,
        frame: AtlasRect {
            x: 0,
            y: 0,
            width: 16,
            height: 16,
        },
        source_size: [16, 16],
        trim_offset: [0, 0],
        rotated: false,
        slice: Some(AtlasSlice::Vertical { top: 2, bottom: 3 }),
    };
    for invalid in [
        AtlasSprite { page: 1, ..sprite },
        AtlasSprite {
            trim_offset: [1, 0],
            ..sprite
        },
        AtlasSprite {
            slice: Some(AtlasSlice::Vertical {
                top: u32::MAX,
                bottom: 3,
            }),
            ..sprite
        },
    ] {
        assert!(builder.add_sprite("panel", invalid).is_err());
    }
    assert!(builder.add_sprite("", sprite).is_err());
    builder.add_sprite("panel", sprite).unwrap();
    assert!(
        builder
            .add_sprite(
                "panel",
                AtlasSprite {
                    slice: None,
                    ..sprite
                }
            )
            .is_err()
    );
    let map = builder.build().unwrap();
    assert_eq!(map.sprite("panel"), Some(sprite));
    let placed = map
        .placement("panel", Rect::new(0.0, 0.0, 32.0, 48.0))
        .unwrap();
    assert_eq!(
        placed.nine_slice,
        Some(NineSliceInsets {
            top: 2.0,
            bottom: 3.0,
            ..Default::default()
        })
    );

    let cooked = serde_json::to_value(&map).unwrap();
    let mut invalid = cooked.clone();
    invalid["sprites"]["panel"]["page"] = 1.into();
    assert!(serde_json::from_value::<ResourceMap>(invalid).is_err());
    let mut invalid = cooked.clone();
    invalid["pages"][0]["size"][0] = 0.into();
    assert!(serde_json::from_value::<ResourceMap>(invalid).is_err());
    let mut invalid = cooked;
    invalid["pages"][0]["image"] = "../panels.png".into();
    assert!(serde_json::from_value::<ResourceMap>(invalid).is_err());
}

#[test]
fn tex_packer_rejects_duplicate_names_and_package_escape() {
    let descriptor = AssetUri::new("@hud/ui/panels.json").unwrap();
    for json in [
        r#"{"frames":{
            "badge":{"frame":{"x":0,"y":0,"w":2,"h":2}},
            "badge":{"frame":{"x":1,"y":0,"w":2,"h":2}}
        },"meta":{"size":{"w":8,"h":8}}}"#,
        r#"{"pages":[{"id":0,"width":8,"height":8,"frames":[
            {"key":"badge","frame":{"x":0,"y":0,"w":2,"h":2}}]},
            {"id":1,"width":8,"height":8,"frames":[
            {"key":"badge","frame":{"x":0,"y":0,"w":2,"h":2}}]}]}"#,
        r#"{"pages":[{"id":0,"width":8,"height":8,"frames":[]},
            {"id":0,"width":8,"height":8,"frames":[]}]}"#,
        r#"{"pages":[{"id":0,"width":8,"height":8,"image":"../../panels.png","frames":[]}]}"#,
    ] {
        assert!(
            ResourceMap::from_tex_packer(&descriptor, json.as_bytes()).is_err(),
            "accepted {json}"
        );
    }
}

#[test]
fn tex_packer_limits_json_bytes_pages_and_total_frames() {
    let descriptor = AssetUri::new("panels.json").unwrap();
    let expect_limit = |json: &[u8], limit: &str| {
        let error = ResourceMap::from_tex_packer(&descriptor, json)
            .err()
            .unwrap();
        assert!(error.to_string().contains(limit), "{error}");
    };
    expect_limit(&vec![b' '; (16 << 20) + 1], "JSON byte limit");
    let mut pages = String::from(r#"{"pages":["#);
    for id in 0..=1 << 16 {
        if id != 0 {
            pages.push(',');
        }
        write!(pages, r#"{{"id":{id},"width":8,"height":8,"frames":[]}}"#).unwrap();
    }
    pages.push_str("]}");
    expect_limit(pages.as_bytes(), "page count limit");

    let mut frames = String::from(r#"{"pages":["#);
    for page in 0..2 {
        if page != 0 {
            frames.push(',');
        }
        write!(frames, r#"{{"id":{page},"width":8,"height":8,"frames":["#).unwrap();
        for sprite in 0..((1 << 15) + page) {
            if sprite != 0 {
                frames.push(',');
            }
            write!(
                frames,
                r#"{{"key":"p{page}-{sprite}","frame":{{"x":0,"y":0,"w":2,"h":2}}}}"#,
            )
            .unwrap();
        }
        frames.push_str("]}");
    }
    frames.push_str("]}");
    expect_limit(frames.as_bytes(), "sprite count limit");
}
