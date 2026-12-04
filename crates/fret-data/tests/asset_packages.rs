use std::{cell::RefCell, sync::Arc};

use fret_data::{
    SandboxPolicy, SourceStore, UiBlueprint,
    asset::{
        AssetBytes, AssetProvider, AssetRef, AssetStatus, AssetUri, CompositeAssetProvider,
        LoadOutcome, MemoryAssetProvider, PackageRootError, PackageRoots, load_blueprint,
        load_blueprint_with_policy, load_blueprint_with_sources,
    },
};

fn roots(packages: &[&str]) -> PackageRoots {
    let mut roots = PackageRoots::new();
    for package in packages {
        roots.insert(package).unwrap();
    }
    roots
}

#[test]
fn package_roots_reject_overlap_and_bound_relative_paths() {
    for (first, second) in [("@org", "@org/pkg"), ("@org/pkg", "@org")] {
        let mut roots = roots(&[first]);
        assert!(matches!(
            roots.insert(second),
            Err(PackageRootError::Overlap { .. })
        ));
        assert_eq!(roots.iter().collect::<Vec<_>>(), [first]);
    }

    let mut roots = roots(&["@org/pkg", "@org/pkg2", "@kit"]);
    roots.insert("@org/pkg").unwrap();
    for invalid in [
        "org/pkg",
        "@org/",
        "@org//pkg",
        "@org/pkg/path",
        "@org/..",
        "@org/AUX",
        "@org/p%2fg",
    ] {
        assert!(roots.insert(invalid).is_err(), "{invalid}");
    }

    let root = roots.resolve("@org//./pkg/dir//root.fret").unwrap();
    assert_eq!(root.as_str(), "@org/pkg/dir/root.fret");
    assert_eq!(root.package_id(), Some("@org/pkg"));
    assert_eq!(root.rel_path(), "dir/root.fret");
    let sibling = roots
        .resolve_ref(&root, &AssetRef::new("../card.fret").unwrap())
        .unwrap();
    assert_eq!(sibling.package_id(), Some("@org/pkg"));
    assert_eq!(sibling.rel_path(), "card.fret");
    assert!(
        roots
            .resolve_ref(&root, &AssetRef::new("../../pkg2/card.fret").unwrap())
            .is_err()
    );
    assert!(
        PackageRoots::new()
            .resolve_ref(&root, &AssetRef::new("../card.fret").unwrap())
            .is_err()
    );
    let other = roots
        .resolve_ref(&root, &AssetRef::new("@org/pkg2/card.fret").unwrap())
        .unwrap();
    assert_eq!(other.package_id(), Some("@org/pkg2"));
    for invalid in [
        "@org/pkg",
        "@org/missing/card.fret",
        "@org/pkg/../card.fret",
    ] {
        assert!(roots.resolve(invalid).is_err(), "{invalid}");
    }
    let legacy = roots.resolve("@kit/dir/file.fret").unwrap();
    assert_eq!(legacy.package_id(), Some("@kit"));
    assert_eq!(legacy.rel_path(), "dir/file.fret");
}

