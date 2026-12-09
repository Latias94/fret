mod support;

use fret_syntax::ast::{
    self, AstNode, BindingMode, Choreo, Component, ForNode, Module, ParamMode, PartSpec,
};
use fret_syntax::{BuiltinDirective, SyntaxKind, parse};
use support::assert_lossless;

const SPEC: &str = include_str!("../../../docs/fret-language-spec.md");

fn exemplars() -> Vec<&'static str> {
    let section = SPEC
        .split_once("## 6. Three Complete")
        .unwrap()
        .1
        .split_once("\n## 7.")
        .unwrap()
        .0;
    let mut starts = None;
    let mut sources = Vec::new();
    let mut offset = 0;
    for line in section.split_inclusive('\n') {
        match line.trim_end_matches(['\r', '\n']) {
            "```fret" => starts = Some(offset + line.len()),
            "```" if let Some(start) = starts.take() => sources.push(&section[start..offset]),
            _ => {}
        }
        offset += line.len();
    }
    sources
}

fn example(index: usize) -> Module {
    let sources = exemplars();
    assert_eq!(sources.len(), 3);
    let source = sources[index];
    let parsed = parse(source);
    assert_eq!(parsed.revision(), Some("1"));
    assert_lossless(&parsed, source);
    assert!(
        parsed.is_ok(),
        "exemplar {}: {:#?}",
        index + 1,
        parsed.diagnostics()
    );
    assert!(!parsed.root().descendants().any(|node| matches!(
        node.kind(),
        SyntaxKind::TokenTree
            | SyntaxKind::TokenTreeGroup
            | SyntaxKind::FormatTree
            | SyntaxKind::ErrorNode
    )));
    Module::cast(parsed.root()).unwrap()
}

fn component(module: &Module, name: &str) -> Component {
    module
        .components()
        .find(|item| item.name().unwrap().syntax().text() == name)
        .unwrap()
}

#[test]
fn studio_workbench_typed_tree() {
    let module = example(0);
    let import = module.imports().next().unwrap();
    assert_eq!(import.selection().unwrap().items().count(), 4);
    let reexport = module.reexports().next().unwrap();
    assert_eq!(reexport.source().unwrap().text(), "\"./controls/mod.fret\"");
    assert!(!reexport.visibility().unwrap().is_package());
    let tokens = module.tokens().next().unwrap();
    assert_eq!(tokens.name().unwrap().syntax().text(), "StudioTokens");
    assert_eq!(tokens.alias().unwrap().syntax().text(), "st");
    let spacing = tokens
        .groups()
        .find(|group| group.key().unwrap().syntax().text() == "space")
        .unwrap();
    assert_eq!(
        spacing
            .fields()
            .next()
            .unwrap()
            .key()
            .unwrap()
            .spelling()
            .unwrap()
            .text(),
        "\"2xs\""
    );
    assert_eq!(
        module
            .themes()
            .next()
            .unwrap()
            .schema()
            .unwrap()
            .syntax()
            .text(),
        "StudioTokens"
    );
    assert_eq!(module.skins().count(), 3);

    let row = component(&module, "PropertyRow");
    assert_eq!(
        row.parameters()
            .unwrap()
            .parameters()
            .nth(1)
            .unwrap()
            .mode(),
        ParamMode::RequiredInout
    );
    let studio = component(&module, "StudioWorkbench");
    assert_eq!(
        studio
            .items()
            .filter(|item| item.syntax().kind() == SyntaxKind::State)
            .count(),
        3
    );
    let workspace = studio
        .items()
        .find_map(|item| ast::Node::cast(item.syntax().clone()))
        .unwrap();
    assert_eq!(
        workspace.reference().unwrap().name().unwrap().text(),
        "workspace"
    );
    assert_eq!(
        workspace.directives().next().unwrap().builtin(),
        Some(BuiltinDirective::Theme)
    );
    let forest = workspace
        .syntax()
        .descendants()
        .find_map(ForNode::cast)
        .unwrap();
    let virtual_ = forest.source().unwrap().virtualization().unwrap();
    assert_eq!(virtual_.builtin(), Some(BuiltinDirective::Virtual));
    let payload = virtual_.payload().unwrap();
    assert_eq!(
        payload.virtual_adapter().unwrap().syntax().text(),
        "scene_tree"
    );
    assert_eq!(payload.virtual_options().count(), 3);
    let inspector = workspace
        .syntax()
        .descendants()
        .filter_map(ast::Binding::cast)
        .find(|binding| binding.policy().is_some())
        .unwrap();
    assert_eq!(inspector.mode(), Some(BindingMode::Write));
    assert_eq!(
        inspector.writable().unwrap().syntax().text(),
        "inspector.material_name"
    );
    assert_eq!(
        inspector
            .policy()
            .unwrap()
            .choices()
            .map(|key| key.syntax().text().to_owned())
            .collect::<Vec<_>>(),
        ["blur", "enter"]
    );
    let branch = workspace
        .syntax()
        .descendants()
        .find_map(ast::IfNode::cast)
        .unwrap();
    let condition = branch.condition().unwrap().let_condition().unwrap();
    assert_eq!(condition.pattern().unwrap().syntax().text(), "target");
    assert!(branch.else_branch().unwrap().body().is_some());
}

