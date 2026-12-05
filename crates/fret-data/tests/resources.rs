use fret_core::layout::{LayoutPass, ViewportMetrics};
use fret_core::paint::{PaintCache, extract_draw_list};
use fret_core::text::TextLayoutCache;
use fret_core::{NodeId, NodeKind, PseudoState, UiTree};
use fret_data::asset::{
    AssetBytes, AssetProvider, AssetRef, AssetStatus, AssetUri, CompositeAssetProvider,
    LoadOutcome, MemoryAssetProvider, load_blueprint_with_policy, poll_asset,
};
use fret_data::patch::{mount_blueprint, patch_blueprint};
use fret_data::{
    BlueprintDraft, DataStore, MountId, NodeAddress, PatchOp, PropExpr, ResourceStatus,
    SandboxPolicy, TextureResolution, UiValue, ValidationKind, parse_blueprint,
};
use fret_render::{Color, DrawCmd, DrawList, TextureId};

#[test]
fn texture_uri_literals_use_the_tag_schema() {
    let document = parse_blueprint(
        r#"
        @fret(1)

        style (.thumbnail) {
            texture: "asset://sprites/hero.png"
        }
        style (box.thumbnail) {
            texture: "asset://sprites/hero.png"
        }
        template Main {
            sprite {
                texture: "asset://sprites/hero.png"
            }
            nine_slice {
                texture: "ninepatch://ui/panel.png"
            }
            viewport {
                atlas: "rt://view"
            }
            box {
                texture: "asset://sprites/hero.png"
            }
        }
        "#,
    )
    .unwrap();
    let [sprite, nine_slice, viewport, inert] = document.declarations[2].children.as_slice() else {
        panic!("expected four elements");
    };
    for (element, property, expected) in [
        (sprite, "texture", "asset://sprites/hero.png"),
        (nine_slice, "texture", "ninepatch://ui/panel.png"),
        (viewport, "atlas", "rt://view"),
    ] {
        assert!(matches!(
            &element.prop(property).unwrap().value,
            PropExpr::Asset(reference) if reference.as_str() == expected
        ));
    }
    assert_eq!(
        inert.prop("texture").unwrap().value,
        PropExpr::Literal(UiValue::from("asset://sprites/hero.png"))
    );
    assert!(matches!(
        document.declarations[0].children[0].arg(0).unwrap().value,
        PropExpr::Asset(_)
    ));
    assert!(matches!(
        document.declarations[1].children[0].arg(0).unwrap().value,
        PropExpr::Asset(_)
    ));
}

#[test]
fn general_asset_properties_used_by_bindgen_still_enter_the_manifest() {
    let document = parse_blueprint(
        r#"
@fret(1)

template Main {
    box {
        font: "a"
        font-src: "b"
        image: "c"
        src: "d"
    }
}
"#,
    )
    .unwrap();
    let assets = document.extract_manifest().unwrap().assets;
    for name in ["a", "b", "c", "d"] {
        assert!(assets.iter().any(|asset| asset.name == name), "{name}");
    }
}

#[test]
fn scheme_paths_are_canonical_and_stay_within_their_root() {
    let base = AssetUri::new("plugin+media.v2-1://ui/./views//main.fret").unwrap();
    assert_eq!(base.scheme(), Some("plugin+media.v2-1"));
    assert_eq!(base.scheme_path(), Some("ui/views/main.fret"));
    assert_eq!(base.package_id(), None);
    assert_eq!(base.as_str(), "plugin+media.v2-1://ui/views/main.fret");
    assert_eq!(
        base.resolve(&AssetRef::new("../sprites/hero.png").unwrap())
            .unwrap()
            .as_str(),
        "plugin+media.v2-1://ui/sprites/hero.png"
    );
    assert_eq!(
        base.resolve(&AssetRef::new("@kit/assets/hero.png").unwrap())
            .unwrap()
            .as_str(),
        "@kit/assets/hero.png"
    );
    assert!(
        base.resolve(&AssetRef::new("../../hero.png").unwrap())
            .is_err()
    );
    assert_eq!(
        AssetUri::new("@kit/assets/hero.png").unwrap().scheme_path(),
        None
    );
    let scope = AssetUri::new("rt://preview").unwrap();
    assert_eq!(scope.scheme_path(), Some("preview"));
    assert_eq!(
        scope
            .resolve(&AssetRef::new("asset.fret").unwrap())
            .unwrap()
            .as_str(),
        "rt://preview/asset.fret"
    );
    assert!(
        scope
            .resolve(&AssetRef::new("../escape.fret").unwrap())
            .is_err()
    );

    for invalid in [
        "://image",
        "Asset://image",
        "1asset://image",
        "as_set://image",
        "asset://",
        "asset:///absolute",
        "asset://@org/pkg/icon.png",
        "asset://image/../escape",
        "asset://image/%2E%2E/escape",
        "asset://image\\file",
        "asset://image\0file",
        "asset://image\u{0085}file",
        "asset://image?query",
        "asset://image#fragment",
    ] {
        assert!(AssetRef::new(invalid).is_err(), "{invalid:?}");
        assert!(AssetUri::new(invalid).is_err(), "{invalid:?}");
    }
}

