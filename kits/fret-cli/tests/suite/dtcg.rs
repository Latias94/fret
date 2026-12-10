use fret_core::{UiTree, layout::Length};
use fret_data::{
    DataStore, MountId, PropExpr, UiValue,
    asset::{AssetBytes, AssetProvider, AssetStatus, AssetUri, MemoryAssetProvider},
    parse_blueprint,
    patch::mount_blueprint,
};
use fret_render::Color;
use serde_json::{Value, json};

use fret_cli::dtcg::{
    Error, dtcg_to_fret, fret_to_dtcg, fret_to_dtcg_modes_with_provider,
    fret_to_dtcg_with_provider, migrate_dtcg_to_fret,
};

fn import(tokens: &Value, theme: Option<&str>) -> String {
    dtcg_to_fret(&tokens.to_string(), theme).unwrap()
}

fn export(source: &str, theme: Option<&str>) -> Value {
    serde_json::from_str(&fret_to_dtcg(source, theme).unwrap()).unwrap()
}

fn assert_round_trip(tokens: &Value) -> String {
    let source = import(tokens, None);
    assert_eq!(export(&source, None), *tokens);
    source
}

fn srgb(components: [f64; 3], alpha: f64) -> Value {
    json!({ "colorSpace": "srgb", "components": components, "alpha": alpha })
}

#[test]
fn strict_dtcg_conversion_requires_structured_colors() {
    let color = json!({ "colorSpace": "srgb", "components": [0.2, 0.4, 0.6], "hex": "#336699" });
    let tokens = json!({
        "palette": { "$type": "color", "brand": { "$value": color } },
        "gradient": { "$type": "gradient", "$value": [{ "color": color, "position": 0 }] },
        "label": { "$type": "string", "$value": "#336699" },
        "alias": { "$type": "color", "$value": "{palette.brand}" }
    });
    let source = assert_round_trip(&tokens);
    assert!(source.contains("palette.brand: #336699"), "{source}");

    for (case, path, diagnostic_path) in [
        ("inherited type", "/palette/brand/$value", "palette.brand"),
        (
            "gradient stop",
            "/gradient/$value/0/color",
            "gradient[0].color",
        ),
    ] {
        let mut legacy = tokens.clone();
        *legacy.pointer_mut(path).unwrap() = json!("#336699");
        let error = dtcg_to_fret(&legacy.to_string(), None)
            .unwrap_err()
            .to_string();
        assert!(error.contains(diagnostic_path), "{case}: {error}");
        assert!(
            error.contains("expected a structured color"),
            "{case}: {error}"
        );
    }
}

#[test]
fn migration_upgrades_inherited_and_composite_colors_before_resolving_references() {
    let input = json!({
        "palette": { "$type": "color", "brand": { "$value": "#33669980" } },
        "inherited": { "$extends": "{palette}" },
        "label": { "$type": "string", "$value": "#33669980" },
        "gradient": { "$type": "gradient", "$value": [
            { "color": "#AABBCC40", "position": 0 },
            { "color": "{inherited.brand}", "position": 1 }
        ] },
        "stop-alpha": { "$type": "number", "$ref": "#/gradient/$value/0/color/alpha" },
        "alias": { "$ref": "#/palette/brand/$value" }
    });
    let source = migrate_dtcg_to_fret(&input.to_string(), None).unwrap();
    assert!(source.contains("palette.brand: #33669980"), "{source}");
    assert!(source.contains("alias: $(palette.brand)"), "{source}");
    parse_blueprint(&source).unwrap().compile(&[]).unwrap();

    let exported = export(&source, None);
    let brand = &exported["palette"]["brand"]["$value"];
    assert_eq!(brand["hex"], "#336699");
    assert_eq!(brand["alpha"], 128.0 / 255.0);
    assert_eq!(exported["inherited"]["brand"]["$value"], *brand);
    assert_eq!(exported["label"]["$value"], "#33669980");
    assert_eq!(exported["gradient"]["$value"][0]["color"]["hex"], "#aabbcc");
    assert_eq!(
        exported["gradient"]["$value"][1]["color"],
        "{inherited.brand}"
    );
    assert_eq!(exported["stop-alpha"], input["stop-alpha"]);
    assert_eq!(exported["alias"], input["alias"]);
    assert_round_trip(&exported);
}

#[test]
fn strict_export_rejects_raw_colors_in_round_trip_metadata_and_composite_payloads() {
    let legacy_scalar = r##"@fret(1)
@tokens {
    brand: #336699
    dtcg-metadata: "{\"tokens\":{\"brand\":{\"original\":\"#336699\",\"properties\":{\"$type\":\"color\"}}}}"
}
"##;
    let legacy_composite = r##"@fret(1)
@tokens {
    gradient: "[{\"color\":\"#336699\",\"position\":0}]"
    dtcg-metadata: "{\"tokens\":{\"gradient\":{\"json\":true,\"properties\":{\"$type\":\"gradient\"}}}}"
}
"##;
    let root = AssetUri::new("tokens.fret").unwrap();
    for (source, path) in [
        (legacy_scalar, "brand"),
        (legacy_composite, "gradient[0].color"),
    ] {
        let mut provider = MemoryAssetProvider::default();
        provider
            .insert(root.as_str(), AssetBytes::Shared(source.as_bytes().into()))
            .unwrap();
        for result in [
            fret_to_dtcg(source, None),
            fret_to_dtcg_with_provider(&mut provider, &root, None),
            fret_to_dtcg_modes_with_provider(&mut provider, &root),
        ] {
            let error = result.unwrap_err().to_string();
            assert!(error.contains(path), "{error}");
            assert!(error.contains("expected a structured color"), "{error}");
        }
    }
}

