use fret_compiler::{CompileOptions, MemoryPackageFs};
use fret_core::layout::{LayoutPass, Length, ViewportMetrics};
use fret_core::paint::{PaintCache, extract_draw_list};
use fret_core::text::TextLayoutCache;
use fret_core::{NodeKind, NodeStyle, TextureResource, UiTree};
use fret_data::asset::{
    AssetBytes, AssetProvider, AssetRef, AssetStatus, AssetUri, CompositeAssetProvider,
    LoadOutcome, MemoryAssetProvider, load_blueprint_with_policy, poll_asset,
};
use fret_data::omega::{OmegaBundle, OmegaMountOptions};
use fret_data::{DataStore, MountProfile, ResourceStatus, SandboxPolicy, TextureResolution};
use fret_loader::blake3_128;
use fret_render::{Color, DrawCmd, DrawList, TextureId, UvRect};

const HERO_IMAGE: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x02\0\0\0\x02";
const NEXT_IMAGE: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x03\0\0\0\x02";

fn image_package(source: &str) -> MemoryPackageFs {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text(
        "fret.toml",
        r#"
[package]
name = "images"
version = "1.0.0"
role = "app"
entry = "src/main.fret"
[assets]
include = ["assets/hero.png"]
"#,
    );
    fs.insert_text("src/main.fret", source);
    fs.insert_bytes("assets/hero.png", HERO_IMAGE.to_vec());
    fs.insert_bytes("assets/next.png", NEXT_IMAGE.to_vec());
    fs
}

#[test]
fn texture_literals_use_the_image_schema() {
    let source = r#"@fret(1)
export component Main() {
    image &hero("assets/hero.png", w: 20px, h: 20px)
    text("assets/next.png")
}
"#;
    let fs = image_package(source);
    let bundle = OmegaBundle::compile_package(&fs, "", None, &CompileOptions::default()).unwrap();
    assert_eq!(bundle.asset_count(), 1);
    let asset = bundle.asset(0).unwrap();
    assert_eq!(asset.kind, 2);
    assert_eq!(bundle.string(asset.path_id), Some("assets/hero.png"));
    assert_eq!(asset.digest, blake3_128(HERO_IMAGE));

    for wrong in [r#"row(src: "assets/hero.png")"#, "image(123)"] {
        let fs = image_package(&format!("@fret(1)\nexport component Main() {{ {wrong} }}"));
        let error =
            OmegaBundle::compile_package(&fs, "", None, &CompileOptions::default()).unwrap_err();
        assert!(error.diagnostic_code().starts_with("E20"), "{error:?}");
    }
}