#[cfg(feature = "atlas")]
#[test]
fn uri_serde_preserves_a_scoped_package_boundary() {
    let path = "@org/pkg/pages/main.fret";
    let scoped = roots(&["@org/pkg"]).resolve(path).unwrap();
    let unscoped = AssetUri::new(path).unwrap();
    assert_eq!(scoped.as_str(), unscoped.as_str());
    assert_ne!(scoped, unscoped);

    let json = serde_json::to_string(&scoped).unwrap();
    assert_eq!(json, r#"["@org/pkg","pages/main.fret"]"#);
    let restored: AssetUri = serde_json::from_str(&json).unwrap();
    assert_eq!(restored, scoped);
    assert_eq!(restored.package_id(), Some("@org/pkg"));
    assert_eq!(restored.rel_path(), "pages/main.fret");
    let escape = AssetRef::new("../../other/card.fret").unwrap();
    assert!(restored.resolve(&escape).is_err());
    assert!(unscoped.resolve(&escape).is_ok());
}

#[derive(Debug, Default)]
struct Probe {
    memory: MemoryAssetProvider,
    fetches: Vec<String>,
    revisions: RefCell<Vec<String>>,
    releases: Vec<AssetUri>,
    fault: Option<AssetStatus>,
}

impl Probe {
    fn with_roots(roots: PackageRoots) -> Self {
        Self {
            memory: MemoryAssetProvider::new(roots),
            ..Self::default()
        }
    }

    fn insert(&mut self, uri: &str, bytes: &'static [u8]) -> u64 {
        self.memory.insert(uri, AssetBytes::Static(bytes)).unwrap()
    }
}

impl AssetProvider for Probe {
    fn package_roots(&self) -> &PackageRoots {
        self.memory.package_roots()
    }

    fn fetch(&mut self, uri: &str) -> AssetStatus {
        self.fetches.push(uri.into());
        self.fault.clone().unwrap_or_else(|| self.memory.fetch(uri))
    }

    fn revision(&self, uri: &str) -> Option<u64> {
        self.revisions.borrow_mut().push(uri.into());
        self.memory.revision(uri)
    }

    fn release(&mut self, uri: &AssetUri) {
        self.releases.push(uri.clone());
        self.memory.release(uri);
    }
}

fn ready(outcome: LoadOutcome) -> UiBlueprint {
    let LoadOutcome::Ready(blueprint) = outcome else {
        panic!("expected a ready blueprint: {outcome:?}");
    };
    blueprint
}

#[test]
fn canonical_scope_survives_transitive_loading_and_asset_manifest_resolution() {
    let mut probe = Probe::with_roots(roots(&["@org/pkg", "@org/other"]));
    let entry = "@org/pkg/pages/main.fret";
    probe.insert(
        entry,
        br#"@fret(1)
import "../shared/./lib.fret"
import "@org/pkg/shared/lib.fret" as lib
template Main { box; }"#,
    );
    probe.insert(
        "@org/pkg/shared/lib.fret",
        br#"@fret(1)
export style (text) { @cue(hover, "../sounds/hover.ogg"); }"#,
    );
    let blueprint = ready(load_blueprint(&mut probe, &AssetUri::new(entry).unwrap()).unwrap());
    assert_eq!(probe.fetches, [entry, "@org/pkg/shared/lib.fret"]);
    assert!(
        blueprint
            .dependencies
            .iter()
            .all(|dep| dep.uri.package_id() == Some("@org/pkg"))
    );
    let manifest = blueprint.extract_manifest().unwrap();
    assert!(
        manifest
            .assets
            .iter()
            .any(|entry| entry.name == "@org/pkg/sounds/hover.ogg")
    );
}

#[test]
fn policy_checks_transitive_theme_import_before_provider_fetch() {
    let mut probe = Probe::with_roots(roots(&["@org/public", "@org/private"]));
    let page = "@org/public/pages/main.fret";
    let shared = "@org/public/lib.fret";
    let private = "@org/private/colors.fret";
    probe.insert(
        page,
        br#"@fret(1)
import ".././lib.fret""#,
    );
    probe.insert(
        shared,
        br#"@fret(1)
theme dark { import "@org/private/colors.fret"; }"#,
    );
    probe.insert(private, b"@fret(1)\n@tokens { width: 50px; }");
    let mut policy = SandboxPolicy::default();
    let uri = AssetUri::new(page).unwrap();

    let error = load_blueprint_with_policy(&mut probe, &uri, &policy).unwrap_err();
    assert!(error.message.contains(page));
    assert!(probe.fetches.is_empty());

    policy.allow_asset(page).allow_asset(shared);
    let error = load_blueprint_with_policy(&mut probe, &uri, &policy).unwrap_err();
    assert!(error.message.contains(private));
    assert_eq!(error.diagnostics[0].uri.as_deref(), Some(shared));
    assert_eq!(probe.fetches, [page, shared]);

    policy.allow_asset(private);
    probe.fetches.clear();
    ready(load_blueprint_with_policy(&mut probe, &uri, &policy).unwrap());
    assert_eq!(probe.fetches, [page, shared, private]);

    probe.insert(
        page,
        br#"@fret(1)
import "../../private/colors.fret""#,
    );
    probe.fetches.clear();
    let error = load_blueprint_with_policy(&mut probe, &uri, &policy).unwrap_err();
    assert!(error.message.contains("within its root"));
    assert_eq!(probe.fetches, [page]);
}

#[test]
fn memory_assets_keep_immutable_revisions_across_replace_and_release() {
    let mut memory = MemoryAssetProvider::new(roots(&["@org/pkg"]));
    let name = "@org/pkg/source.fret";
    let uri = memory.package_roots().resolve(name).unwrap();
    let data: Arc<[u8]> = Arc::from(&b"initial"[..]);
    let first = memory
        .insert(name, AssetBytes::Shared(data.clone()))
        .unwrap();
    let AssetStatus::Ready {
        bytes: AssetBytes::Shared(fetched),
        rev,
    } = memory.fetch(name)
    else {
        panic!("expected shared bytes");
    };
    assert_eq!(rev, first);
    assert!(Arc::ptr_eq(&fetched, &data));
    assert_eq!(
        memory.insert(name, AssetBytes::Static(b"initial")).unwrap(),
        first
    );
    memory.release(&uri);
    assert_eq!(memory.revision(name), Some(first));
    assert!(memory.remove(name).unwrap());
    assert!(matches!(memory.fetch(name), AssetStatus::NotFound));
    let second = memory
        .insert(name, AssetBytes::Static(b"replacement"))
        .unwrap();
    assert!(second > first);
    assert_eq!(fetched.as_ref(), b"initial");
}

#[test]
fn composite_keeps_the_pinned_owner_and_source_on_pending_or_error() {
    let name = "main.fret";
    let uri = AssetUri::new(name).unwrap();
    let mut fallback = Probe::default();
    let child_rev = fallback.insert(name, b"@fret(1)\ntemplate Main { box &original; }");
    let mut assets = CompositeAssetProvider::new(Probe::default(), fallback).unwrap();
    let mut sources = SourceStore::default();
    let original = ready(load_blueprint_with_sources(&mut assets, &uri, &mut sources).unwrap());
    let rev = original.dependencies[0].rev;
    assert_eq!(assets.revision(name), Some(rev));
    assert!(assets.primary_mut().revisions.get_mut().is_empty());
    assets.primary_mut().fetches.clear();
    assets.primary_mut().releases.clear();
    // Both children use the same source revision for different bytes.
    assert_eq!(
        assets
            .primary_mut()
            .insert(name, b"@fret(1)\ntemplate Main { box &new; }"),
        child_rev
    );

    assets.fallback_mut().fault = Some(AssetStatus::Pending);
    assert!(matches!(
        load_blueprint_with_sources(&mut assets, &uri, &mut sources).unwrap(),
        LoadOutcome::Pending { uris, .. } if uris.as_slice() == std::slice::from_ref(&uri)
    ));
    assets.fallback_mut().fault = Some(AssetStatus::Error("read failed".into()));
    let error = load_blueprint_with_sources(&mut assets, &uri, &mut sources).unwrap_err();
    assert!(error.message.contains("read failed"));
    assert_eq!(assets.revision(name), Some(rev));
    assert!(assets.primary_mut().fetches.is_empty());
    assert!(assets.primary_mut().revisions.get_mut().is_empty());
    assert!(Arc::ptr_eq(
        &sources.get(&uri, rev).unwrap(),
        &original.source_snapshots[0]
    ));

    assets.fallback_mut().fault = None;
    let recovered = ready(load_blueprint_with_sources(&mut assets, &uri, &mut sources).unwrap());
    assert!(Arc::ptr_eq(
        &recovered.source_snapshots[0],
        &original.source_snapshots[0]
    ));
    assets.release(&uri);
    assert!(assets.primary_mut().releases.is_empty());
    assert_eq!(assets.fallback_mut().releases, std::slice::from_ref(&uri));
    let replacement = ready(load_blueprint_with_sources(&mut assets, &uri, &mut sources).unwrap());
    assert_ne!(replacement.dependencies[0].rev, rev);
    assert_eq!(
        replacement.source_snapshots[0].bytes(),
        b"@fret(1)\ntemplate Main { box &new; }"
    );
}

#[test]
fn composite_uses_the_same_boundary_in_every_layer() {
    let name = "@org/pkg/main.fret";
    let mut implicit_kit = Probe::default();
    implicit_kit.insert(name, b"legacy address");
    let mut scoped = Probe::with_roots(roots(&["@org/pkg"]));
    scoped.insert(name, b"scoped address");
    let mut assets = CompositeAssetProvider::new(implicit_kit, scoped).unwrap();
    let AssetStatus::Ready { bytes, .. } = assets.fetch(name) else {
        panic!("expected the scoped asset");
    };
    assert_eq!(bytes.as_ref(), b"scoped address");
    assert!(assets.primary_mut().fetches.is_empty());
    assert!(matches!(
        CompositeAssetProvider::new(
            MemoryAssetProvider::new(roots(&["@org"])),
            MemoryAssetProvider::new(roots(&["@org/pkg"]))
        ),
        Err(PackageRootError::Overlap { .. })
    ));
}
