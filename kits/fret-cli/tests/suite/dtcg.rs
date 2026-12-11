use fret_core::{
    UiTree,
    layout::{AxisSizing, Length},
};
use fret_data::{
    DataStore,
    asset::{AssetBytes, AssetProvider, AssetStatus, AssetUri, MemoryAssetProvider},
    runtime::FretBundle,
};
use fret_render::Color;
use serde_json::{Value, json};

use fret_cli::dtcg::{
    dtcg_to_fret, fret_to_dtcg, fret_to_dtcg_modes_with_provider, fret_to_dtcg_with_provider,
    migrate_dtcg_to_fret,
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
    assert!(source.contains("brand: Color = #336699"), "{source}");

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
    assert!(source.contains("brand: Color = #33669980"), "{source}");
    assert!(
        source.contains("alias: Color = $DtcgTokens.palette.brand"),
        "{source}"
    );
    FretBundle::compile_single_module(&source).unwrap();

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
/// dtcg-metadata: "{\"tokens\":{\"brand\":{\"original\":\"#336699\",\"properties\":{\"$type\":\"color\"}}}}"
export tokens Palette { brand: Color = #336699 }
"##;
    let legacy_composite = r##"@fret(1)
/// dtcg-metadata: "{\"tokens\":{\"gradient\":{\"json\":true,\"properties\":{\"$type\":\"gradient\"}}}}"
export tokens Palette { gradient: String = "[{\"color\":\"#336699\",\"position\":0}]" }
"##;
    let root = AssetUri::new("src/tokens.fret").unwrap();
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
    assert!(source.contains("\"500\": Color = #1d66cc80"), "{source}");
    assert!(source.contains("action: Color = $DtcgTokens.primitive.blue[\"500\"]"));
    assert!(source.contains("button: Color = $DtcgTokens.semantic.action"));
    FretBundle::compile_single_module(&source).unwrap();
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
    assert!(source.contains("font: String = \"Inter\""));
    assert!(source.contains("family: String = \"Inter, \\\"Noto Sans, CJK\\\", sans-serif\""));
    assert!(source.contains("weight: Number = 600"));
    assert!(source.contains("slow: Duration = 1.5s"));
    assert!(source.contains("pixel: Length = -0.125px"));
    FretBundle::compile_single_module(&source).unwrap();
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
    assert!(source.contains("ease: String = \"[0.2,-0.75,0.8,1.25]\""));
    assert!(source.contains("\"shadow-alias\": String = $DtcgTokens.deep"));
    assert!(source.contains("{paint}"));
    FretBundle::compile_single_module(&source).unwrap();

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
        .replace("paint: Color = #004dffb3", "paint: Color = #33669940")
        .replace(
            "alias: Color = $DtcgTokens.paint",
            "alias: Color = $DtcgTokens.other",
        )
        .replace(
            "family: String = \"Inter, sans-serif\"",
            "family: String = \"Noto Sans\"",
        )
        .replace("weight: Number = 700", "weight: Number = 637.5")
        .replace("1.5s", "1500ms")
        .replace("0.75rem", "12px")
        .replace("scale: Number = 1", "scale: Number = 2.5")
        .replace("label: String = \"Before\"", "label: String = \"After\"");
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
    assert!(source.contains("tokens: Number = 5"));
    assert!(source.contains("\"500\": Number = 6"));
    let edited = source
        .lines()
        .map(|line| {
            if line.trim_start().starts_with("pointer: ") {
                "    pointer: Number = $DtcgTokens[\"500\"]\n".to_owned()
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
fn exports_typed_values_and_inherited_theme_overrides() {
    let source = r#"@fret(1)
        tokens Palette as palette {
            primitive { blue: Color = #0011ff80 }
            size: Length = 14px
            delay: Duration = 0.125s
            label: String = "$size"
            "annotated-length": Length = 2.5rem
            accent: Color = #ffffff
            fast: Duration = 100ms
            axis: Duration = 1s
        }
        theme day for Palette {
            accent = $palette.primitive.blue
            size = 9px
            fast = 120ms
            axis = 1.5s
        }
        theme night for Palette extends day { accent = #000000 }
        export component Main() { row(bg: $palette.accent) @theme(apply: night) }
    "#;
    let base = export(source, None);
    assert_eq!(base["size"]["$value"], json!({ "value": 14, "unit": "px" }));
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
    assert_eq!(day["size"]["$value"], json!({ "value": 9, "unit": "px" }));
    assert_eq!(day["accent"], json!({ "$value": "{primitive.blue}" }));
    assert_eq!(day["fast"]["$value"], json!({ "value": 120, "unit": "ms" }));
    assert_eq!(day["axis"]["$value"], json!({ "value": 1.5, "unit": "s" }));
    assert_eq!(day["primitive"], base["primitive"]);
    let night = export(source, Some("night"));
    assert_eq!(night["accent"]["$value"]["hex"], "#000000");
    assert_eq!(night["size"], day["size"]);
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
    assert!(themed.contains("export theme dtcg_theme_"));
    assert_eq!(export(&themed, Some(theme)), overlay);
    assert!(fret_to_dtcg(&themed, None).is_err());
    FretBundle::compile_single_module(&themed).unwrap();

    let mut modes = base.clone();
    modes["$extensions"] = json!({"fret": {"modes": {theme: overlay}}});
    let combined = import(&modes, None);
    let merged = export(&combined, Some(theme));
    assert_eq!(export(&combined, None), base);
    assert_eq!(merged["scale"]["$type"], "number");
    assert_eq!(
        merged["scale"]["normal"],
        json!({ "$type": "dimension", "$value": { "value": 16, "unit": "px" } })
    );
    assert_eq!(merged["scale"]["mobile"], json!({ "$value": 2 }));
    FretBundle::compile_single_module(&combined).unwrap();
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
        (
            "tokens Shape { size: Number = $Shape.missing }",
            "unknown token",
        ),
        (
            "tokens Shape { a: Number = $Shape.b; b: Number = $Shape.a }",
            "circular",
        ),
        (
            "tokens Shape { a: Number = $foo::Shape.b }",
            "unknown token",
        ),
        (
            "tokens Shape { a: Length = $view.w }",
            "local .fret token path",
        ),
        (
            "tokens Shape { a: Number = 1; a { child: Number = 2 } }",
            "duplicate token or group key",
        ),
        ("tokens Shape { a: Bool = true }", "literal or a bare token"),
        ("tokens Shape { a: Number = 1 2 }", "expected"),
        ("tokens Shape { a: Length = 50vw }", "px or rem"),
        (
            "tokens Shape { a: Number = host.path }",
            "literal or a bare token",
        ),
        (
            r#"/// dtcg-metadata: "garbled"
tokens Shape { a: Number = 2 }"#,
            "invalid metadata JSON",
        ),
        (
            r#"/// dtcg-metadata: "{\"tokens\":{\"a\":{\"json\":true}}}"
tokens Shape { a: String = "[]" }"#,
            "requires a DTCG type",
        ),
    ];
    for (source, expected) in cases {
        let error = fret_to_dtcg(&format!("@fret(1)\n{source}\n"), None)
            .unwrap_err()
            .to_string();
        assert!(error.contains(expected), "{source}: {error}");
    }
    assert!(fret_to_dtcg("@fret(1)\ntokens Shape { a", None).is_err());
    assert_eq!(
        assert_round_trip(&json!({})),
        "@fret(1)\n\nexport tokens DtcgTokens {\n}\n"
    );
}

#[test]
fn imported_text_is_verbatim_and_quoted_paths_compile() {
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
export component Main() {{
    col &sample(w: ($DtcgTokens.palette["gray-500"] - 2) * 1px,
                h: ($DtcgTokens.palette["size-2xl"] + $DtcgTokens["-numeric"]) * 1px) {{
        text &font($DtcgTokens.font)
        text &family_alias($DtcgTokens["family-alias"])
        text &font_list($DtcgTokens["font-list"])
        text &literal($DtcgTokens.literal)
        text &unit($DtcgTokens.unit)
        text &color($DtcgTokens.color)
    }}
}}
"#
    );
    let mut tree = UiTree::new();
    let bundle = FretBundle::compile_single_module(&source).unwrap();
    let mount = bundle
        .mount("Main", &mut tree, &mut DataStore::new(), Default::default())
        .unwrap();
    for (name, expected) in [
        ("font", "12px"),
        ("family_alias", "12px"),
        ("font_list", "12px, \"Noto Sans, CJK\""),
        ("literal", "hi {name} %7B"),
        ("unit", "-1.5e1rem"),
        ("color", "#aabbcc"),
    ] {
        let node = mount.named_node(name).unwrap();
        assert_eq!(
            tree.text_content(node).unwrap().as_str(),
            expected,
            "{name}"
        );
    }
    let sample = mount.named_node("sample").unwrap();
    let style = tree.style(sample).unwrap();
    assert_eq!(style.w, Some(AxisSizing::Fixed(Length::Px(34.0))));
    assert_eq!(style.h, Some(AxisSizing::Fixed(Length::Px(46.0))));
}

#[test]
fn quoted_token_keys_round_trip_and_normalized_duplicates_fail() {
    let decoded = export(
        r#"@fret(1)
        tokens Keys { "/": Number = 11; "dtcg-x61": Number = 22 }
    "#,
        None,
    );
    assert_eq!(decoded["/"]["$value"], 11);
    assert_eq!(decoded["dtcg-x61"]["$value"], 22);
    let duplicate = fret_to_dtcg(
        r#"@fret(1)
        tokens Keys { key: Int = 1; "key": Int = 2 }
    "#,
        None,
    )
    .unwrap_err();
    assert!(duplicate.to_string().contains("duplicate"));
}

#[test]
fn an_overlay_does_not_use_group_defaults_from_a_different_layer() {
    let base = import(
        &json!({"g": {"$type": "dimension", "size": {"$value": {"value": 12, "unit": "px"}}}}),
        None,
    );
    let source = format!(
        "{base}tokens Effects {{ g {{ opacity: Number = 0.5 }} }}\ntheme compact for Effects {{ g {{ opacity = 1 }} }}\n"
    );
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
    assert!(source.contains("component: Number = 0.2"), "{source}");
    assert!(source.contains("metadata: Number = 42"), "{source}");
    assert!(source.contains("tint: Color = #66660000"), "{source}");
    let changed = source.replace("component: Number = 0.2", "component: Number = 0.3");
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
    assert!(source.contains("\"gradient-alias\": String = $DtcgTokens.gradient"));
    assert!(source.contains("motion: String = "));
    FretBundle::compile_single_module(&source).unwrap();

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
    assert!(source.contains("paint: Color = #1f580000"), "{source}");
    let edited = source.replace("paint: Color = #1f580000", "paint: Color = #80580000");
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
    let mounted_source = format!(
        r#"{source}
        export component Main() {{ row &sample(bg: $DtcgTokens.p3) }}
    "#
    );
    let bundle = FretBundle::compile_single_module(&mounted_source).unwrap();
    let mount = bundle
        .mount("Main", &mut tree, &mut DataStore::new(), Default::default())
        .unwrap();
    let swatch = mount.named_node("sample").unwrap();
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
tokens Palette {
    linear: Color = linear_rgba(1, 0.1234567890123456789, 0, 0.25)
    lch: Color = oklch(0.7016123456789012345, 0.3225, 328.363deg)
}
"#;
    let authored = fret_to_dtcg(authored, None).unwrap();
    let value: Value = serde_json::from_str(&authored).unwrap();
    assert_eq!(value["linear"]["$value"]["colorSpace"], "srgb-linear");
    assert_eq!(value["linear"]["$value"]["alpha"], 0.25);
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
    assert!(source.contains("linear: Color = #89bce1"), "{source}");
    FretBundle::compile_single_module(&source).unwrap();
    let edited = source.replace("fallback: Color = #12345640", "fallback: Color = #22345640");
    let value = &export(&edited, None)["fallback"]["$value"];
    assert_eq!(value["hex"], "#223456");
    assert_eq!(value["components"], json!([1, 0, 0]));
    assert_eq!(value["alpha"], 0.25);
}

#[test]
fn provider_export_uses_import_order_namespace_and_each_declaring_files_types() {
    let mut provider = MemoryAssetProvider::default();
    let root = AssetUri::new("src/main.fret").unwrap();
    let a = import(
        &json!({ "g": { "$type": "dimension", "space": { "$value": { "value": 1.25, "unit": "rem" } } } }),
        None,
    ).replace("DtcgTokens", "Spacing");
    let b = import(
        &json!({ "g": { "$type": "number", "opacity": { "$value": 1 } } }),
        None,
    )
    .replace("DtcgTokens", "Effects");
    let namespaced = import(
        &json!({
            "rgb": { "$type": "color", "$value": { "colorSpace": "srgb", "components": [0.25, 0, 0] } },
            "red": { "$type": "number", "$ref": "#/rgb/$value/components/0" },
            "alias": { "$ref": "#/rgb/$value" }
        }),
        None,
    );
    for (uri, text) in [
        ("src/a.fret", a),
        ("src/b.fret", b),
        ("src/scope/sub.fret", namespaced),
    ] {
        provider
            .insert(uri, AssetBytes::Shared(text.into_bytes().into()))
            .unwrap();
    }
    for (uri, text) in [
        (
            root.as_str(),
            r#"@fret(1)
            import { Spacing } from "./a.fret"
            import "./b.fret"
            import "./scope/index.fret" as brand
            tokens MainTokens {
                order: Number = 1
                chosen: Number = $brand::Brand.public
                overlay: Number = $MainTokens.order
                wait: Duration = 0.125s
            }
            theme dense for MainTokens { order = 2 }
            theme compact for MainTokens extends dense { order = 3 }
        "#,
        ),
        (
            "src/shared.fret",
            "@fret(1)\nexport tokens Shared { shared: Number = 12 }\n",
        ),
        (
            "src/scope/index.fret",
            r#"@fret(1)
            import "./sub.fret" as tones
            import { Shared } from "../shared.fret"
            export tokens Brand {
                public: Number = $tones.red
                fallback: Number = $Shared.shared
            }
            export theme dark for Brand { public = 9 }
        "#,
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
    assert_eq!(result["brand"]["fallback"]["$value"], "{brand.shared}");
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
fn single_file_reports_unresolved_module_imports() {
    let source = r#"@fret(1)
        tokens Counts { count: Number = 1 }
        theme light for Counts { count = 2 }
    "#;
    assert_eq!(export(source, None)["count"]["$value"], 1);
    assert_eq!(export(source, Some("light"))["count"]["$value"], 2);
    let error = fret_to_dtcg(
        &source.replacen("@fret(1)", "@fret(1)\nimport \"./shared.fret\"", 1),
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