#[derive(Default)]
struct Probe {
    assets: MemoryAssetProvider,
    schemes: &'static [&'static str],
    fetched: Vec<String>,
}

impl AssetProvider for Probe {
    fn supports_scheme(&self, scheme: &str) -> bool {
        self.schemes.contains(&scheme)
    }

    fn fetch(&mut self, uri: &str) -> AssetStatus {
        self.fetched.push(uri.to_owned());
        self.assets.fetch(uri)
    }

    fn revision(&self, uri: &str) -> Option<u64> {
        self.assets.revision(uri)
    }
}

#[test]
fn provider_status_maps_to_the_resource_lifecycle() {
    for (status, expected) in [
        (AssetStatus::Pending, ResourceStatus::Loading),
        (
            AssetStatus::Ready {
                bytes: AssetBytes::Static(b"image"),
                rev: 1,
            },
            ResourceStatus::Ready,
        ),
        (AssetStatus::NotFound, ResourceStatus::Error),
        (
            AssetStatus::Error("invalid image".into()),
            ResourceStatus::Error,
        ),
    ] {
        assert_eq!(status.resource_status(), expected);
    }
}

#[test]
fn unsupported_schemes_do_not_reach_provider_layers() {
    let uri = AssetUri::new("asset://sprites/hero.png").unwrap();
    let mut plain = Probe::default();
    assert!(matches!(
        poll_asset(&mut plain, &uri),
        AssetStatus::Error(_)
    ));
    assert!(plain.fetched.is_empty());
    let mut memory = MemoryAssetProvider::default();
    memory
        .insert(uri.as_str(), AssetBytes::Static(b"image"))
        .unwrap();
    let mut combined = CompositeAssetProvider::new(plain, memory).unwrap();
    assert!(matches!(
        poll_asset(&mut combined, &uri),
        AssetStatus::Ready { bytes, .. } if bytes.as_ref() == b"image"
    ));
    assert!(combined.primary_mut().fetched.is_empty());
}