#[test]
fn nested_groups_inherit_types_and_preserve_metadata_and_alias_tiers() {
    let tokens = json!({
        "$description": "Palette with a %7B marker and {braces}",
        "$extensions": { "com.example": [42, null, { "note": "Hello \"world\"" }] },
        "primitive": {
            "$type": "color",
            "blue": {
                "$description": "Accent scale",
                "$extensions": { "com.example.flags": [true, false] },
                "500": {
                    "$value": {
                        "colorSpace": "srgb",
                        "components": [0.11345678, 0.4, 0.8],
                        "alpha": 0.501,
                        "hex": "#aabbcc"
                    },
                    "$description": "Quotes \" and slash \\ and \n新",
                    "$deprecated": false,
                    "$extensions": { "com.example.label": { "text": "{primitive.blue.600}" } }
                },
                "600": { "$value": srgb([0.125, 0.125, 0.188], 0.69) }
            },
            "space": { "$type": "dimension", "sm": { "$value": { "value": 8, "unit": "px" } } }
        },
        "semantic": {
            "$type": "dimension",
            "action": { "$value": "{primitive.blue.500}" },
            "padding": { "$value": "{primitive.space.sm}" }
        },
        "component": { "button": { "$value": "{semantic.action}", "$type": "color" } },
        "empty": {}
    });
    let source = assert_round_trip(&tokens);
    assert!(
        source.contains("primitive.blue.dtcg-x353030: #1d66cc80"),
        "{source}"
    );
    assert!(source.contains("semantic.action: $(primitive.blue.dtcg-x353030)"));
    assert!(source.contains("component.button: $(semantic.action)"));
    parse_blueprint(&source).unwrap().compile(&[]).unwrap();
}

#[test]
fn primitive_types_use_fret_literals_and_keep_their_dtcg_shape() {
    let tokens = json!({
        "black": { "$type": "color", "$value": { "colorSpace": "srgb", "components": [0, "none", 0] } },
        "blue": { "$type": "color", "$value": srgb([0.071, 0.604, 0.686], 1.0) },
        "opacity": { "$type": "number", "$value": 0.25 },
        "offset": { "$type": "number", "$value": -7 },
        "pixel": { "$type": "dimension", "$value": { "value": -0.125, "unit": "px" } },
        "relative": { "$type": "dimension", "$value": { "value": 1.234567890123, "unit": "rem" } },
        "fast": { "$type": "duration", "$value": { "value": 120, "unit": "ms" } },
        "slow": { "$type": "duration", "$value": { "value": 1.5, "unit": "s" } },
        "font": { "$type": "fontFamily", "$value": "Inter" },
        "family": { "$type": "fontFamily", "$value": ["Inter", "Noto Sans, CJK", "sans-serif"] },
        "family-single": { "$type": "fontFamily", "$value": ["Noto Sans"] },
        "complex-family": { "$type": "fontFamily", "$value": ["A \"family\", with 'quotes'"] },
        "weight": { "$type": "fontWeight", "$value": "demi-bold" },
        "fractional-weight": { "$type": "fontWeight", "$value": 325.5 },
        "label": { "$type": "string", "$value": "Save \"as\" \n雪\\" },
        "label-dollar": { "$type": "string", "$value": "$primitive.blue.500" },
        "label-braces": { "$type": "string", "$value": "Hello {name} %7B\u{0}\u{85}\u{2028}\u{feff}" },
        "label-color": { "$type": "string", "$value": "#aabbcc" },
        "label-unit": { "$type": "string", "$value": "-1.5e1rem" },
        "label-safe": { "$type": "string", "$value": "safe-left+2" },
        "label-empty": { "$type": "string", "$value": "" }
    });
    let source = assert_round_trip(&tokens);
    assert!(source.contains("font: \"Inter\""));
    assert!(source.contains("family: \"Inter, \\\"Noto Sans, CJK\\\", sans-serif\""));
    assert!(source.contains("weight: 600"));
    assert!(source.contains("slow: 1.5s"));
    assert!(source.contains("pixel: -0.125px"));
    let blueprint = parse_blueprint(&source).unwrap();
    let block = blueprint.declarations("tokens").next().unwrap();
    let value = |tag| {
        &block
            .children
            .iter()
            .find(|node| node.tag.trim_start_matches('$') == tag)
            .unwrap()
            .arg(0)
            .unwrap()
            .value
    };
    assert!(matches!(
        value("pixel"),
        PropExpr::Literal(UiValue::Length(_))
    ));
    assert!(matches!(
        value("blue"),
        PropExpr::Literal(UiValue::Color(_))
    ));
    assert_eq!(*value("slow"), PropExpr::Literal(UiValue::F64(1500.0)));
    assert_eq!(*value("weight"), PropExpr::Literal(UiValue::I64(600)));
    assert_eq!(
        *value("label-dollar"),
        PropExpr::Literal(UiValue::from("$primitive.blue.500"))
    );
    assert!(matches!(
        value("label-braces"),
        PropExpr::Literal(UiValue::Str(_))
    ));
}

#[test]
fn composites_keep_structure_order_and_typed_references() {
    let tokens = json!({
        "paint": { "$type": "color", "$value": srgb([0.125; 3], 0.251) },
        "thin": { "$type": "dimension", "$value": { "value": 1.25, "unit": "px" } },
        "line": { "$type": "number", "$value": 1.5 },
        "font": { "$type": "fontFamily", "$value": ["Inter", "sans-serif"] },
        "style": {
            "$type": "strokeStyle",
            "$value": { "dashArray": ["{thin}", { "value": 0.2, "unit": "rem" }], "lineCap": "round" }
        },
        "shadow": {
            "$type": "shadow",
            "$value": {
                "color": "{paint}", "offsetX": "{thin}", "offsetY": { "value": -1, "unit": "px" },
                "blur": { "value": 2, "unit": "px" }, "spread": { "value": -2, "unit": "px" }, "inset": true
            }
        },
        "deep": {
            "$type": "shadow",
            "$value": ["{shadow}", {
                "color": { "$ref": "#/paint/$value" }, "offsetX": { "value": 0, "unit": "px" },
                "offsetY": { "value": 8, "unit": "px" }, "blur": { "value": 12, "unit": "px" },
                "spread": { "value": 0, "unit": "px" }
            }]
        },
        "shadow-alias": { "$value": "{deep}" },
        "border": { "$type": "border", "$value": { "color": "{paint}", "width": "{thin}", "style": "{style}" } },
        "type": {
            "$type": "typography",
            "$value": {
                "fontFamily": "{font}", "fontSize": { "value": 1, "unit": "rem" }, "fontWeight": "extra-bold",
                "letterSpacing": { "value": 0, "unit": "px" }, "lineHeight": "{line}"
            }
        },
        "ease": { "$type": "cubicBezier", "$value": [0.2, -0.75, 0.8, 1.25] }
    });
    let source = assert_round_trip(&tokens);
    assert!(source.contains("ease: \"[0.2,-0.75,0.8,1.25]\""));
    assert!(source.contains("shadow-alias: $(deep)"));
    assert!(source.contains("{paint}"));
    parse_blueprint(&source).unwrap().compile(&[]).unwrap();

    let edited = source.replace("[0.2,-0.75,0.8,1.25]", "[0.3,-0.5,0.7,1.5]");
    assert_eq!(
        export(&edited, None)["ease"]["$value"],
        json!([0.3, -0.5, 0.7, 1.5])
    );
}

