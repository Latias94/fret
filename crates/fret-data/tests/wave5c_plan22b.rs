use fret_core::UiTree;
use fret_data::{DataStore, expr::CompiledExpr, store::WriteSource};

#[test]
fn ingress_crosses_bitset_words_and_carries_attribution_across_ranks() {
    let mut store = DataStore::new();
    let source = store.path("telemetry.source");
    let output = store.path("telemetry.final");
    let peers: Vec<_> = (0..130)
        .map(|i| store.path(&format!("telemetry.peer{i}")))
        .collect();
    let last = *peers.last().unwrap();
    store
        .replace_computed(
            std::iter::once((output, Some(CompiledExpr::Direct(last)))).chain(
                peers
                    .iter()
                    .map(|&path| (path, Some(CompiledExpr::Direct(source)))),
            ),
        )
        .unwrap();
    let mut tree = UiTree::new();
    store.flush(&mut tree);
    store.set_write_attribution_enabled(true);
    let queue = store.enable_ingress();
    std::thread::spawn(move || {
        queue.submit(source, 9_i64.into());
        queue.submit(source, 11_i64.into());
    })
    .join()
    .unwrap();
    assert!(store.has_pending_publication(&tree));
    let publication = store.publish_frame(&mut tree, []).unwrap();
    assert!(!store.has_pending_ingress());
    for path in peers.into_iter().chain([output]) {
        assert_eq!(store.get(path), Some(&11_i64.into()));
        let cause = store.write_attribution(path).unwrap();
        assert_eq!(cause.source, WriteSource::Ingress);
        assert_eq!(cause.epoch, Some(publication.id));
        assert_eq!(cause.root, source);
        assert_eq!(
            cause.caused_by,
            Some(if path == output { last } else { source })
        );
        assert_eq!(Some(cause.revision), store.revision(path));
    }
    assert_eq!(store.flush(&mut tree).derived_evaluated, 0);
}

#[cfg(feature = "source")]
#[test]
fn abi_schema_pin_preflights_retyped_or_missing_host_paths() {
    use fret_data::runtime::{BundleMountOptions, FretBundle};
    let app = |host| {
        FretBundle::compile_single_module(&format!(
            "@fret(1)\n{host}\nexport component Main() {{ row }}"
        ))
        .unwrap()
    };
    let original = app("extern value: Int = \"model.value\"");
    let pinned = original.header().binding_hash;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let value = store.path("model.value");
    assert!(store.set(value, 1.into()));
    let options = BundleMountOptions {
        host_schema_hash: Some(pinned),
        extern_paths: &[value],
        ..Default::default()
    };
    let mut mount = original
        .mount("Main", &mut tree, &mut store, options)
        .unwrap();
    let root = mount.root();
    let epoch = tree.len();
    for changed in [app("extern value: String = \"model.value\""), app("")] {
        let error = mount
            .reload(&changed, "Main", &mut tree, &mut store, options)
            .unwrap_err();
        assert_eq!(error.diagnostic_code(), "E609");
        assert_eq!(mount.root(), root);
        assert_eq!(tree.len(), epoch);
        assert_eq!(store.get(value), Some(&1.into()));
    }
}