#[test]
fn sandbox_authorizes_each_canonical_source_and_texture_through_imports() {
    let entry = AssetUri::new("ui/main.fret").unwrap();
    let library = "asset://ui/views/library.fret";
    let card = "asset://ui/views/card.fret";
    let overlay = "plugin+media.v2-1://kit/card/overlay.fret";
    let image = "asset://ui/sprites/hero.png";
    let fallback = "rt://fallback";
    let mut provider = Probe {
        schemes: &["asset", "plugin+media.v2-1"],
        ..Probe::default()
    };
    for (uri, bytes) in [
        (
            entry.as_str(),
            &br#"@fret(1)
import "asset://ui/views/./library.fret" as views
template Main { views::Card() }"#[..],
        ),
        (library, &br#"@fret(1)
import "card.fret" as cards
export template Card { cards::Card() }"#[..]),
        (
            card,
            &br#"@fret(1)
import "plugin+media.v2-1://kit/card/./overlay.fret"
export template Card { sprite { texture: "../sprites/hero.png"; fallback-texture: "rt://fallback" } }"#[..],
        ),
        (overlay, &br#"@fret(1)
export style (sprite) { width: 20px }"#[..]),
    ] {
        provider
            .assets
            .insert(uri, AssetBytes::Static(bytes))
            .unwrap();
    }
    let mount_id = MountId("mod.resources".into());
    let mut policy = SandboxPolicy::for_mount(mount_id.clone());
    policy
        .allow_asset(entry.as_str())
        .allow_asset(library)
        .allow_scheme("asset://");
    let error = load_blueprint_with_policy(&mut provider, &entry, &policy).unwrap_err();
    assert!(error.message.contains(library));
    assert_eq!(provider.fetched, [entry.as_str()]);

    policy.allow_scheme("asset");
    provider.fetched.clear();
    let error = load_blueprint_with_policy(&mut provider, &entry, &policy).unwrap_err();
    assert!(error.message.contains(overlay));
    assert_eq!(provider.fetched, [entry.as_str(), library, card]);

    policy.allow_scheme("plugin+media.v2-1");
    provider.fetched.clear();
    let LoadOutcome::Ready(document) =
        load_blueprint_with_policy(&mut provider, &entry, &policy).unwrap()
    else {
        panic!("expected the blueprint without fetching texture bytes");
    };
    assert_eq!(provider.fetched, [entry.as_str(), library, card, overlay]);
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let draft = BlueprintDraft::new(document);
    let errors = draft
        .mount(
            &mut tree,
            &mut store,
            "Main",
            Some(mount_id.clone()),
            &policy,
        )
        .unwrap_err();
    assert_eq!(errors[0].kind, ValidationKind::Asset, "{errors:?}");
    assert!(errors[0].message.contains(fallback));
    assert!(tree.is_empty());
    policy.allow_scheme("rt");
    let mounted = draft
        .mount(&mut tree, &mut store, "Main", Some(mount_id), &policy)
        .unwrap();
    let id = tree.children(mounted.root())[0];
    assert_eq!(mounted.asset_uri(&store, id, "texture"), Some(image));
    assert_eq!(
        mounted.asset_uri(&store, id, "fallback-texture"),
        Some(fallback)
    );
    assert_eq!(tree.resource_status(id), Some(ResourceStatus::Loading));
}

#[test]
fn a_sandboxed_patch_cannot_add_scheme_permissions() {
    let mut draft = BlueprintDraft::new(
        parse_blueprint(
            r#"@fret(1)
template Main { sprite { key: "icon"; texture: "asset://ui/icon.png" } }"#,
        )
        .unwrap(),
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount_id = MountId("mod.resources".into());
    let mut policy = SandboxPolicy::for_mount(mount_id.clone());
    policy.allow_scheme("asset");
    let mut mounted = draft
        .mount(&mut tree, &mut store, "Main", Some(mount_id), &policy)
        .unwrap();
    let id = tree.children(mounted.root())[0];
    let replacement = parse_blueprint(
        r#"@fret(1)
template Main { sprite { texture: "rt://preview" } }"#,
    )
    .unwrap();
    policy.allow_scheme("rt");
    let errors = draft
        .apply(
            &mut tree,
            &mut store,
            &mut mounted,
            &policy,
            [PatchOp::UpdateProps {
                target: NodeAddress::Key("icon".into()),
                props: replacement.declarations[0].children[0].entries.to_vec(),
            }],
        )
        .unwrap_err();
    assert_eq!(errors[0].kind, ValidationKind::Asset);
    assert_eq!(
        mounted.asset_uri(&store, id, "texture"),
        Some("asset://ui/icon.png")
    );
}

#[test]
fn sprite_and_viewport_paint_loading_ready_and_error_without_unresolved_handles() {
    let document = parse_blueprint(
        r#"
        @fret(1)

        style (.preview) {
            fallback-texture: "asset://sprites/fallback.png"
            fallback-color: placeholder
        }
        template Main {
            sprite {
                class: "preview"
                width: 20px
                height: 20px
                texture: "asset://sprites/hero.png"
            }
            viewport {
                class: "preview"
                width: 20px
                height: 20px
                texture: "asset://sprites/hero.png"
            }
        }
        "#,
    )
    .unwrap();
    let image = AssetUri::new("asset://sprites/hero.png").unwrap();
    let fallback = AssetUri::new("asset://sprites/fallback.png").unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let placeholder = store.key::<Color>("placeholder");
    assert!(store.set_typed(placeholder, Color::WHITE));
    let mut mounted = mount_blueprint(&mut tree, &mut store, document, "Main", None).unwrap();
    let root = mounted.root();
    let children: [NodeId; 2] = tree.children(root).try_into().unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([80.0, 80.0])));
    let mut text = TextLayoutCache::new();
    let mut paint = PaintCache::new();
    let mut list = DrawList::new();
    let mut commands = |tree: &UiTree| {
        extract_draw_list(tree, root, &mut text, &mut paint, 1.0, &mut list);
        list.commands().to_vec()
    };
    let assert_color = |commands: &[DrawCmd], color| {
        assert!(
            matches!(
                commands,
                [
                    DrawCmd::SdfQuad {
                        fill: first,
                        ..
                    },
                    DrawCmd::SdfQuad {
                        fill: second,
                        ..
                    },
                ] if *first == color && *second == color
            ),
            "{commands:?}"
        );
    };

    for id in children {
        assert_eq!(tree.resource_status(id), Some(ResourceStatus::Loading));
    }
    assert_color(&commands(&tree), Color::WHITE);
    assert!(store.set_typed(placeholder, Color::BLACK));
    store.flush(&mut tree);
    assert_color(&commands(&tree), Color::BLACK);

    assert!(store.set_texture_resolution(&fallback, TextureResolution::Ready(TextureId(12))));
    store.flush(&mut tree);
    for id in children {
        assert_eq!(tree.resource_status(id), Some(ResourceStatus::Loading));
    }
    assert!(matches!(
        commands(&tree).as_slice(),
        [
            DrawCmd::Sprite {
                texture: TextureId(12),
                ..
            },
            DrawCmd::ExternalTexture {
                texture: TextureId(12),
                ..
            },
        ]
    ));
    assert!(store.set_texture_resolution(&image, TextureResolution::Ready(TextureId(27))));
    for id in children {
        assert_eq!(
            mounted.resource_status(&store, id),
            Some(ResourceStatus::Ready)
        );
    }
    mounted.flush(&mut tree, &mut store).unwrap();
    for id in children {
        assert_eq!(tree.resource_status(id), Some(ResourceStatus::Ready));
    }
    assert!(matches!(
        commands(&tree).as_slice(),
        [
            DrawCmd::Sprite {
                texture: TextureId(27),
                ..
            },
            DrawCmd::ExternalTexture {
                texture: TextureId(27),
                ..
            },
        ]
    ));

    assert!(store.set_texture_resolution(&image, TextureResolution::Error));
    store.flush(&mut tree);
    for id in children {
        assert_eq!(tree.resource_status(id), Some(ResourceStatus::Error));
    }
    assert!(matches!(
        commands(&tree).as_slice(),
        [
            DrawCmd::Sprite {
                texture: TextureId(12),
                ..
            },
            DrawCmd::ExternalTexture {
                texture: TextureId(12),
                ..
            },
        ]
    ));
    assert!(store.set_texture_resolution(&fallback, TextureResolution::Error));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_color(&commands(&tree), Color::BLACK);

    assert!(store.set_texture_resolution(&image, TextureResolution::Loading));
    mounted.flush(&mut tree, &mut store).unwrap();
    for id in children {
        assert_eq!(tree.resource_status(id), Some(ResourceStatus::Loading));
    }
    assert_color(&commands(&tree), Color::BLACK);

    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(
            r#"
            @fret(1)

            template Main {
                sprite {
                    width: 20px
                    height: 20px
                    texture: "asset://sprites/hero.png"
                }
                viewport {
                    width: 20px
                    height: 20px
                    texture: "asset://sprites/hero.png"
                }
            }
            "#,
        )
        .unwrap(),
    )
    .unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([80.0, 80.0])));
    assert!(commands(&tree).is_empty());
    assert!(store.set_texture_resolution(&image, TextureResolution::Error));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(commands(&tree).is_empty());
}

