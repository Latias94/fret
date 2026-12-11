use fret_data::parse_blueprint;
use fret_tooling::{
    SEMANTIC_TOKENS,
    context_pack::{
        CONTEXT_PACK_SCHEMA_VERSION, CONTEXT_PACK_TOKEN_LIMIT, context_pack, estimate_tokens,
    },
    load_descriptor_catalog_json, merge_descriptor_catalogs, standard_descriptor_catalog,
};
use serde_json::Value;

fn under_budget(text: &str, json: &str) {
    for (format, output) in [("text", text), ("compact JSON", json)] {
        assert!(
            estimate_tokens(output) <= CONTEXT_PACK_TOKEN_LIMIT,
            "{format} used {} estimated tokens",
            estimate_tokens(output),
        );
    }
}

#[test]
fn pack_contains_descriptor_and_authored_component_contracts() {
    let authored = parse_blueprint(
        r#"@fret(1)
tokens Brand as brand { surface: Color = #224488 }
export component Panel(inout ratio: Number = 0.5, ...root: Props<Layout>) {
    event change(Number)
    col(...root) {
        text("Panel") as export part caption: Skin<Paint, Typography>
        slot detail { text("Default") }
    }
}
"#,
    )
    .unwrap();
    let standard = standard_descriptor_catalog();
    let extension =
        load_descriptor_catalog_json(include_str!("../fixtures/scrubber.json")).unwrap();
    let catalog = merge_descriptor_catalogs([&standard, &extension]).unwrap();
    let pack = context_pack(&catalog, &["timeline::Scrubber", "Panel"], &[&authored]);
    let json = pack.to_json().unwrap();
    let text = pack.to_text();
    let wire: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(wire["schema_version"], CONTEXT_PACK_SCHEMA_VERSION);
    assert_eq!(wire["unresolved_targets"], 0);
    for term in [
        "@fret(1)",
        "$AppTokens.space.md",
        "brand.surface",
        "Panel [component]",
        "inout ratio: Number (default)",
        "event change(Number)",
        "slot detail",
        "as export part caption",
        "timeline::Scrubber [descriptor v3]",
        "port visible <=> Bool on visibility_change default via default_visible using .change",
        "event visibility_change(Bool)",
        "as part track 1..1",
        "out scrubbing: Bool",
    ] {
        assert!(text.contains(term), "missing {term}\n{text}");
    }
    let tokens = wire["tokens"].as_array().unwrap();
    for sample in [
        "surface.base",
        "text.primary",
        "accent.primary",
        "border.subtle",
        "status.info",
        "space.xs",
        "radius.sm",
        "font.ui",
    ] {
        assert!(SEMANTIC_TOKENS.contains(&sample));
        assert!(tokens.contains(&Value::from(format!("AppTokens.{sample}"))));
    }
    under_budget(&text, &json);
}

#[test]
fn worst_case_payload_is_valid_bounded_and_order_independent() {
    let mut catalog = standard_descriptor_catalog();
    let oversized = "q".repeat(5_000);
    let mut extension = load_descriptor_catalog_json(include_str!("../fixtures/scrubber.json"))
        .unwrap()
        .get("timeline", "Scrubber")
        .unwrap()
        .clone();
    extension.key = format!("Scrubber{oversized}");
    catalog.register(extension).unwrap();
    let mut authored = String::from("@fret(1)\ntokens Tokens as palette {\n    token {\n");
    for index in 0..400 {
        authored.push_str(&format!("        family_{index}: Color = #fff\n"));
    }
    authored.push_str(&format!(
        "        {oversized}: Color = #fff\n    }}\n}}\nexport component Main() {{ frame }}\n"
    ));
    let authored = parse_blueprint(&authored).unwrap();
    let ids: Vec<_> = catalog
        .iter()
        .map(|tag| format!("{}::{}", tag.package, tag.key))
        .collect();
    let unknown = format!("{}\"\\\u{2603}", "unknown_".repeat(300));
    let explicit_token = format!("palette.token.{oversized}");
    let mut targets: Vec<_> = ids.iter().map(String::as_str).collect();
    targets.extend([
        "row",
        "row",
        "palette.token.family_399",
        "$palette.token.family_399",
        &unknown,
        &explicit_token,
    ]);
    let pack = context_pack(&catalog, &targets, &[&authored]);
    targets.reverse();
    assert_eq!(context_pack(&catalog, &targets, &[&authored]), pack);
    let json = pack.to_json().unwrap();
    let text = pack.to_text();
    under_budget(&text, &json);
    let wire: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(wire["truncated"], true);
    assert_eq!(wire["unresolved_targets"], 1);
    assert_eq!(
        wire["tokens"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|token| **token == "palette.token.family_399")
            .count(),
        1
    );
    assert!(!wire["targets"].as_array().unwrap().is_empty());
    assert!(!text.contains(&oversized) && !json.contains(&oversized));
    assert!(text.contains("@fret(1)") && text.contains("emit write_intent"));
    assert!(
        estimate_tokens(&json) > 1_000,
        "gate didn't exercise saturation"
    );
}

#[test]
fn unique_names_do_not_depend_on_catalog_precedence() {
    let standard = standard_descriptor_catalog();
    let extension =
        load_descriptor_catalog_json(include_str!("../fixtures/scrubber.json")).unwrap();
    let duplicate = load_descriptor_catalog_json(
        &include_str!("../fixtures/scrubber.json").replace("\"timeline\"", "\"alt\""),
    )
    .unwrap();
    let catalog = merge_descriptor_catalogs([&standard, &extension, &duplicate]).unwrap();
    let pack = context_pack(&catalog, &["Scrubber", "alt::Scrubber", "typo"], &[]);
    let json = pack.to_json().unwrap();
    let wire: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(wire["unresolved_targets"], 2);
    assert_eq!(wire["targets"][0]["id"], "alt::Scrubber");
    assert_eq!(wire["targets"].as_array().unwrap().len(), 1);
    let defaults = context_pack(&catalog, &[], &[]);
    let text = defaults.to_text();
    for tag in ["row", "col", "grid", "spacer", "text"] {
        assert!(
            text.contains(&format!("fret-data::{tag} [descriptor")),
            "{text}"
        );
    }
    assert!(text.contains("row, col, flow, grid, stack or frame"));
    under_budget(&text, &defaults.to_json().unwrap());
}