#[test]
fn inventory_transfer_mod_and_secret_type() {
    let module = example(1);
    let inventory = component(&module, "InventoryTransfer");
    assert_eq!(
        inventory
            .wraps()
            .unwrap()
            .controller()
            .unwrap()
            .syntax()
            .text(),
        "headless::SlotTransfer"
    );
    let forwarded = inventory.parameters().unwrap().parameters().last().unwrap();
    assert_eq!(forwarded.mode(), ParamMode::RootProps);
    assert_eq!(
        forwarded
            .root_capabilities()
            .unwrap()
            .capabilities()
            .count(),
        3
    );
    let parts: Vec<_> = inventory
        .syntax()
        .descendants()
        .filter_map(PartSpec::cast)
        .collect();
    assert!(parts.iter().all(PartSpec::is_exported));
    assert_eq!(
        parts
            .iter()
            .map(|part| part.name().unwrap().syntax().text().to_owned())
            .collect::<Vec<_>>(),
        ["root", "slot", "badge", "hotkey"]
    );
    let badge = &parts[2];
    assert_eq!(badge.capabilities().unwrap().capabilities().count(), 2);

    let script = module.mod_overrides().next().unwrap();
    assert_eq!(
        script.component().unwrap().syntax().text(),
        "InventoryTransfer"
    );
    assert_eq!(script.body().unwrap().parts().count(), 2);
    let lobby = component(&module, "StreamerLobbyBadge");
    let lobby_type = lobby
        .parameters()
        .unwrap()
        .parameters()
        .next()
        .unwrap()
        .type_expr()
        .unwrap();
    assert_eq!(lobby_type.name().unwrap().syntax().text(), "Secret");
    assert_eq!(
        lobby_type
            .arguments()
            .unwrap()
            .types()
            .next()
            .unwrap()
            .syntax()
            .text(),
        "String"
    );
}

#[test]
fn phantom_hud_choreography_and_portal() {
    let module = example(2);
    let motion = component(&module, "PhantomHud");
    let choreo = motion
        .syntax()
        .descendants()
        .find_map(Choreo::cast)
        .unwrap();
    assert_eq!(choreo.condition().unwrap().syntax().text(), "phase");
    assert_eq!(choreo.edges().count(), 2);
    let first = choreo.edges().next().unwrap();
    assert_eq!(first.from().unwrap().states().count(), 2);
    assert_eq!(
        first
            .handoffs()
            .next()
            .unwrap()
            .value()
            .unwrap()
            .member()
            .unwrap()
            .text(),
        "overlap"
    );
    let target = first.targets().next().unwrap();
    assert_eq!(target.reference().unwrap().name().unwrap().text(), "cutin");
    let track = target.tracks().next().unwrap();
    assert_eq!(track.frames().unwrap().syntax().text(), "plate_in");
    assert_eq!(track.fields().count(), 3);
    assert_eq!(
        track.offset().unwrap().value().unwrap().syntax().text(),
        "40ms"
    );
    let directives: Vec<_> = motion
        .syntax()
        .descendants()
        .filter_map(ast::DirectiveAttachment::cast)
        .filter_map(|directive| directive.builtin())
        .collect();
    assert_eq!(
        directives,
        [
            BuiltinDirective::InputSeat,
            BuiltinDirective::PortalHost,
            BuiltinDirective::Portal
        ]
    );
}
