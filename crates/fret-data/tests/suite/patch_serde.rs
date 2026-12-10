use fret_data::{
    BlueprintEntry, BlueprintNode, NodeAddress, PatchOp, PropExpr, SourceSpan, UiValue,
    asset::AssetRef,
};

#[test]
fn every_patch_op_round_trips_in_json_and_bincode() {
    let span = SourceSpan {
        file_id: 17,
        start: 12,
        len: 4,
    };
    let entry = |name: &str, value| BlueprintEntry {
        name: Some(name.into()),
        value,
        annotation: None,
        span,
    };
    let node = BlueprintNode {
        tag: "text".into(),
        entries: [
            entry("value", PropExpr::Expression(r#"f"Card {title}""#.into())),
            entry("color", PropExpr::Token("$Palette.accent".into())),
            entry(
                "font",
                PropExpr::Asset(AssetRef::new("../art/card.ttf").unwrap()),
            ),
        ]
        .into(),
        children: Vec::new(),
        span,
        exported: false,
        has_block: false,
    };
    let style = BlueprintNode {
        tag: "skin".into(),
        entries: [entry("opacity", PropExpr::Literal(0.5.into()))].into(),
        children: Vec::new(),
        span,
        exported: false,
        has_block: true,
    };
    let data = UiValue::Object(std::sync::Arc::new(std::collections::BTreeMap::from([(
        "values".into(),
        UiValue::List([UiValue::Bool(true), UiValue::Vec3([1.0, 2.0, 3.0])].into()),
    )])));
    let ops = [
        PatchOp::UpsertNode {
            parent: NodeAddress::Template("Main".into()),
            node,
        },
        PatchOp::UpdateProps {
            target: NodeAddress::SourceSpan(span),
            props: vec![entry("w", PropExpr::Expression("70px".into()))],
        },
        PatchOp::RemoveNode {
            target: NodeAddress::Key("card".into()),
        },
        PatchOp::UpsertStyle { style },
        PatchOp::SetLocalState {
            path: "card.state".into(),
            value: data,
        },
        PatchOp::SetComputed {
            path: "card.enabled".into(),
            expression: "card_state != null".into(),
        },
    ];
    for op in ops {
        let json = serde_json::to_string(&op).unwrap();
        assert_eq!(serde_json::from_str::<PatchOp>(&json).unwrap(), op);
        let bytes = bincode::serialize(&op).unwrap();
        assert_eq!(bincode::deserialize::<PatchOp>(&bytes).unwrap(), op);
    }
}

#[test]
fn deserialized_asset_references_obey_the_parser_contract() {
    let relative = serde_json::from_str::<AssetRef>(r#""../art/./icon.png""#).unwrap();
    assert_eq!(relative.as_str(), "../art/icon.png");
    assert!(serde_json::from_str::<AssetRef>(r#""/art/icon.png""#).is_err());
    let bytes = bincode::serialize("/art/icon.png").unwrap();
    assert!(bincode::deserialize::<AssetRef>(&bytes).is_err());
}