#[test]
fn scalar_edits_override_the_original_lossless_metadata() {
    let tokens = json!({
        "paint": { "$type": "color", "$value": { "colorSpace": "srgb", "components": [0.001, 0.3, 1.0], "alpha": 0.7 } },
        "other": { "$type": "color", "$value": srgb([0.671, 0.804, 0.937], 1.0) },
        "alias": { "$value": "{paint}" },
        "family": { "$type": "fontFamily", "$value": ["Inter", "sans-serif"] },
        "weight": { "$type": "fontWeight", "$value": "bold" },
        "time": { "$type": "duration", "$value": { "value": 1.5, "unit": "s" } },
        "space": { "$type": "dimension", "$value": { "value": 0.75, "unit": "rem" } },
        "scale": { "$type": "number", "$value": 1 },
        "label": { "$type": "string", "$value": "Before" }
    });
    let source = assert_round_trip(&tokens);
    let edited = source
        .replace("paint: #004dffb3", "paint: #33669940")
        .replace("alias: $(paint)", "alias: $(other)")
        .replace("family: \"Inter, sans-serif\"", "family: \"Noto Sans\"")
        .replace("weight: 700", "weight: 637.5")
        .replace("1.5s", "1500ms")
        .replace("0.75rem", "12px")
        .replace("scale: 1", "scale: 2.5")
        .replace("label: \"Before\"", "label: \"After\"");
    let converted = export(&edited, None);
    assert_eq!(
        converted["paint"]["$value"],
        json!({
            "colorSpace": "srgb", "components": [0.2, 0.4, 0.6], "hex": "#336699", "alpha": 64.0 / 255.0
        })
    );
    assert_eq!(converted["alias"]["$value"], "{other}");
    assert_eq!(converted["family"]["$value"], json!(["Noto Sans"]));
    assert_eq!(converted["weight"]["$value"], 637.5);
    assert_eq!(
        converted["time"]["$value"],
        json!({ "value": 1500, "unit": "ms" })
    );
    assert_eq!(
        converted["space"]["$value"],
        json!({ "value": 12, "unit": "px" })
    );
    assert_eq!(converted["scale"]["$value"], 2.5);
    assert_eq!(converted["label"]["$value"], "After");
}

#[test]
fn escaped_paths_root_tokens_and_whole_token_pointers_are_reversible() {
    let tokens = json!({
        "Brand palette": {
            "$type": "number",
            "$root": { "$value": 1 },
            "blue/~/深": { "$value": 2 }
        },
        "env": { "other": { "$type": "number", "$value": 3 } },
        "_dtcg_656e76": { "$type": "number", "$value": 4 },
        "tokens": { "$type": "number", "$value": 5 },
        "500": { "$type": "number", "$value": 6 },
        "positive": { "$value": "{Brand palette.$root}" },
        "pointer": { "$ref": "#/Brand%20palette/blue~1~0~1%E6%B7%B1/$value", "$description": "link" },
        "value-pointer": { "$value": { "$ref": "#/env/other/$value" } }
    });
    let source = assert_round_trip(&tokens);
    assert!(source.contains("tokens: 5"));
    assert!(source.contains("dtcg-x353030: 6"));
    let edited = source
        .lines()
        .map(|line| {
            if line.trim_start().starts_with("pointer: ") {
                "    pointer: $(dtcg-x353030)\n".to_owned()
            } else {
                format!("{line}\n")
            }
        })
        .collect::<String>();
    assert_eq!(
        export(&edited, None)["pointer"],
        json!({ "$description": "link", "$ref": "#/500/$value" })
    );
}

