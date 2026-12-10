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
use fret_data::{
    ActionWireEnvelope, BlueprintNode, DataStore, PropExpr, UiValue,
    asset::{
        AssetBytes, AssetUri, CompositeAssetProvider, LoadOutcome, MemoryAssetProvider,
        load_blueprint,
    },
    patch::CompiledModule,
};
use fret_ui_assets::BuiltinAssetProvider;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tempfile::TempDir;

const CORPUS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/ai-authoring-eval");
const SOURCE: &str = "candidate.fret";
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
    fn matches(&self, node: &BlueprintNode) -> bool {
        let name = node.arg(0).and_then(|arg| arg.as_str());
        let tag = if node.tag == "use" {
            name.unwrap_or_default()
        } else {
            node.tag.as_str()
        };
        tag.rsplit("::").next() == Some(self.tag.as_str())
            && self.name.as_deref().is_none_or(|expected| name == Some(expected))
            && self.properties.iter().all(|(property, expected)| {
                node.prop(property).is_some_and(|entry| match expected {
                    Value::Null => true,
                    Value::String(expected) => {
                        entry.as_str() == Some(expected.as_str())
                            || matches!(&entry.value, PropExpr::Token(token) if token == expected.as_str())
                    }
                    Value::Bool(expected) => {
                        matches!(entry.value, PropExpr::Literal(UiValue::Bool(actual)) if actual == *expected)
                    }
                    Value::Number(expected) => matches!(
                        &entry.value,
                        PropExpr::Literal(actual)
                            if expected.as_i64().is_some_and(|number| actual.as_i64() == Some(number))
                    ),
                    _ => false,
                })
            })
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
}

#[test]
#[ignore = "set FRET_EVAL_CANDIDATES_DIR to the saved first-attempt submissions"]
fn score_first_attempts() {
    let corpus = read_corpus();
    let scratch = scratch_directory();
    let candidates = PathBuf::from(
        env::var_os("FRET_EVAL_CANDIDATES_DIR").expect("set FRET_EVAL_CANDIDATES_DIR"),
    );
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
            let failure = evaluate(task, &source, scratch.path()).err();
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
    assert!(corpus.version > 0);
    assert!(corpus.tasks.len() >= 12);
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
    fs::create_dir(&work)?;
    fs::write(work.join(SOURCE), &source)?;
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
}

fn verify_contract(
    task: &Task,
    expected: &Contract,
    work: &Path,
    source: Vec<u8>,
) -> EvalResult<()> {
    let schema: CheckSchema = serde_json::from_slice(&fs::read(work.join(SCHEMA))?)?;
    expect_equal("check externs", &schema.externs, &expected.externs)?;
    let action_ids: BTreeSet<_> = schema.actions.iter().map(|action| &action.name).collect();
    expect_equal(
        "check action IDs",
        &action_ids,
        &expected.actions.keys().collect(),
    )?;

    let mut local = MemoryAssetProvider::default();
    local.insert(SOURCE, AssetBytes::Shared(source.into()))?;
    let mut assets = CompositeAssetProvider::new(local, BuiltinAssetProvider::new())?;
    let LoadOutcome::Ready(blueprint) = load_blueprint(&mut assets, &AssetUri::new(SOURCE)?)?
    else {
        return Err("the offline source provider has pending assets".into());
    };
    let options = fret_bindgen::Options {
        entry: Some(task.entry.clone()),
        custom_tags: fret_tooling::standard_tags(),
        ..Default::default()
    };
    let bindings = fret_bindgen::generate(&blueprint, &options)?;
    if bindings.code.is_empty() || !bindings.manifest.templates.contains_key(&task.entry) {
        return Err(format!("bindgen did not generate entry {}", task.entry).into());
    }
    let bindgen_actions: BTreeMap<_, _> = bindings
        .manifest
        .actions
        .iter()
        .map(|(name, payload)| (name.clone(), payload_shape(payload)))
        .collect();
    expect_equal(
        "bindgen action payloads",
        &bindgen_actions,
        &expected.actions,
    )?;

    let program = blueprint.compile(&options.custom_tags)?;
    let manifest = program.manifest(&task.entry)?;
    let declared_externs: BTreeSet<_> = schema
        .externs
        .iter()
        .map(|path| path.name.as_str())
        .collect();
    let actual_writes: BTreeSet<_> = manifest
        .write_paths
        .iter()
        .filter(|path| !path.instance_local && declared_externs.contains(path.name.as_str()))
        .map(|path| path.name.as_str())
        .collect();
    let expected_writes = expected
        .externs
        .iter()
        .filter(|path| path.writable)
        .map(|path| path.name.as_str())
        .collect();
    expect_equal("linked extern writers", &actual_writes, &expected_writes)?;

    let mut pending: Vec<_> = program
        .documents()
        .declarations
        .iter()
        .filter(|node| {
            node.span.file_id == 0
                && (node.tag == "theme"
                    || manifest
                        .templates
                        .iter()
                        .any(|entry| entry.span == node.span))
        })
        .collect();
    let mut nodes = Vec::new();
    while let Some(node) = pending.pop() {
        nodes.push(node);
        pending.extend(node.children.iter());
    }
    for shape in &expected.nodes {
        if !nodes.iter().any(|node| shape.matches(node)) {
            return Err(
                format!("missing authored node in the entry or its themes: {shape:?}").into(),
            );
        }
    }

    match &expected.probe {
        Some(Probe::Localization { catalogs }) => {
            let mut args = vec!["l10n", SOURCE];
            for catalog in catalogs {
                fs::copy(task_dir(task).join(catalog), work.join(catalog))?;
                args.push(catalog);
            }
            require_success("l10n", &fret(work, &args)?)
        }
        Some(Probe::MountRejection { diagnostic }) => mount_rejection(task, work, diagnostic),
        Some(Probe::ThemeContrast) => theme_contrast(work),
        Some(Probe::WireActions { envelopes }) => wire_actions(&program, &task.entry, envelopes),
        None => Ok(()),
    }
}

fn payload_shape(payload: &BindingPayload) -> Value {
    match payload {
        BindingPayload::Unit => json!("absent"),
        BindingPayload::Tuple { source_type, .. } => json!({ "value": source_type }),
        BindingPayload::NamedFields(fields) => {
            let fields: BTreeMap<_, _> = fields
                .iter()
                .map(|field| (&field.name, &field.source_type))
                .collect();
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
        UiValue::Object(
            BTreeMap::from([
                ("$u64".into(), UiValue::U64(7)),
                ("latest".into(), UiValue::U64(u64::MAX)),
                ("pending".into(), UiValue::Null),
            ])
            .into(),
        ),
    ) {
        return Err("could not seed the marker index".into());
    }
    let mounted = program.mount(&mut tree, &mut store, entry, Default::default())?;
    for (key, expected) in envelopes {
        let button = tree
            .find_by_key(mounted.root(), key)
            .ok_or_else(|| format!("missing button {key:?}"))?;
        if !tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic) {
            return Err(format!("{key:?} has no click route").into());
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
        )?;
        let wire = envelope.to_json_with_schema(program)?;
        let actual: Value = serde_json::from_str(&wire)?;
        expect_equal(&format!("wire envelope from {key:?}"), &actual, expected)?;
        let decoded = ActionWireEnvelope::from_json_with_schema(&wire, program)?;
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