#[test]
fn general_asset_properties_enter_the_bundle_resource_table() {
    let fs = image_package(
        r#"@fret(1)
import { Card } from "./panels/card.fret"
export component Main() { Card(); image("assets/hero.png") }
"#,
    );
    let mut fs = fs;
    fs.insert_text(
        "src/panels/card.fret",
        r#"@fret(1)
export component Card() { row(bg_image: { src: "assets/next.png" }) }
"#,
    );
    let bundle = OmegaBundle::compile_package(&fs, "", None, &CompileOptions::default()).unwrap();
    let mut assets: Vec<_> = (0..bundle.asset_count())
        .map(|id| {
            let asset = bundle.asset(id).unwrap();
            (
                bundle.string(asset.path_id).unwrap(),
                asset.kind,
                asset.decoded_bytes,
                asset.digest,
            )
        })
        .collect();
    assets.sort_unstable();
    assert_eq!(
        assets,
        [
            ("assets/hero.png", 2, 16, blake3_128(HERO_IMAGE)),
            ("assets/next.png", 2, 24, blake3_128(NEXT_IMAGE)),
        ]
    );
    assert_eq!(bundle.admission().texture_atlas_bytes, 40);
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
fn sandbox_authorizes_the_source_scheme_before_transitive_provider_fetches() {
    let mut provider = Probe {
        schemes: &["asset", "plugin+media.v2-1"],
        ..Probe::default()
    };
    let main = br#"@fret(1)
import { Card } from "./views/./library.fret"
export component Main() { Card() }
"#;
    let library = br#"@fret(1)
export import { Card } from "./card.fret"
"#;
    let card = br#"@fret(1)
export component Card() { row(w: 20px) }
"#;
    for scheme in ["asset", "plugin+media.v2-1"] {
        let entry = AssetUri::new(&format!("{scheme}://ui/main.fret")).unwrap();
        let library_uri = format!("{scheme}://ui/views/library.fret");
        let card_uri = format!("{scheme}://ui/views/card.fret");
        for (uri, bytes) in [
            (entry.as_str(), main.as_slice()),
            (&library_uri, library.as_slice()),
            (&card_uri, card.as_slice()),
        ] {
            provider
                .assets
                .insert(uri, AssetBytes::Static(bytes))
                .unwrap();
        }
        let mut policy = SandboxPolicy::default();
        policy
            .allow_asset(entry.as_str())
            .allow_scheme(format!("{scheme}://"));
        let error = load_blueprint_with_policy(&mut provider, &entry, &policy).unwrap_err();
        assert!(error.message.contains(entry.as_str()));
        assert!(provider.fetched.is_empty());

        policy.allow_scheme(scheme);
        let LoadOutcome::Ready(document) =
            load_blueprint_with_policy(&mut provider, &entry, &policy).unwrap()
        else {
            panic!("expected the authorized source graph");
        };
        let uris = [entry.as_str(), library_uri.as_str(), card_uri.as_str()];
        assert_eq!(std::mem::take(&mut provider.fetched), uris);
        assert_eq!(
            document
                .dependencies
                .iter()
                .map(|dep| dep.uri.as_str())
                .collect::<Vec<_>>(),
            uris
        );
    }
}

#[test]
fn a_tightened_source_policy_cannot_add_scheme_permissions() {
    let mut provider = Probe {
        schemes: &["asset", "rt"],
        ..Probe::default()
    };
    const SOURCE: &[u8] = b"@fret(1)\nexport component Main() { row }";
    let original = AssetUri::new("asset://ui/main.fret").unwrap();
    let replacement = AssetUri::new("rt://preview/main.fret").unwrap();
    for uri in [&original, &replacement] {
        provider
            .assets
            .insert(uri.as_str(), AssetBytes::Static(SOURCE))
            .unwrap();
    }
    let mut initial = SandboxPolicy::default();
    initial.allow_scheme("asset");
    let mut proposed = initial.clone();
    proposed.allow_scheme("rt");
    let tightened = MountProfile::sandboxed(initial)
        .tightened(&MountProfile::sandboxed(proposed))
        .to_sandbox_policy();
    assert!(matches!(
        load_blueprint_with_policy(&mut provider, &original, &tightened).unwrap(),
        LoadOutcome::Ready(_)
    ));
    let rejected = load_blueprint_with_policy(&mut provider, &replacement, &tightened).unwrap_err();
    assert!(
        rejected
            .message
            .contains("asset scheme `rt` is not allowed"),
        "{rejected}"
    );
    assert_eq!(provider.fetched, [original.as_str()]);
}

#[test]
fn sprite_and_viewport_paint_loading_ready_and_error_without_unresolved_handles() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let mut style = NodeStyle::default();
    style.width = Length::Px(20.0);
    style.height = Length::Px(20.0);
    let sprite = tree
        .spawn_child(
            root,
            NodeKind::Sprite {
                texture: TextureId(0),
                uv: UvRect::FULL,
                nine_slice: None,
            },
            style.clone(),
        )
        .unwrap();
    let viewport = tree
        .spawn_child(root, NodeKind::viewport(None, UvRect::FULL, false), style)
        .unwrap();
    let children = [sprite, viewport];
    let image = AssetUri::new("asset://sprites/hero.png").unwrap();
    let placeholder = store.key::<Color>("placeholder");
    let color = store.path("placeholder");
    for id in children {
        store.replace_bindings(&tree, id, [("fallback-color".into(), color, None)]);
    }
    let publish = |tree: &mut UiTree, resolution, fallback_texture| {
        for id in children {
            let fallback_color = tree
                .texture_resource(id)
                .and_then(|resource| resource.fallback_color);
            tree.set_texture_asset_resource(
                id,
                Some(image.as_str()),
                TextureResource {
                    resolution: Some(resolution),
                    fallback_texture,
                    fallback_color,
                },
            )
            .unwrap();
            assert_eq!(tree.resource_status(id), Some(resolution.status()));
        }
    };
    publish(&mut tree, TextureResolution::Loading, None);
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
            matches!(commands,
            [DrawCmd::SdfQuad { fill: first, .. }, DrawCmd::SdfQuad { fill: second, .. }]
            if *first == color && *second == color),
            "{commands:?}"
        );
    };
    let assert_texture = |commands: &[DrawCmd], texture| {
        assert!(
            matches!(commands,
            [DrawCmd::Sprite { texture: first, .. }, DrawCmd::ExternalTexture { texture: second, .. }]
            if *first == texture && *second == texture),
            "{commands:?}"
        );
    };

    assert!(store.set_typed(placeholder, Color::WHITE));
    store.flush(&mut tree);
    assert_color(&commands(&tree), Color::WHITE);
    assert!(store.set_typed(placeholder, Color::BLACK));
    store.flush(&mut tree);
    assert_color(&commands(&tree), Color::BLACK);

    let fallback = Some(TextureId(12));
    publish(&mut tree, TextureResolution::Loading, fallback);
    assert_texture(&commands(&tree), TextureId(12));
    publish(&mut tree, TextureResolution::Ready(TextureId(27)), fallback);
    assert_texture(&commands(&tree), TextureId(27));
    publish(&mut tree, TextureResolution::Error, fallback);
    assert_texture(&commands(&tree), TextureId(12));
    for resolution in [TextureResolution::Error, TextureResolution::Loading] {
        publish(&mut tree, resolution, None);
        assert_color(&commands(&tree), Color::BLACK);
    }
    for id in children {
        store.replace_bindings(&tree, id, std::iter::empty::<(_, fret_data::PathId, _)>());
        tree.set_texture_resource(id, TextureResource::default())
            .unwrap();
        assert_eq!(tree.resource_status(id), None);
    }
    assert!(commands(&tree).is_empty());
    publish(&mut tree, TextureResolution::Error, None);
    assert!(commands(&tree).is_empty());
}