#[test]
fn exports_fret_quoted_and_annotated_values_from_selected_layers() {
    let source = r#"@fret(1)
        @tokens { primitive.blue: #0011ff80; size: 12px; turns: 2; style-name: "solid"; }
        @tokens { size: 14; delay: 0.125s; label: "$size"; annotated-length: 2.5rem; }
        theme day {
            @tokens { accent: $(primitive.blue); size: 9px; fast: 120ms; axis: 1.5s; }
            layer components { style (.button) { bg: $(accent); } }
        }
        theme night { @tokens { accent: #000000; } }
        template Main { box { class: "button"; } }
    "#;
    let base = export(source, None);
    assert_eq!(base["size"], json!({ "$type": "number", "$value": 14 }));
    assert_eq!(
        base["delay"],
        json!({ "$type": "duration", "$value": { "value": 0.125, "unit": "s" } })
    );
    assert_eq!(
        base["label"],
        json!({ "$type": "string", "$value": "$size" })
    );
    assert_eq!(
        base["annotated-length"],
        json!({ "$type": "dimension", "$value": { "value": 2.5, "unit": "rem" } })
    );
    assert_eq!(base["primitive"]["blue"]["$value"]["alpha"], 128.0 / 255.0);

    let day = export(source, Some("day"));
    assert_eq!(
        day["size"],
        json!({ "$type": "dimension", "$value": { "value": 9, "unit": "px" } })
    );
    assert_eq!(day["accent"], json!({ "$value": "{primitive.blue}" }));
    assert_eq!(day["fast"]["$value"], json!({ "value": 120, "unit": "ms" }));
    assert_eq!(day["axis"]["$value"], json!({ "value": 1.5, "unit": "s" }));
    assert_eq!(day["primitive"], base["primitive"]);
    assert_eq!(
        export(source, Some("night"))["accent"]["$value"]["hex"],
        "#000000"
    );
    assert!(
        fret_to_dtcg(source, Some("missing"))
            .unwrap_err()
            .to_string()
            .contains("unknown theme")
    );
}

#[test]
fn a_named_import_round_trips_and_keeps_base_types_under_new_group_defaults() {
    let base = json!({ "scale": { "$type": "dimension", "normal": { "$value": { "value": 16, "unit": "px" } } } });
    let overlay = json!({ "scale": { "$type": "number", "mobile": { "$value": 2 } } });
    let theme = "Dense \"mode\" ⭢ \nsecond line";
    let themed = import(&overlay, Some(theme));
    assert!(themed.starts_with("@fret(1)\n\ntheme dtcg_theme_"));
    assert_eq!(export(&themed, Some(theme)), overlay);
    assert!(fret_to_dtcg(&themed, None).is_err());

    let combined = format!(
        "{}{}",
        import(&base, None),
        themed.trim_start_matches("@fret(1)\n\n")
    );
    let merged = export(&combined, Some(theme));
    assert_eq!(merged["scale"]["$type"], "number");
    assert_eq!(
        merged["scale"]["normal"],
        json!({ "$type": "dimension", "$value": { "value": 16, "unit": "px" } })
    );
    assert_eq!(merged["scale"]["mobile"], json!({ "$value": 2 }));
}

#[test]
fn direct_mode_extensions_preserve_a_dtcg_group_named_modes() {
    let light_fill = srgb([1.0; 3], 1.0);
    let dark_fill = srgb([0.094, 0.125, 0.2], 1.0);
    let light_ink = srgb([0.071; 3], 1.0);
    let dark_ink = srgb([0.945, 0.961, 0.976], 1.0);
    let tokens = json!({
        "$extensions": {
            "modes": { "Dark": { "fill": { "$type": "color", "$value": dark_fill } } },
            "org.example": { "version": 1 }
        },
        "fill": { "$type": "color", "$value": light_fill },
        "ink": { "$type": "color", "$value": light_ink, "$extensions": {
            "modes": { "Dark": dark_ink }
        } },
        "modes": { "count": { "$type": "number", "$value": 2 } }
    });
    let source = import(&tokens, None);
    let base = export(&source, None);
    let dark = export(&source, Some("Dark"));
    assert_eq!(base["fill"]["$value"], light_fill);
    assert_eq!(dark["fill"]["$value"], dark_fill);
    assert_eq!(base["ink"]["$value"], light_ink);
    assert_eq!(dark["ink"]["$value"], dark_ink);
    assert_eq!(dark["modes"], tokens["modes"]);
    assert_eq!(base["modes"], tokens["modes"]);
    assert_eq!(
        dark["$extensions"],
        json!({ "org.example": { "version": 1 } })
    );
    assert_eq!(dark["$extensions"], base["$extensions"]);
}

#[test]
fn rejects_invalid_dtcg_shapes_values_and_references() {
    let cases = [
        (json!([]), "group object"),
        (json!({ "bad": 2 }), "token or group object"),
        (
            json!({ "bad.name": { "$type": "number", "$value": 4 } }),
            "path segment",
        ),
        (json!({ "bad": { "$value": 1 } }), "requires a $type"),
        (
            json!({ "bad": { "$type": { "number": null }, "$value": 1 } }),
            "unsupported $type",
        ),
        (
            json!({ "bad": { "$type": "gradient", "$value": {} } }),
            "array of gradient stops",
        ),
        (
            json!({ "bad": { "$type": "number", "$value": 1, "child": {} } }),
            "unexpected child",
        ),
        (
            json!({ "bad": { "$type": "number", "$value": 1, "$description": [] } }),
            "$description",
        ),
        (
            json!({ "bad": { "$type": "number", "$value": 1, "$extensions": true } }),
            "$extensions",
        ),
        (json!({ "bad": { "$extends": "{base}" } }), "$extends"),
        (
            json!({ "bad": { "$type": "number", "$value": u64::MAX } }),
            "i64 range",
        ),
        (
            json!({ "bad": { "$type": "color", "$value": "#123" } }),
            "expected a structured color",
        ),
        (
            json!({ "bad": { "$type": "color", "$value": { "colorSpace": "unrecognized", "components": [0, 0, 0] } } }),
            "color space",
        ),
        (
            json!({ "bad": { "$type": "color", "$value": { "colorSpace": "srgb", "components": [0, 0] } } }),
            "three color components",
        ),
        (
            json!({ "bad": { "$type": "color", "$value": { "colorSpace": "srgb", "components": [0, 0, 0], "alpha": 2.1 } } }),
            "alpha",
        ),
        (
            json!({ "bad": { "$type": "color", "$value": { "colorSpace": "srgb", "components": [0, 0, 0], "hex": "#00000077" } } }),
            "hex fallback",
        ),
        (
            json!({ "bad": { "$type": "dimension", "$value": { "value": 10, "unit": "cm" } } }),
            "px or rem",
        ),
        (
            json!({ "bad": { "$type": "dimension", "$value": { "value": 1e100, "unit": "px" } } }),
            "numeric range",
        ),
        (
            json!({ "bad": { "$type": "duration", "$value": { "value": 1, "unit": "m" } } }),
            "ms or s",
        ),
        (
            json!({ "bad": { "$type": "fontWeight", "$value": 1001 } }),
            "font weight",
        ),
        (
            json!({ "bad": { "$type": "fontFamily", "$value": ["Inter", 11] } }),
            "font name",
        ),
        (
            json!({ "bad": { "$type": "cubicBezier", "$value": [-0.1, 0, 1, 0] } }),
            "first x coordinate",
        ),
        (
            json!({ "bad": { "$type": "typography", "$value": {} } }),
            "fontFamily",
        ),
        (json!({ "bad": { "$value": "{missing}" } }), "unknown token"),
        (json!({ "bad": { "$value": "{bad}" } }), "circular"),
        (
            json!({ "a": { "$value": "{b}" }, "b": { "$value": "{a}" } }),
            "circular",
        ),
        (
            json!({ "a": { "$value": "{b}", "$type": "dimension" }, "b": { "$value": 1, "$type": "number" } }),
            "type mismatch",
        ),
        (
            json!({ "base": { "$type": "shadow", "$value": [] }, "a": { "$type": "shadow", "$value": ["{base}"] } }),
            "must reference one shadow",
        ),
        (
            json!({ "a": { "$ref": "#/base/$value/alpha", "$type": "number" } }),
            "JSON Pointer target is missing",
        ),
        (
            json!({ "a": { "$ref": "https://example.com/tokens#/b/$value" } }),
            "local JSON Pointer",
        ),
        (json!({ "a": { "$ref": "#/b~2/$value" } }), "Pointer escape"),
    ];
    for (tokens, expected) in cases {
        let error = dtcg_to_fret(&tokens.to_string(), None)
            .unwrap_err()
            .to_string();
        assert!(error.contains(expected), "{tokens}: {error}");
    }
    assert!(dtcg_to_fret("{ invalid json }", None).is_err());
    assert!(dtcg_to_fret("{}", Some(" \t")).is_err());
}

#[test]
fn rejects_fret_that_cannot_export_a_standalone_token_document() {
    let cases = [
        ("@tokens { size: $(missing); }", "unknown token"),
        ("@tokens { a: $(b); b: $(a); }", "circular"),
        ("@tokens { a: $(foo::b); }", "unknown token"),
        ("@tokens { a: $(env.vw); }", "local .fret token path"),
        ("@tokens { a: 1; a.child: 2; }", "token and a group"),
        ("@tokens { a: true; }", "literal or a bare token"),
        ("@tokens { a: 1 2; }", "expected leaf end"),
        ("@tokens { a: 50vw; }", "px or rem"),
        ("@tokens { a: host.path; }", "literal or a bare token"),
        (
            r#"@tokens { a: 2; dtcg-metadata: "garbled"; }"#,
            "invalid metadata JSON",
        ),
        (
            r#"@tokens { a: "[]"; dtcg-metadata: "{\"tokens\":{\"a\":{\"json\":true}}}"; }"#,
            "requires a DTCG type",
        ),
    ];
    for (source, expected) in cases {
        let error = fret_to_dtcg(&format!("@fret(1)\n{source}\n"), None)
            .unwrap_err()
            .to_string();
        assert!(error.contains(expected), "{source}: {error}");
    }
    assert!(matches!(
        fret_to_dtcg("@fret(1)\n@tokens { a", None),
        Err(Error::Blueprint(_))
    ));
    assert_eq!(assert_round_trip(&json!({})), "@fret(1)\n\n@tokens {\n}\n");
}

#[test]
fn imported_text_is_verbatim_in_the_store_and_hyphenated_paths_compile() {
    let tokens = json!({
        "font": { "$type": "fontFamily", "$value": "12px" },
        "font-list": { "$type": "fontFamily", "$value": ["12px", "Noto Sans, CJK"] },
        "literal": { "$type": "string", "$value": "hi {name} %7B" },
        "unit": { "$type": "string", "$value": "-1.5e1rem" },
        "color": { "$type": "string", "$value": "#aabbcc" },
        "family-alias": { "$value": "{font}" },
        "palette": { "gray-500": { "$type": "number", "$value": 36 }, "size-2xl": { "$value": "{palette.gray-500}" } },
        "-numeric": { "$type": "number", "$value": 10 }
    });
    let source = assert_round_trip(&tokens);
    let source = format!(
        r#"{source}
        template Main {{ box {{ key: "sample"; width: $(palette.gray-500) - 2; height: $(palette.size-2xl) + $(dtcg-x2d6e756d65726963); }} }}
    "#
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(&source).unwrap(),
        "Main",
        Some(MountId("palette".into())),
    )
    .unwrap();
    for (name, expected) in [
        ("font", "12px"),
        ("family-alias", "12px"),
        ("font-list", "12px, \"Noto Sans, CJK\""),
        ("literal", "hi {name} %7B"),
        ("unit", "-1.5e1rem"),
        ("color", "#aabbcc"),
    ] {
        let path = store.find_path(&format!("palette.${name}")).unwrap();
        assert_eq!(store.get(path), Some(&UiValue::from(expected)), "{name}");
    }
    let sample = tree.find_by_key(mount.root(), "sample").unwrap();
    let style = tree.style(sample).unwrap();
    assert_eq!(style.width, Length::Px(34.0));
    assert_eq!(style.height, Length::Px(46.0));
}

#[test]
fn only_canonical_lowercase_escapes_decode_and_collisions_are_explicit() {
    let decoded = export("@fret(1)\n@tokens { dtcg-x2f: 11; dtcg-x61: 22; }\n", None);
    assert_eq!(decoded["/"]["$value"], 11);
    assert_eq!(decoded["dtcg-x61"]["$value"], 22);
    assert!(fret_to_dtcg("@fret(1)\n@tokens { dtcg-x2F: 11; }", None).is_err());
}

#[test]
fn an_overlay_does_not_use_group_defaults_from_a_different_layer() {
    let base = import(
        &json!({"g": { "$type": "dimension", "size": { "$value": { "value": 12, "unit": "px" } } }}),
        None,
    );
    let source = format!("{base}theme compact {{ @tokens {{ g.opacity: 1; }} }}");
    let result = export(&source, Some("compact"));
    assert_eq!(result["g"]["$type"], "dimension");
    assert_eq!(
        result["g"]["opacity"],
        json!({ "$type": "number", "$value": 1 })
    );
    assert_eq!(
        result["g"]["size"],
        json!({ "$value": { "value": 12, "unit": "px" } })
    );
}

#[test]
fn group_extension_deep_merges_groups_and_replaces_entire_tokens() {
    let tokens = json!({
        "base/config": {
            "$type": "number",
            "$description": "base",
            "fields": {
                "gap": { "$value": 4, "$description": "old" },
                "margin": { "$value": 8 },
                "$root": { "$value": 1 }
            },
            "inherited-only": { "count": { "$value": 6 } },
            "kept": { "$value": 23 }
        },
        "second": {
            "$extends": "{base/config}",
            "fields": { "gap": { "$value": 5 }, "new": { "$value": 11 } },
            "copy": { "$extends": "{second.inherited-only}" }
        },
        "third": {
            "$extends": "#/second",
            "$type": "duration",
            "$description": "local",
            "fields": { "time": { "$value": { "value": 90, "unit": "ms" } } }
        },
        "schema-ref": { "$ref": "#/base~1config", "fields": { "gap": { "$value": 17 } } },
        "nested-extend": { "$extends": "{second.fields}" },
        "inherited-target": { "$extends": "{third.fields}" },
        "copied-target": { "$extends": "{second.inherited-only}" },
        "alias": { "$value": "{third.fields.margin}" }
    });
    let source = import(&tokens, None);
    let expanded = export(&source, None);
    assert_eq!(
        expanded["second"]["fields"],
        json!({ "gap": { "$value": 5 }, "new": { "$value": 11 }, "margin": { "$value": 8 }, "$root": { "$value": 1 } })
    );
    assert_eq!(expanded["second"]["$description"], "base");
    assert_eq!(expanded["third"]["$description"], "local");
    assert_eq!(
        expanded["third"]["kept"],
        json!({ "$type": "number", "$value": 23 })
    );
    assert_eq!(
        expanded["third"]["fields"]["time"],
        json!({ "$value": { "value": 90, "unit": "ms" } })
    );
    assert_eq!(expanded["schema-ref"]["fields"]["gap"]["$value"], 17);
    assert_eq!(expanded["nested-extend"]["margin"]["$value"], 8);
    assert_eq!(expanded["nested-extend"]["new"]["$value"], 11);
    assert_eq!(expanded["nested-extend"]["$type"], "number");
    assert_eq!(expanded["inherited-target"]["margin"]["$type"], "number");
    assert_eq!(expanded["inherited-target"]["$type"], "duration");
    assert_eq!(expanded["copied-target"]["count"]["$value"], 6);
    assert_eq!(expanded["second"]["copy"]["count"]["$value"], 6);
    assert_eq!(expanded["alias"]["$value"], "{third.fields.margin}");
    assert!(expanded["second"].get("$extends").is_none());
    assert_eq!(export(&import(&expanded, None), None), expanded);
}

#[test]
fn strict_pointers_resolve_arrays_metadata_and_same_token_components() {
    let tokens = json!({
        "$extensions": { "org.example": { "01": 42, "braces": "{verbatim}" } },
        "color/~": { "$type": "color", "$value": { "colorSpace": "srgb", "components": [0.2, 0.4, 0.8] } },
        "component": { "$type": "number", "$ref": "#/color~1~0/$value/components/0" },
        "metadata": { "$type": "number", "$value": { "$ref": "#/$extensions/org.example/01" } },
        "braces": { "$type": "string", "$ref": "#/$extensions/org.example/braces" },
        "whole": { "$ref": "#/color~1~0" },
        "tint": { "$type": "color", "$value": { "colorSpace": "srgb", "components": [
            { "$ref": "#/color~1~0/$value/components/1" },
            { "$ref": "#/tint/$value/components/0" }, 0
        ], "alpha": 0.001 } }
    });
    let source = assert_round_trip(&tokens);
    assert!(source.contains("component: 0.2"), "{source}");
    assert!(source.contains("metadata: 42"), "{source}");
    assert!(source.contains("tint: #66660000"), "{source}");
    let changed = source.replace("component: 0.2", "component: 0.3");
    assert_eq!(
        export(&changed, None)["component"],
        json!({ "$type": "number", "$value": 0.3 })
    );
}

#[test]
fn rejects_bad_group_targets_and_pointer_paths_and_detects_cycles() {
    let base = json!({
        "c": { "$type": "color", "$value": { "colorSpace": "srgb", "components": [0, 0, 0] } },
        "alias": { "$ref": "#/c" },
        "group": { "x": { "$type": "number", "$value": 3 } },
        "extended": { "$extends": "{group}" }
    });
    for (pointer, diagnostic) in [
        ("#/alias/$value", "missing \"$value\""),
        ("#/c/components/0", "missing \"components\""),
        ("#/c/$value/components/01", "array index"),
        ("#/c/$value/components/+0", "array index"),
        ("#/c/$value/components/-", "array index"),
        ("#/c/$value/components/3", "missing \"3\""),
        ("#/extended/x/$value", "missing \"x\""),
        ("#/c~2/$value", "Pointer escape"),
        ("#/%ff", "fragment encoding"),
    ] {
        let mut tokens = base.clone();
        tokens["bad"] = json!({ "$type": "number", "$ref": pointer });
        let error = dtcg_to_fret(&tokens.to_string(), None)
            .unwrap_err()
            .to_string();
        assert!(error.contains(diagnostic), "{pointer}: {error}");
    }
    for (tokens, diagnostic) in [
        (
            json!({ "a": { "$extends": "{b}" }, "b": { "$extends": "#/a" } }),
            "circular group extension",
        ),
        (
            json!({ "a": { "nested": { "$extends": "{a}" } } }),
            "circular group extension",
        ),
        (
            json!({ "a": { "$extends": "{n}" }, "n": { "$type": "number", "$value": 1 } }),
            "declared group",
        ),
        (
            json!({ "a": { "$ref": "#/b/$value" }, "b": { "$value": "{a}" } }),
            "circular token reference",
        ),
        (
            json!({ "a": { "$type": "color", "$value": { "colorSpace": "srgb", "components": [
            { "$ref": "#/a/$value/components/1" }, { "$ref": "#/a/$value/components/0" }, 0
        ] } } }),
            "circular JSON Pointer",
        ),
    ] {
        let error = dtcg_to_fret(&tokens.to_string(), None)
            .unwrap_err()
            .to_string();
        assert!(error.contains(diagnostic), "{tokens}: {error}");
    }
}

#[test]
fn typed_gradients_and_transitions_preserve_their_references() {
    let tokens = json!({
        "color": { "$type": "color", "$value": srgb([0.071, 0.204, 0.337], 1.0) },
        "duration": { "$type": "duration", "$value": { "value": 180, "unit": "ms" } },
        "ease": { "$type": "cubicBezier", "$value": [0.3, 0, 0.7, 1] },
        "start": { "$type": "gradient", "$value": [{ "color": "{color}", "position": -2 }] },
        "gradient": { "$type": "gradient", "$value": ["{start}", { "color": "{color}", "position": 2 }] },
        "gradient-alias": { "$value": "{gradient}" },
        "motion": { "$type": "transition", "$value": { "duration": "{duration}", "delay": { "value": 0, "unit": "ms" }, "timingFunction": { "$ref": "#/ease/$value" } } }
    });
    let source = assert_round_trip(&tokens);
    assert!(source.contains("gradient-alias: $(gradient)"));
    assert!(source.contains("motion: "));
    parse_blueprint(&source).unwrap().compile(&[]).unwrap();

    let mut invalid = tokens.clone();
    invalid["motion"]["$value"]["duration"] = json!("{color}");
    assert!(
        dtcg_to_fret(&invalid.to_string(), None)
            .unwrap_err()
            .to_string()
            .contains("type mismatch")
    );
    invalid = tokens;
    invalid["gradient"]["$value"][0] = json!("{gradient-alias}");
    assert!(
        dtcg_to_fret(&invalid.to_string(), None)
            .unwrap_err()
            .to_string()
            .contains("circular")
    );
}

#[test]
fn a_red_edit_preserves_unmodified_components_alpha_and_exact_extension_numbers() {
    let input = r##"{
        "$extensions": { "org.example.id": 18446744073709551617 },
        "paint": { "$type": "color", "$value": { "colorSpace": "srgb", "components": [0.12, 0.345678901234567891, "none"], "alpha": 0.001 },
                   "$extensions": { "org.example": [18446744073709551619, 1.23000000000000000001] } }
    }"##;
    let source = dtcg_to_fret(input, None).unwrap();
    let untouched = fret_to_dtcg(&source, None).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&untouched).unwrap(),
        serde_json::from_str::<Value>(input).unwrap()
    );
    assert!(source.contains("paint: #1f580000"), "{source}");
    let edited = source.replace("paint: #1f580000", "paint: #80580000");
    let converted = fret_to_dtcg(&edited, None).unwrap();
    for number in [
        "18446744073709551617",
        "18446744073709551619",
        "1.23000000000000000001",
        "0.345678901234567891",
    ] {
        assert!(converted.contains(number), "{converted}");
    }
    let paint = &serde_json::from_str::<Value>(&converted).unwrap()["paint"]["$value"];
    assert_eq!(paint["components"][0], json!(128.0 / 255.0));
    assert_eq!(paint["components"][2], "none");
    assert_eq!(paint["alpha"], 0.001);
    assert_eq!(paint["hex"], "#805800");
}