#[test]
fn cascade_and_reload_distinguish_declared_resources_from_direct_bindings() {
    let source = r#"
        @fret(1)

        style (sprite) {
            texture: host.texture
        }
        style (sprite:hover) {
            texture: "asset://hero"
        }
        template Main {
            sprite { key: "thumbnail" }
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let handle = store.key::<TextureId>("host.texture");
    let mut mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let id = tree.children(mounted.root())[0];
    let hero = AssetUri::new("asset://hero").unwrap();
    assert_eq!(tree.resource_status(id), None);
    assert!(mounted.force_pseudo(&mut tree, &mut store, id, Some(PseudoState::HOVERED)));
    assert_eq!(tree.resource_status(id), Some(ResourceStatus::Loading));
    assert_eq!(
        mounted.asset_uri(&store, id, "texture"),
        Some(hero.as_str())
    );
    assert!(mounted.force_pseudo(&mut tree, &mut store, id, None));
    assert_eq!(tree.resource_status(id), None);
    assert!(tree.texture_resource(id).is_none());

    assert!(store.set_texture_resolution(&hero, TextureResolution::Ready(TextureId(9))));
    assert!(store.set_typed(handle, TextureId(11)));
    store.flush(&mut tree);
    assert_eq!(tree.resource_status(id), None);
    assert!(matches!(
        tree.kind(id),
        Some(NodeKind::Sprite {
            texture: TextureId(11),
            ..
        })
    ));

    assert!(store.set_typed(handle, TextureId(14)));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.resource_status(id), None);
    assert!(matches!(
        tree.kind(id),
        Some(NodeKind::Sprite {
            texture: TextureId(14),
            ..
        })
    ));
    assert!(mounted.force_pseudo(&mut tree, &mut store, id, Some(PseudoState::HOVERED)));
    assert_eq!(tree.resource_status(id), Some(ResourceStatus::Ready));

    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(
            r#"@fret(1)
template Main { sprite { key: "thumbnail"; texture: "rt://next" } }"#,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(tree.children(mounted.root()), [id]);
    assert_eq!(tree.resource_status(id), Some(ResourceStatus::Loading));
    assert!(store.set_texture_resolution(&hero, TextureResolution::Error));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.resource_status(id), Some(ResourceStatus::Loading));
}
