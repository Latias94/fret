use fret_data::{
    BlueprintEntry, NodeAddress, PatchOp, PropExpr, SourceSpan, UiValue, asset::AssetRef,
    blueprint::parse_blueprint_with_file_id,
};

#[test]
fn every_patch_op_round_trips_in_json_and_bincode() {
    let source = parse_blueprint_with_file_id(
        r#"
        @fret(1)

        style (.card) {
            bg: #123456
            width: 50%
        }
        template Main {
            box &card {
                sprite {
                    texture: "../art/card.png"
                }
                text {
                    value: f"Card {host.title}"
                }
                text {
                    value: host.title
                }
                text {
                    color: $(accent)
                }
                text {
                    value: t("card.title")
                }
            }
        }
        "#,
        17,
    )
    .unwrap();
    let style = source.declarations[0].clone();
    let node = source.declarations[1].children[0].clone();
    let span = node.span;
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
            props: vec![BlueprintEntry {
                name: Some("width".into()),
                value: PropExpr::Literal(UiValue::I64(70)),
                annotation: Some("px".into()),
                span: SourceSpan { len: 2, ..span },
            }],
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
            expression: "card.state != null".into(),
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