#[test]
fn wide_gamut_keeps_exact_components_when_projected_to_mountable_colors() {
    let input = r##"{
        "p3": { "$type": "color", "$value": {"colorSpace": "display-p3", "components": [1, 0.1234567890123456789, "none"], "hex": "#123456", "alpha": 0.25} },
        "lch": { "$type": "color", "$value": {"colorSpace": "oklch", "components": [0.7016123456789012345, 0.3225, 328.363]} }
    }"##;
    let source = dtcg_to_fret(input, None).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted_source =
        format!("{source}\ntemplate Main {{ box {{ key: \"sample\"; bg: $(p3) }} }}\n");
    let mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(&mounted_source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let swatch = tree.find_by_key(mount.root(), "sample").unwrap();
    assert_eq!(
        tree.style(swatch).unwrap().background,
        Color::from_hex("#12345640").unwrap()
    );
    let unchanged = fret_to_dtcg(&source, None).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&unchanged).unwrap(),
        serde_json::from_str::<Value>(input).unwrap()
    );
    for number in ["0.7016123456789012345", "0.1234567890123456789"] {
        assert!(unchanged.contains(number), "{unchanged}");
    }

    let authored = r#"@fret(1)
@tokens {
    p3: display_p3(1, 0.1234567890123456789, 0, 0.25)
    lch: oklch(0.7016123456789012345, 0.3225, 328.363deg)
}
"#;
    let authored = fret_to_dtcg(authored, None).unwrap();
    let value: Value = serde_json::from_str(&authored).unwrap();
    assert_eq!(value["p3"]["$value"]["colorSpace"], "display-p3");
    assert_eq!(value["p3"]["$value"]["alpha"], 0.25);
    assert_eq!(value["lch"]["$value"]["colorSpace"], "oklch");
    assert_eq!(value["lch"]["$value"]["components"][1], 0.3225);
    let round_trip = fret_to_dtcg(&dtcg_to_fret(&authored, None).unwrap(), None).unwrap();
    assert_eq!(round_trip, authored);
}

