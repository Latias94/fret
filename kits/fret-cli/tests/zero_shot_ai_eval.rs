use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    error::Error,
    fmt::Debug,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::Arc,
};

use fret_bindgen::BindingPayload;
use fret_core::{ChangeSource, EventKind, UiAction, UiTree};
use fret_data::{ActionWireEnvelope, DataStore, UiValue, patch::CompiledModule};
use fret_tooling::{
    catalog::ProjectCatalog,
    project::{ProjectFiles, compile_project},
    syntax::{
        SyntaxNode,
        ast::{self, AstNode},
        decode_string_literal, parse,
    },
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tempfile::TempDir;

const CORPUS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/ai-authoring-eval");
const SOURCE: &str = "src/reference.fret";
const SCHEMA: &str = "schema.json";

type EvalResult<T> = Result<T, Box<dyn Error>>;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Corpus {
    version: u32,
    tasks: Vec<Task>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Task {
    id: String,
    entry: String,
    expected: Expected,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
enum Expected {
    Checked(Contract),
    Rejected { diagnostic: Diagnostic },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Contract {
    externs: Vec<Extern>,
    actions: BTreeMap<String, Value>,
    #[serde(default)]
    nodes: Vec<NodeShape>,
    probe: Option<Probe>,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct Extern {
    name: String,
    kind: String,
    writable: bool,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct Diagnostic {
    code: String,
    severity: String,
    uri: String,
    message: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NodeShape {
    tag: String,
    name: Option<String>,
    #[serde(default)]
    properties: BTreeMap<String, Value>,
}

impl NodeShape {
    fn matches(&self, tag: &str, name: Option<&str>, properties: BTreeMap<String, String>) -> bool {
        tag.rsplit("::").next() == Some(self.tag.as_str())
            && self
                .name
                .as_deref()
                .is_none_or(|expected| name == Some(expected))
            && self.properties.iter().all(|(key, expected)| {
                properties.get(key).is_some_and(|value| match expected {
                    Value::Null => true,
                    Value::String(expected) => {
                        value == expected || decode_string_literal(value).as_ref() == Some(expected)
                    }
                    _ => {
                        serde_json::from_str::<Value>(value).is_ok_and(|actual| &actual == expected)
                    }
                })
            })
    }

    fn matches_syntax(&self, syntax: SyntaxNode) -> bool {
        let mut properties = BTreeMap::new();
        if let Some(node) = ast::Node::cast(syntax.clone()) {
            for part in node.parts().filter_map(|part| part.name()) {
                properties.insert("part".into(), authored(&part));
            }
            for directive in node.directives() {
                directive_properties(&mut properties, directive);
            }
            for actual in node.actuals().iter().flat_map(ast::Actuals::arguments) {
                let expression = actual
                    .expression()
                    .or_else(|| actual.binding()?.expression());
                if let Some(key) = actual.key() {
                    let mut key = authored(&key);
                    if let Some(mode) = actual.binding().and_then(|binding| binding.mode()) {
                        match mode {
                            ast::BindingMode::Read => {}
                            ast::BindingMode::Write => key.push_str(" <=>"),
                            ast::BindingMode::Forward => key.push_str(" <=>?"),
                        }
                    }
                    if let Some(ast::Expr::Record(record)) = &expression {
                        for item in record.items() {
                            if let ast::RecordEntry::Field(field) = item
                                && let (Some(member), Some(value)) = (field.key(), field.value())
                            {
                                properties.insert(
                                    format!("{key}.{}", authored(&member)),
                                    authored(&value),
                                );
                            }
                        }
                    }
                    let value = expression.map_or_else(String::new, |expr| authored(&expr));
                    properties.insert(key, value);
                } else if let Some(ast::Expr::Call(call)) = expression
                    && call.name().is_some_and(|name| authored(&name) == "t")
                    && let Some(key) = call.arguments().next().and_then(|arg| arg.value())
                {
                    properties.insert("t".into(), authored(&key));
                }
            }
            return node
                .name()
                .is_some_and(|name| self.matches(&authored(&name), None, properties));
        }
        if let Some(component) = ast::Component::cast(syntax.clone()) {
            if let Some(controller) = component.wraps().and_then(|wrap| wrap.controller()) {
                properties.insert("wraps".into(), authored(&controller));
            }
            for param in component
                .parameters()
                .iter()
                .flat_map(ast::CompParams::parameters)
            {
                if param.mode() == ast::ParamMode::RequiredInout
                    && let (Some(name), Some(ty)) = (param.name(), param.type_expr())
                {
                    properties.insert(format!("inout! {}", authored(&name)), authored(&ty));
                }
            }
            return self.matches(
                "component",
                component.name().map(|name| authored(&name)).as_deref(),
                properties,
            );
        }
        if let Some(theme) = ast::Theme::cast(syntax.clone()) {
            if let Some(schema) = theme.schema() {
                properties.insert("for".into(), authored(&schema));
            }
            return self.matches(
                "theme",
                theme.name().map(|name| authored(&name)).as_deref(),
                properties,
            );
        }
        if let Some(part) = ast::PartSpec::cast(syntax.clone()) {
            return self.matches(
                "part",
                part.name().map(|name| authored(&name)).as_deref(),
                properties,
            );
        }
        if let Some(each) = ast::ForNode::cast(syntax) {
            for directive in each.directives() {
                directive_properties(&mut properties, directive);
            }
            if let Some(source) = each.source() {
                if let Some(key) = source.key_expression() {
                    properties.insert("key".into(), authored(&key));
                }
                if let Some(virtualization) = source
                    .virtualization()
                    .and_then(|directive| directive.payload())
                {
                    if let Some(adapter) = virtualization.virtual_adapter() {
                        properties.insert("@virtual".into(), authored(&adapter));
                    }
                    for option in virtualization.virtual_options() {
                        if let (Some(key), Some(value)) = (option.key(), option.value()) {
                            properties.insert(authored(&key), authored(&value));
                        }
                    }
                }
            }
            return self.matches("for", None, properties);
        }
        false
    }
}

fn authored(node: &impl AstNode) -> String {
    node.syntax().text().trim().to_owned()
}

fn directive_properties(
    properties: &mut BTreeMap<String, String>,
    directive: ast::DirectiveAttachment,
) {
    let Some(key) = directive.key() else { return };
    let key = format!("@{}", authored(&key));
    let arguments = directive
        .payload()
        .into_iter()
        .flat_map(|payload| payload.arguments().collect::<Vec<_>>());
    properties.insert(key.clone(), String::new());
    for argument in arguments {
        if let Some(value) = argument.value() {
            let field = argument.key().map_or_else(
                || key.clone(),
                |field| format!("{key}.{}", authored(&field)),
            );
            properties.insert(field, authored(&value));
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Probe {
    Localization { catalogs: Vec<String> },
    MountRejection { diagnostic: Diagnostic },
    ThemeContrast,
    WireActions { envelopes: BTreeMap<String, Value> },
}

#[test]
fn reference_candidates_match_the_corpus() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let corpus = read_corpus();
    let scratch = scratch_directory();
    let next = AtomicUsize::new(0);
    let workers = std::thread::available_parallelism()
        .map_or(4, |count| count.get().min(8))
        .min(corpus.tasks.len().max(1));
    let mut failures: Vec<(usize, String)> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                let tasks = &corpus.tasks;
                let scratch_path = scratch.path();
                let next = &next;
                scope.spawn(move || {
                    let mut local = Vec::new();
                    while let Some((idx, task)) = {
                        let idx = next.fetch_add(1, Ordering::Relaxed);
                        tasks.get(idx).map(|task| (idx, task))
                    } {
                        if let Err(error) =
                            evaluate(task, &task_dir(task).join("reference.fret"), scratch_path)
                        {
                            local.push((idx, format!("{}: {error}", task.id)));
                        }
                    }
                    local
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|handle| handle.join().unwrap())
            .collect()
    });
    failures.sort_by_key(|(idx, _)| *idx);
    let failures: Vec<_> = failures.into_iter().map(|(_, msg)| msg).collect();
    assert!(failures.is_empty(), "\n{}", failures.join("\n\n"));
    if let Some(candidates) = env::var_os("FRET_EVAL_CANDIDATES_DIR") {
        score_first_attempts(&corpus, scratch.path(), Path::new(&candidates));
    }
}

fn score_first_attempts(corpus: &Corpus, scratch: &Path, candidates: &Path) {
    assert!(
        candidates.is_dir(),
        "{} is not a directory",
        candidates.display()
    );
    let mut passed = 0;
    let results: Vec<_> = corpus
        .tasks
        .iter()
        .map(|task| {
            let source = candidates.join(format!("{}.fret", task.id));
            let failure = evaluate(task, &source, scratch).err();
            passed += usize::from(failure.is_none());
            json!({
                "id": task.id,
                "passed": failure.is_none(),
                "failure": failure.map(|error| error.to_string()),
            })
        })
        .collect();
    println!(
        "FRET_EVAL_SCORE {}",
        json!({
            "corpus_version": corpus.version,
            "passed": passed,
            "total": results.len(),
            "pass_rate": passed as f64 / results.len() as f64,
            "tasks": results,
        })
    );
}

fn read_corpus() -> Corpus {
    let corpus: Corpus =
        serde_json::from_str(include_str!("../../../docs/ai-authoring-eval/cases.json")).unwrap();
    assert_eq!(corpus.version, 2);
    assert_eq!(corpus.tasks.len(), 15);
    let mut ids = BTreeSet::new();
    for task in &corpus.tasks {
        assert!(
            !task.id.is_empty()
                && task.id.bytes().all(|byte| {
                    byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
                })
                && ids.insert(&task.id),
            "invalid or duplicate task ID {:?}",
            task.id
        );
        let prompt = task_dir(task).join("prompt.md");
        assert!(
            !fs::read_to_string(&prompt).unwrap().trim().is_empty(),
            "{prompt:?}"
        );
    }
    corpus
}

fn task_dir(task: &Task) -> PathBuf {
    Path::new(CORPUS_DIR).join("tasks").join(&task.id)
}

fn scratch_directory() -> TempDir {
    let parent =
        env::var_os("FRET_EVAL_TMP_DIR").unwrap_or_else(|| env!("CARGO_TARGET_TMPDIR").into());
    tempfile::Builder::new()
        .prefix("fret-zero-shot-")
        .tempdir_in(parent)
        .expect("create a temporary evaluation directory")
}

fn evaluate(task: &Task, submission: &Path, scratch: &Path) -> EvalResult<()> {
    let source = fs::read(submission)
        .map_err(|error| format!("could not read {}: {error}", submission.display()))?;
    let work = scratch.join(&task.id);
    fs::create_dir_all(work.join("src"))?;
    fs::write(work.join(SOURCE), &source)?;
    let mut manifest = format!(
        "[package]\nname = \"evaluation\"\nversion = \"1.0.0\"\nrole = \"app\"\nentry = \"{SOURCE}\"\n"
    );
    if let Expected::Checked(Contract {
        probe: Some(Probe::Localization { catalogs }),
        ..
    }) = &task.expected
    {
        let canonical = catalogs
            .first()
            .ok_or("expected a canonical localization catalog")?;
        for catalog in catalogs {
            fs::copy(task_dir(task).join(catalog), work.join(catalog))?;
        }
        manifest.push_str(&format!("\n[i18n]\ncanonical = {canonical:?}\n"));
    }
    fs::write(work.join("fret.toml"), manifest)?;
    let checked = fret(
        &work,
        &[
            "check",
            SOURCE,
            "--entry",
            &task.entry,
            "--format=json",
            "--deny-warnings",
            "--schema-json",
            SCHEMA,
        ],
    )?;
    let diagnostics: Vec<Diagnostic> = cli_json("check", &checked)?;
    match &task.expected {
        Expected::Checked(contract) => {
            expect_equal("check diagnostics", diagnostics.as_slice(), &[])?;
            require_success("check", &checked)?;
            verify_contract(task, contract, &work, source)
        }
        Expected::Rejected { diagnostic } => {
            expect_equal("check exit code", &checked.status.code(), &Some(1))?;
            expect_equal(
                "check diagnostics",
                diagnostics.as_slice(),
                std::slice::from_ref(diagnostic),
            )?;
            let bindings = fret(&work, &["bindgen", SOURCE, "--entry", &task.entry])?;
            expect_equal("bindgen exit code", &bindings.status.code(), &Some(1))?;
            if !bindings.stdout.is_empty()
                || !String::from_utf8_lossy(&bindings.stderr).contains(&diagnostic.message)
            {
                return Err(
                    format!("bindgen must reject the same payload mismatch: {bindings:?}").into(),
                );
            }
            Ok(())
        }
    }
}

#[derive(Debug, Deserialize)]
struct CheckSchema {
    externs: Vec<Extern>,
    actions: Vec<ActionName>,
}

#[derive(Debug, Deserialize)]
struct ActionName {
    name: String,
    payload: Value,
}

fn verify_contract(
    task: &Task,
    expected: &Contract,
    work: &Path,
    source: Vec<u8>,
) -> EvalResult<()> {
    let schema: CheckSchema = serde_json::from_slice(&fs::read(work.join(SCHEMA))?)?;
    expect_equal("check externs", &schema.externs, &expected.externs)?;
    let actions: BTreeMap<_, _> = schema
        .actions
        .iter()
        .map(|action| {
            let payload = if let Some(ty) = action.payload.get("type") {
                json!({"value": ty})
            } else if let Some(fields) = action.payload["fields"]
                .as_array()
                .filter(|fields| !fields.is_empty())
            {
                let fields: BTreeMap<_, _> = fields
                    .iter()
                    .map(|field| (field["name"].as_str().unwrap(), &field["type"]))
                    .collect();
                json!({"fields": fields})
            } else {
                json!("absent")
            };
            (action.name.clone(), payload)
        })
        .collect();
    expect_equal("check action payloads", &actions, &expected.actions)?;

    let work = work.canonicalize()?;
    let assets = ProjectFiles::new(
        |path: &Path| fs::read(path).ok(),
        |path: &Path| {
            Some(
                fs::read_dir(path)
                    .ok()?
                    .filter_map(|file| file.ok()?.file_name().into_string().ok())
                    .collect(),
            )
        },
        |path: &Path| path.canonicalize().is_ok_and(|canonical| canonical != path),
    );
    let compilation = compile_project(&assets, &work, |path| path.display().to_string())
        .ok_or("could not compile the evaluation package")?;
    let blueprint = compilation
        .blueprint()?
        .ok_or("expected a verified App bundle")?;
    let options = fret_bindgen::Options {
        entry: Some(task.entry.clone()),
        custom_tags: ProjectCatalog::default().tags().to_vec(),
        ..Default::default()
    };
    let bindings = fret_bindgen::generate(&blueprint, &options)?;
    let entry_value = format!(": &str = {:?};", task.entry);
    let generated_entry = bindings
        .code
        .split_once("impl Entries {")
        .and_then(|(_, body)| body.split_once('}'))
        .is_some_and(|(body, _)| body.lines().any(|line| line.ends_with(&entry_value)));
    if !generated_entry {
        return Err(format!("bindgen did not generate entry {}", task.entry).into());
    }
    let bindgen_actions: BTreeMap<_, _> = bindings
        .manifest
        .actions
        .iter()
        .map(|(name, payload)| (name.clone(), payload_shape(payload)))
        .collect();
    let expected_shapes = expected
        .actions
        .iter()
        .map(|(id, payload)| {
            let shape = if let Some(fields) = payload["fields"].as_object() {
                json!({"fields": fields.keys().collect::<BTreeSet<_>>()})
            } else if payload.get("value").is_some() {
                json!("value")
            } else {
                json!("absent")
            };
            (id.clone(), shape)
        })
        .collect();
    expect_equal(
        "bindgen action payload shapes",
        &bindgen_actions,
        &expected_shapes,
    )?;

    let program = blueprint.compile(&options.custom_tags)?;
    let public_externs = program.public_bundle_externs()?;
    let actual_writes: BTreeSet<_> = public_externs
        .iter()
        .filter(|(_, readonly, _)| !readonly)
        .map(|(name, _, _)| *name)
        .collect();
    let expected_writes = expected
        .externs
        .iter()
        .filter(|path| path.writable)
        .map(|path| path.name.as_str())
        .collect();
    expect_equal("linked extern writers", &actual_writes, &expected_writes)?;

    let parsed = parse(std::str::from_utf8(&source)?);
    let root = parsed.root();
    let components: BTreeMap<_, _> = root
        .children()
        .filter_map(ast::Component::cast)
        .filter_map(|component| Some((authored(&component.name()?), component)))
        .collect();
    let mut pending = vec![task.entry.clone()];
    let mut visited = BTreeSet::new();
    let mut nodes: Vec<_> = root
        .children()
        .filter(|node| node.kind() == fret_tooling::syntax::SyntaxKind::Theme)
        .collect();
    while let Some(name) = pending.pop() {
        if let Some(component) = components.get(&name).filter(|_| visited.insert(name)) {
            for node in component.syntax().descendants() {
                if let Some(call) = ast::Node::cast(node.clone()).and_then(|node| node.name()) {
                    pending.push(authored(&call));
                }
                nodes.push(node);
            }
        }
    }
    for shape in &expected.nodes {
        if !nodes.iter().cloned().any(|node| shape.matches_syntax(node)) {
            return Err(
                format!("missing authored node in the entry or its themes: {shape:?}").into(),
            );
        }
    }

    match &expected.probe {
        Some(Probe::Localization { catalogs }) => {
            let mut args = vec!["l10n", SOURCE];
            args.extend(catalogs.iter().map(String::as_str));
            require_success("l10n", &fret(&work, &args)?)
        }
        Some(Probe::MountRejection { diagnostic }) => mount_rejection(task, &work, diagnostic),
        Some(Probe::ThemeContrast) => theme_contrast(&work),
        Some(Probe::WireActions { envelopes }) => wire_actions(&program, &task.entry, envelopes),
        None => Ok(()),
    }
}

fn payload_shape(payload: &BindingPayload) -> Value {
    match payload {
        BindingPayload::Unit => json!("absent"),
        BindingPayload::Tuple { .. } => json!("value"),
        BindingPayload::NamedFields(fields) => {
            let fields: BTreeSet<_> = fields.iter().map(|field| &field.name).collect();
            json!({ "fields": fields })
        }
    }
}

#[derive(Debug, Deserialize)]
struct PreviewReport {
    phases: PreviewPhases,
    diagnostics: Vec<Diagnostic>,
}

#[derive(Debug, Deserialize)]
struct PreviewPhases {
    #[serde(rename = "static")]
    static_check: String,
    mount: String,
}

fn mount_rejection(task: &Task, work: &Path, diagnostic: &Diagnostic) -> EvalResult<()> {
    let preview = fret(
        work,
        &[
            "preview",
            SOURCE,
            "--entry",
            &task.entry,
            "--check",
            "--backend",
            "cpu",
            "--format=json",
        ],
    )?;
    expect_equal("preview exit code", &preview.status.code(), &Some(1))?;
    let report: PreviewReport = cli_json("preview", &preview)?;
    expect_equal(
        "preview static phase",
        report.phases.static_check.as_str(),
        "passed",
    )?;
    expect_equal(
        "preview mount phase",
        report.phases.mount.as_str(),
        "failed",
    )?;
    expect_equal(
        "preview privacy diagnostics",
        report.diagnostics.as_slice(),
        std::slice::from_ref(diagnostic),
    )
}

fn theme_contrast(work: &Path) -> EvalResult<()> {
    let checked = fret(work, &["tokens", "check", SOURCE, "--json"])?;
    let report: Value = cli_json("tokens check", &checked)?;
    if !checked.status.success() {
        return Err(format!("tokens check failed: {report}").into());
    }
    let pairs = report["pairs"]
        .as_array()
        .ok_or("tokens check omitted its contrast pairs")?;
    let palettes: BTreeSet<_> = pairs
        .iter()
        .filter(|pair| {
            pair["foreground"] == "text.primary"
                && pair["background"] == "surface.base"
                && pair["status"] == "passed"
        })
        .filter_map(|pair| pair["theme"].as_str())
        .collect();
    if ["dark", "light", "high-contrast"]
        .iter()
        .all(|mode| palettes.contains(mode))
    {
        Ok(())
    } else {
        Err(format!("dark, light and high-contrast token pairs must pass: {palettes:?}").into())
    }
}

fn wire_actions(
    program: &Arc<CompiledModule>,
    entry: &str,
    envelopes: &BTreeMap<String, Value>,
) -> EvalResult<()> {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let markers = store.path("replay.markers");
    if !store.set(
        markers,
        UiValue::List(
            [
                ("$u64", UiValue::U64(7)),
                ("latest", UiValue::U64(u64::MAX)),
                ("pending", UiValue::Null),
            ]
            .into_iter()
            .map(|(key, tick)| {
                UiValue::Object(
                    BTreeMap::from([("key".into(), key.into()), ("tick".into(), tick)]).into(),
                )
            })
            .collect::<Vec<_>>()
            .into(),
        ),
    ) {
        return Err("could not seed the marker index".into());
    }
    let mounted = program.mount(&mut tree, &mut store, entry, Default::default())?;
    for (key, expected) in envelopes {
        let button = mounted
            .named_node(key)
            .ok_or_else(|| format!("missing button {key:?}"))?;
        if !tree.trigger(
            button,
            &EventKind::named("press"),
            ChangeSource::Programmatic,
        ) {
            return Err(format!("{key:?} has no press route").into());
        }
        let actions: Vec<_> = store.publish_frame(&mut tree, [])?.into_actions().collect();
        let [
            UiAction::Trigger {
                action, payload, ..
            },
        ] = actions.as_slice()
        else {
            return Err(format!("{key:?} must publish exactly one action: {actions:?}").into());
        };
        let envelope = ActionWireEnvelope::from_action_with_schema(
            store.action_interner(),
            *action,
            payload.clone(),
            program,
        )
        .map_err(|error| {
            format!("{key:?}: published payload {payload:?} failed schema validation: {error}")
        })?;
        let wire = envelope
            .to_json_with_schema(program)
            .map_err(|error| format!("{key:?}: could not encode wire envelope: {error}"))?;
        let actual: Value = serde_json::from_str(&wire)?;
        expect_equal(&format!("wire envelope from {key:?}"), &actual, expected)?;
        let decoded = ActionWireEnvelope::from_json_with_schema(&wire, program)
            .map_err(|error| format!("{key:?}: could not decode wire envelope: {error}"))?;
        expect_equal(
            &format!("wire round trip from {key:?}"),
            &decoded,
            &envelope,
        )?;
    }
    Ok(())
}

fn fret(work: &Path, args: &[&str]) -> std::io::Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_fret"))
        .current_dir(work)
        .args(args)
        .args(["--root", ".", "--builtin"])
        .output()
}

fn cli_json<T: DeserializeOwned>(command: &str, output: &Output) -> EvalResult<T> {
    serde_json::from_slice(&output.stdout).map_err(|error| {
        format!("fret {command} returned invalid JSON ({error}): {output:?}").into()
    })
}

fn require_success(command: &str, output: &Output) -> EvalResult<()> {
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "fret {command} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into())
    }
}

fn expect_equal<T: PartialEq + Debug + ?Sized>(
    label: &str,
    actual: &T,
    expected: &T,
) -> EvalResult<()> {
    if actual == expected {
        Ok(())
    } else {
        Err(format!("{label}\nexpected {expected:?}\nactual   {actual:?}").into())
    }
}