#[test]
fn image_reload_uses_only_the_current_declared_digest_and_keeps_identity() {
    const SOURCE: &str = r#"@fret(1)
export component Main() { image &thumbnail("assets/hero.png", w: 20px, h: 20px) }
"#;
    let prior =
        OmegaBundle::compile_package(&image_package(SOURCE), "", None, &CompileOptions::default())
            .unwrap();
    let next = OmegaBundle::compile_package(
        &image_package(&SOURCE.replace("hero.png", "next.png")),
        "",
        None,
        &CompileOptions::default(),
    )
    .unwrap();
    let hero = [(blake3_128(HERO_IMAGE), TextureId(9))];
    let replacement = [(blake3_128(NEXT_IMAGE), TextureId(14))];
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let options = OmegaMountOptions {
        textures: &hero,
        ..Default::default()
    };
    let mut mounted = prior.mount("Main", &mut tree, &mut store, options).unwrap();
    let root = mounted.root();
    let id = mounted.named_node("thumbnail").unwrap();
    assert!(matches!(
        tree.kind(id),
        Some(NodeKind::Sprite {
            texture: TextureId(9),
            ..
        })
    ));
    assert_eq!(tree.resource_status(id), None);

    mounted
        .reload(&next, "Main", &mut tree, &mut store, options)
        .unwrap();
    assert_eq!(mounted.root(), root);
    assert_eq!(mounted.named_node("thumbnail"), Some(id));
    assert_eq!(tree.kind(id), Some(&NodeKind::Box));
    tree.layout(LayoutPass::new(ViewportMetrics::new([80.0, 80.0])));
    let mut text = TextLayoutCache::new();
    let mut paint = PaintCache::new();
    let mut list = DrawList::new();
    extract_draw_list(&tree, root, &mut text, &mut paint, 1.0, &mut list);
    assert!(list.commands().is_empty());

    let options = OmegaMountOptions {
        textures: &replacement,
        ..Default::default()
    };
    mounted
        .reload(&next, "Main", &mut tree, &mut store, options)
        .unwrap();
    assert_eq!(mounted.named_node("thumbnail"), Some(id));
    tree.layout(LayoutPass::new(ViewportMetrics::new([80.0, 80.0])));
    extract_draw_list(&tree, root, &mut text, &mut paint, 1.0, &mut list);
    assert!(matches!(
        list.commands(),
        [DrawCmd::Sprite {
            texture: TextureId(14),
            ..
        }]
    ));
}

#[test]
fn render_target_resolution_accepts_only_render_target_schemes() {
    let mut store = DataStore::new();
    for uri in ["rt://preview", "scene://world"] {
        let uri = AssetUri::new(uri).unwrap();
        assert_eq!(
            store.set_render_target_resolution(&uri, TextureResolution::Loading),
            Some(false)
        );
        for resolution in [
            TextureResolution::Ready(TextureId(11)),
            TextureResolution::Error,
            TextureResolution::Loading,
        ] {
            assert_eq!(
                store.set_render_target_resolution(&uri, resolution),
                Some(true)
            );
            assert_eq!(
                store.set_render_target_resolution(&uri, resolution),
                Some(false)
            );
        }
    }
    let image = AssetUri::new("asset://sprites/hero.png").unwrap();
    assert_eq!(
        store.set_render_target_resolution(&image, TextureResolution::Ready(TextureId(11))),
        None
    );
    assert!(store.set_texture_resolution(&image, TextureResolution::Ready(TextureId(11))));
    assert!(!store.set_texture_resolution(&image, TextureResolution::Ready(TextureId(11))));
}