#[test]
fn linear_srgb_projection_and_p3_fallback_remain_editable() {
    let tokens = json!({
        "fallback": { "$type": "color", "$value": { "colorSpace": "display-p3", "components": [1, 0, 0], "hex": "#123456", "alpha": 0.25 } },
        "linear": { "$type": "color", "$value": { "colorSpace": "srgb-linear", "components": [0.25, 0.5, 0.75] } }
    });
    let source = assert_round_trip(&tokens);
    let blueprint = parse_blueprint(&source).unwrap();
    let declarations = &blueprint.declarations("tokens").next().unwrap().children;
    let linear = declarations
        .iter()
        .find(|node| node.tag.trim_start_matches('$') == "linear")
        .unwrap();
    assert_eq!(
        linear.arg(0).unwrap().value,
        PropExpr::Literal(UiValue::Color(Color::from_srgb8(137, 188, 225, 255))),
        "{source}"
    );
    let edited = source.replace("fallback: #12345640", "fallback: #22345640");
    let value = &export(&edited, None)["fallback"]["$value"];
    assert_eq!(value["hex"], "#223456");
    assert_eq!(value["components"], json!([1, 0, 0]));
    assert_eq!(value["alpha"], 0.25);
}

#[test]
fn provider_export_uses_import_order_namespace_and_each_declaring_files_types() {
    let mut provider = MemoryAssetProvider::default();
    let root = AssetUri::new("ui/main.fret").unwrap();
    let a = import(
        &json!({ "g": { "$type": "dimension", "space": { "$value": { "value": 1.25, "unit": "rem" } } } }),
        None,
    );
    let b = import(
        &json!({ "g": { "$type": "number", "opacity": { "$value": 1 } } }),
        None,
    );
    let namespaced = import(
        &json!({
            "rgb": { "$type": "color", "$value": { "colorSpace": "srgb", "components": [0.25, 0, 0] } },
            "red": { "$type": "number", "$ref": "#/rgb/$value/components/0" },
            "alias": { "$ref": "#/rgb/$value" }
        }),
        None,
    );
    for (uri, text) in [
        ("ui/a.fret", a),
        ("ui/b.fret", b),
        ("ui/scope/sub.fret", namespaced),
    ] {
        provider
            .insert(uri, AssetBytes::Shared(text.into_bytes().into()))
            .unwrap();
    }
    for (uri, text) in [
        (
            root.as_str(),
            r#"@fret(1)
            import "a.fret"
            import "b.fret"
            import "scope/index.fret" as brand
            @tokens { shared: 12; order: 1; chosen: $(brand::public); }
            theme compact {
                @tokens { order: 2; }
                import "overlay.fret"
                @tokens { overlay: $(order); }
            }
        "#,
        ),
        (
            "ui/scope/index.fret",
            r#"@fret(1)
            import "sub.fret" as tones
            @tokens { public: $(tones::red); fallback: $(shared); }
            theme dark { @tokens { public: 9; } }
        "#,
        ),
        (
            "ui/overlay.fret",
            "@fret(1)\n@tokens { order: 3; g.width: 7; wait: 0.125s; }",
        ),
    ] {
        provider
            .insert(uri, AssetBytes::Shared(text.as_bytes().into()))
            .unwrap();
    }
    let selected = fret_to_dtcg_with_provider(&mut provider, &root, Some("compact")).unwrap();
    let result: Value = serde_json::from_str(&selected).unwrap();
    assert_eq!(result["g"]["$type"], "number");
    assert_eq!(result["g"]["opacity"], json!({ "$value": 1 }));
    assert_eq!(
        result["g"]["space"],
        json!({ "$type": "dimension", "$value": { "value": 1.25, "unit": "rem" } })
    );
    assert_eq!(
        result["wait"]["$value"],
        json!({ "value": 0.125, "unit": "s" })
    );
    assert_eq!(result["order"]["$value"], 3);
    assert_eq!(result["overlay"]["$value"], "{order}");
    assert_eq!(result["chosen"]["$value"], "{brand.public}");
    assert_eq!(result["brand"]["public"]["$value"], "{brand.tones.red}");
    assert_eq!(result["brand"]["fallback"]["$value"], "{shared}");
    assert_eq!(
        result["brand"]["tones"]["red"]["$ref"],
        "#/brand/tones/rgb/$value/components/0"
    );
    assert_eq!(
        result["brand"]["tones"]["alias"]["$ref"],
        "#/brand/tones/rgb/$value"
    );
    assert_eq!(
        fret_to_dtcg_with_provider(&mut provider, &root, Some("compact")).unwrap(),
        selected
    );

    let dark = fret_to_dtcg_with_provider(&mut provider, &root, Some("brand::dark")).unwrap();
    let dark: Value = serde_json::from_str(&dark).unwrap();
    assert_eq!(dark["brand"]["public"]["$value"], 9);
    assert_eq!(dark["order"]["$value"], 1);
}

