use fret_data::{SandboxLimit, ValidationKind};
use fret_fuzz::{MAX_INPUT_BYTES, asset_uri, blueprint, expression, patch_batch};

#[test]
fn blueprint_corpus() {
    let panel = include_bytes!("../corpus/parse_blueprint/panel.fret");
    let parsed = blueprint(panel).unwrap().unwrap();
    assert_eq!(parsed.declarations("template").count(), 1);

    let truncated = include_bytes!("../corpus/parse_blueprint/truncated.fret");
    assert!(matches!(blueprint(truncated), Some(Err(_))));
}

#[test]
fn expression_corpus() {
    let arithmetic = include_bytes!("../corpus/parse_expr/arithmetic.txt");
    let conditional = include_bytes!("../corpus/parse_expr/conditional.txt");
    for seed in [arithmetic.as_slice(), conditional.as_slice()] {
        let parsed = expression(seed).unwrap().unwrap();
        assert_eq!(parsed.dependencies().count(), 1);
    }

    let truncated = include_bytes!("../corpus/parse_expr/truncated.txt");
    assert!(matches!(expression(truncated), Some(Err(_))));
}

#[test]
fn patch_corpus() {
    let update = include_bytes!("../corpus/patch_ops/update.json");
    patch_batch(update).unwrap().unwrap();

    let disallowed_tag = include_bytes!("../corpus/patch_ops/disallowed_tag.json");
    let issues = patch_batch(disallowed_tag).unwrap().unwrap_err();
    assert_eq!(issues[0].kind, ValidationKind::Tag);

    let batch_limit = include_bytes!("../corpus/patch_ops/batch_limit.json");
    let issues = patch_batch(batch_limit).unwrap().unwrap_err();
    assert_eq!(
        issues[0].kind,
        ValidationKind::Limit(SandboxLimit::PatchOpsPerBatch),
    );

    let unknown_op = include_bytes!("../corpus/patch_ops/unknown_op.json");
    assert!(patch_batch(unknown_op).is_none());
}

#[test]
fn asset_uri_corpus() {
    let local = include_bytes!("../corpus/asset_uri/local.txt");
    let local = asset_uri(local).unwrap().unwrap();
    assert_eq!(local.as_str(), "art/icons/ready.png");
    assert_eq!(local.package_id(), None);
    assert_eq!(local.scheme(), None);

    let package = include_bytes!("../corpus/asset_uri/package.txt");
    let package = asset_uri(package).unwrap().unwrap();
    assert_eq!(package.package_id(), Some("@sample"));
    assert_eq!(package.rel_path(), "ui/icon.png");

    let scheme = include_bytes!("../corpus/asset_uri/scheme.txt");
    let scheme = asset_uri(scheme).unwrap().unwrap();
    assert_eq!(scheme.scheme(), Some("atlas"));
    assert_eq!(scheme.scheme_path(), Some("preview/icons/ready.png"));

    let missing_path = include_bytes!("../corpus/asset_uri/missing_path.txt");
    assert!(matches!(asset_uri(missing_path), Some(Err(_))));
}

#[test]
fn input_bounds() {
    let over_limit = [b'a'; MAX_INPUT_BYTES + 1];
    for seed in [over_limit.as_slice(), &[0xff]] {
        assert!(blueprint(seed).is_none());
        assert!(expression(seed).is_none());
        assert!(patch_batch(seed).is_none());
        assert!(asset_uri(seed).is_none());
    }
}