#[test]
fn single_file_reports_unresolved_imports_only_for_selected_layers() {
    let source = r#"@fret(1)
        @tokens { count: 1; }
        theme light { @tokens { count: 2; } }
        theme dark { import "dark.fret"; }
    "#;
    assert_eq!(export(source, None)["count"]["$value"], 1);
    assert_eq!(export(source, Some("light"))["count"]["$value"], 2);
    let error = fret_to_dtcg(source, Some("dark")).unwrap_err().to_string();
    assert!(
        error.contains("dark.fret") && error.contains("unresolved import"),
        "{error}"
    );
    let error = fret_to_dtcg(
        &source.replacen("@fret(1)", "@fret(1)\nimport \"shared.fret\"", 1),
        Some("light"),
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("shared.fret") && error.contains("unresolved import"),
        "{error}"
    );
}

#[test]
fn provider_export_reports_pending_assets() {
    struct Pending;
    impl AssetProvider for Pending {
        fn fetch(&mut self, _: &str) -> AssetStatus {
            AssetStatus::Pending
        }
        fn revision(&self, _: &str) -> Option<u64> {
            None
        }
    }
    let root = AssetUri::new("palette.fret").unwrap();
    let error = fret_to_dtcg_with_provider(&mut Pending, &root, None)
        .unwrap_err()
        .to_string();
    assert!(error.contains("pending assets: palette.fret"), "{error}");
}
