use std::{
    collections::{BTreeMap, VecDeque},
    ffi::OsString,
    io::{self, BufRead, Read, Write},
    path::{Path, PathBuf},
};

use fret_tooling::patch::PatchBatch;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::{
    CliResult,
    add::{self, AddOptions},
    ai, author, check,
    files::{PinnedDirectory, Sources},
    next, patch,
    preview::{self, PreviewOptions},
    set_once,
    transaction::workspace_path,
};

pub(super) const USAGE: &str = "Usage: fret mcp --workspace <dir> [--catalog <path>] [--allow-add]";
const MAX_LINE: u64 = 4 * 1024 * 1024;
const MAX_DRAFTS: usize = 32;
const MAX_AUDIT_EVENTS: usize = 64;

pub(super) fn run(mut args: impl Iterator<Item = OsString>) -> CliResult<bool> {
    let mut workspace = None;
    let mut catalog = None;
    let mut allow_add = false;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => {
                println!("{USAGE}");
                return Ok(true);
            }
            Some("--workspace") => set_once(
                &mut workspace,
                PathBuf::from(next(&mut args, &arg)?),
                "--workspace",
            )?,
            Some("--allow-add") => allow_add = true,
            Some("--catalog") => set_once(
                &mut catalog,
                PathBuf::from(next(&mut args, &arg)?),
                "--catalog",
            )?,
            _ => return Err(format!("unknown option {arg:?}").into()),
        }
    }
    let root = PinnedDirectory::new(&workspace.ok_or(USAGE)?)?;
    let catalog = catalog
        .as_deref()
        .map(|path| workspace_path(root.path(), path))
        .transpose()?;
    let mut session = Session {
        root,
        catalog,
        allow_add,
        drafts: BTreeMap::new(),
        revision: 0,
        audit: VecDeque::new(),
    };
    let mut reader = io::stdin().lock();
    let mut writer = io::stdout().lock();
    let mut line = Vec::new();
    loop {
        line.clear();
        if (&mut reader)
            .take(MAX_LINE + 1)
            .read_until(b'\n', &mut line)?
            == 0
        {
            break;
        }
        let response = if line.len() as u64 > MAX_LINE {
            if !line.ends_with(b"\n") {
                reader.skip_until(b'\n')?;
            }
            Some(rpc_error(Value::Null, -32700, "request exceeds 4 MiB"))
        } else {
            match serde_json::from_slice(&line) {
                Ok(message) => session.handle(message),
                Err(error) => Some(rpc_error(Value::Null, -32700, &error.to_string())),
            }
        };
        if let Some(response) = response {
            serde_json::to_writer(&mut writer, &response)?;
            writeln!(writer)?;
            writer.flush()?;
        }
    }
    Ok(true)
}

struct Session {
    root: PinnedDirectory,
    catalog: Option<PathBuf>,
    allow_add: bool,
    drafts: BTreeMap<PathBuf, Vec<Draft>>,
    revision: u64,
    audit: VecDeque<AuditEvent>,
}

struct Draft {
    baseline: String,
    sources: BTreeMap<String, fret_tooling::Source>,
    batch: Batch,
    writable: Vec<PathBuf>,
    preview: PreviewOptions,
}

#[derive(Clone, Debug, Serialize)]
struct Batch {
    operations: usize,
    batch_sha256: String,
}

#[derive(Debug, Serialize)]
struct AuditEvent {
    entry: PathBuf,
    revision: u64,
    operation: &'static str,
    depth: usize,
    #[serde(flatten)]
    batch: Batch,
}

impl Session {
    fn handle(&mut self, message: Value) -> Option<Value> {
        let id = message.get("id").cloned();
        let valid_id = id
            .as_ref()
            .is_none_or(|id| id.is_string() || id.is_i64() || id.is_u64());
        let method = message["method"].as_str();
        if !valid_id || message["jsonrpc"] != "2.0" || method.is_none() {
            return Some(rpc_error(
                id.filter(|_| valid_id).unwrap_or(Value::Null),
                -32600,
                "invalid JSON-RPC request",
            ));
        }
        let id = id?;
        let method = method?;
        if method != "tools/call"
            && let Err(error) = self.verify_workspace()
        {
            return Some(rpc_error(id, -32000, &error.to_string()));
        }
        let params = &message["params"];
        let result = match method {
            "initialize" => {
                let requested = params["protocolVersion"].as_str().unwrap_or_default();
                let protocol = match requested {
                    "2024-11-05" | "2025-03-26" | "2025-06-18" | "2025-11-25" => requested,
                    _ => "2025-11-25",
                };
                json!({ "protocolVersion": protocol, "capabilities": { "tools": {} },
                    "serverInfo": { "name": "fret", "version": env!("CARGO_PKG_VERSION") } })
            }
            "ping" => json!({}),
            "tools/list" => json!({ "tools": tools() }),
            "tools/call" => {
                let Some(name) = params["name"].as_str() else {
                    return Some(rpc_error(id, -32602, "expected tool name"));
                };
                match self.call(
                    name,
                    params
                        .get("arguments")
                        .cloned()
                        .unwrap_or_else(|| json!({})),
                ) {
                    Ok((success, result)) => tool_result(success, result),
                    Err(error) => tool_result(false, json!({"error": error.to_string()})),
                }
            }
            _ => return Some(rpc_error(id, -32601, "unknown method")),
        };
        Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
    }

    fn call(&mut self, name: &str, arguments: Value) -> CliResult<(bool, Value)> {
        self.verify_workspace()?;
        let sources = Sources {
            pinned_root: Some(self.root.clone()),
            builtin: true,
            catalog: self.catalog.clone(),
            ..Sources::default()
        };
        match name {
            "check" => {
                let args: CheckArgs = decode(arguments)?;
                let path = self.path(&args.path)?;
                let (mut files, path) = sources.resolve(&path)?;
                let (uris, project) = files.project_uris(&path)?;
                let mut provider = files.provider()?;
                let report = check::inspect(
                    &files,
                    &mut *provider,
                    &uris,
                    project,
                    args.template.as_deref(),
                    false,
                    None,
                )?;
                let success = report.successful(args.deny_warnings);
                Ok((
                    success,
                    json!({"success": success, "diagnostics": report.diagnostics}),
                ))
            }
            "docs" => {
                let args: DocsArgs = decode(arguments)?;
                let entry = args
                    .entry
                    .as_deref()
                    .map(|path| self.path(path))
                    .transpose()?;
                let text = author::docs(
                    &args.symbol,
                    entry.as_deref(),
                    args.template.as_deref(),
                    &sources,
                )?;
                Ok((true, json!({"text": text})))
            }
            "fret_context_pack" => {
                let args: ContextArgs = decode(arguments)?;
                let input = args
                    .source
                    .as_deref()
                    .map(|path| self.path(path))
                    .transpose()?;
                let pack = ai::context(&args.targets, input.as_deref(), &sources)?;
                Ok((true, serde_json::to_value(&pack)?))
            }
            "fret_apply_and_verify" => {
                let mut args: ai::VerifyArgs = decode(arguments)?;
                args.entry = self.path(&args.entry)?;
                let report = ai::verify(args, &sources, PreviewOptions::default().size);
                Ok((report.successful(), serde_json::to_value(report)?))
            }
            "fret_fixes" => {
                let args: FixArgs = decode(arguments)?;
                Ok((true, ai::fixes(&self.path(&args.entry)?, &sources)?))
            }
            "fret_stress" => {
                let args: PreviewArgs = decode(arguments)?;
                let path = self.path(&args.entry)?;
                let options = preview_options(args.options, args.template, args.data);
                let (success, fixtures) = ai::stress(&path, &sources, &options)?;
                Ok((
                    success,
                    json!({"schema_version": 1, "success": success, "fixtures": fixtures}),
                ))
            }
            "patch_sandbox" => self.patch(decode(arguments)?, &sources),
            "preview_check" => {
                let args: PreviewArgs = decode(arguments)?;
                let path = self.path(&args.entry)?;
                let mut options = preview_options(args.options, args.template, args.data);
                options.restricted = true;
                if let Some(draft) = self.drafts.get(&path).and_then(|drafts| drafts.last()) {
                    let preview = PreviewOptions {
                        entry: options.entry.or_else(|| draft.preview.entry.clone()),
                        data: options.data.or_else(|| draft.preview.data.clone()),
                        ..options
                    };
                    let result = patch::execute(patch::Options {
                        input: &path,
                        sources: &sources,
                        batch: None,
                        baseline: Some(&draft.baseline),
                        approval: None,
                        writable: &draft.writable,
                        commit: false,
                        draft: Some(&draft.sources),
                        preview,
                        preview_output: None,
                    })?;
                    return Ok((result.success, result.report["preview"].clone()));
                }
                let (files, path) = sources.resolve(&path)?;
                let uri = files.project_uri(&path)?;
                options.catalog = files.catalog().clone();
                let mut provider = files.provider()?;
                let result = if let Some(project) = files.compile_entry(&uri)? {
                    preview::preview_project(&mut *provider, &uri, &project, &options)?
                } else {
                    preview::preview_uri(&mut *provider, &uri, &options)?
                };
                Ok((
                    !result.report.has_failures(),
                    serde_json::to_value(result.report)?,
                ))
            }
            "add" => {
                if !self.allow_add {
                    return Err("add requires --allow-add".into());
                }
                let mut args: AddOptions = decode(arguments)?;
                args.dest = args
                    .dest
                    .as_deref()
                    .map(|path| self.path(path))
                    .transpose()?;
                args.catalog = self.catalog.clone();
                let result = add::install_scoped(&self.root, &args)?;
                Ok((true, serde_json::to_value(result)?))
            }
            _ => Err(format!("unknown MCP tool {name:?}").into()),
        }
    }

    fn verify_workspace(&self) -> CliResult<()> {
        self.root
            .verify()
            .map_err(|error| format!("workspace root changed: {error}").into())
    }

    fn path(&self, path: &Path) -> CliResult<PathBuf> {
        self.verify_workspace()?;
        workspace_path(self.root.path(), path)
    }

    fn patch(&mut self, args: PatchArgs, sources: &Sources) -> CliResult<(bool, Value)> {
        let entry = self.path(&args.entry)?;
        let requested = args
            .writable
            .iter()
            .map(|path| self.path(path))
            .collect::<CliResult<Vec<_>>>()?;
        if args.rollback {
            if args.ops.is_some()
                || !requested.is_empty()
                || args.options.is_some()
                || args.template.is_some()
                || args.data.is_some()
            {
                return Err("rollback accepts only an entry and optional baseline".into());
            }
            let stack = self
                .drafts
                .get_mut(&entry)
                .ok_or("no sandbox patch to roll back")?;
            let latest = stack.last().ok_or("no sandbox patch to roll back")?;
            if args
                .baseline
                .as_deref()
                .is_some_and(|expected| expected != latest.baseline)
            {
                return Err("rollback baseline does not match the current draft".into());
            }
            let Draft {
                baseline, batch, ..
            } = stack.pop().expect("checked latest draft");
            let remaining = stack.len();
            if remaining == 0 {
                self.drafts.remove(&entry);
            }
            let mut result =
                json!({"status": "rolled_back", "baseline": baseline, "remaining": remaining});
            self.record(&entry, "rollback", remaining, batch, &mut result);
            return Ok((true, result));
        }
        let batch = args.ops;
        if batch.as_ref().is_some_and(|batch| batch.ops.is_empty()) {
            return Err("expected a nonempty patch batch".into());
        }
        if self.drafts.values().map(Vec::len).sum::<usize>() >= MAX_DRAFTS {
            return Err("sandbox history is full; roll back a draft before adding another".into());
        }
        let previous = self.drafts.get(&entry).and_then(|stack| stack.last());
        let batch_descriptor = Batch {
            operations: batch.as_ref().map_or(0, |batch| batch.ops.len()),
            batch_sha256: fret_tooling::sha256(&serde_json::to_vec(&batch)?),
        };
        let baseline = args
            .baseline
            .as_deref()
            .or_else(|| previous.map(|draft| draft.baseline.as_str()));
        if let (Some(draft), Some(baseline)) = (previous, baseline)
            && draft.baseline != baseline
        {
            return Err("sandbox baseline does not match the current draft".into());
        }
        let mut writable = previous.map_or_else(Vec::new, |draft| draft.writable.clone());
        if requested.is_empty() && writable.is_empty() {
            writable.push(entry.clone());
        }
        for path in requested {
            if !writable.contains(&path) {
                writable.push(path);
            }
        }
        let options = args
            .options
            .or_else(|| previous.map(|draft| draft.preview.clone()));
        let preview = preview_options(options, args.template, args.data);
        let mut result = patch::execute(patch::Options {
            input: &entry,
            sources,
            batch: batch.as_ref(),
            baseline,
            approval: None,
            writable: &writable,
            commit: false,
            draft: previous.map(|draft| &draft.sources),
            preview: preview.clone(),
            preview_output: None,
        })?;
        if result.success && batch.is_some() {
            let stack = self.drafts.entry(entry.clone()).or_default();
            stack.push(Draft {
                baseline: result.baseline,
                sources: result.sources,
                batch: batch_descriptor.clone(),
                writable,
                preview,
            });
            let depth = stack.len();
            self.record(&entry, "patch", depth, batch_descriptor, &mut result.report);
        }
        Ok((result.success, result.report))
    }

    fn record(
        &mut self,
        entry: &Path,
        operation: &'static str,
        depth: usize,
        batch: Batch,
        report: &mut Value,
    ) {
        self.revision += 1;
        if self.audit.len() == MAX_AUDIT_EVENTS {
            self.audit.pop_front();
        }
        let entry = entry
            .strip_prefix(self.root.path())
            .expect("workspace entry");
        let event = AuditEvent {
            entry: entry.to_owned(),
            revision: self.revision,
            operation,
            depth,
            batch,
        };
        report["audit"] = json!(event);
        self.audit.push_back(event);
        report["audit_history"] = json!(
            self.audit
                .iter()
                .filter(|event| event.entry == entry)
                .collect::<Vec<_>>()
        );
    }
}

fn preview_options(
    options: Option<PreviewOptions>,
    template: Option<String>,
    data: Option<Value>,
) -> PreviewOptions {
    let mut options = options.unwrap_or_default();
    if template.is_some() {
        options.entry = template;
    }
    if data.is_some() {
        options.data = data;
    }
    options.png = false;
    options.backend = preview::PreviewBackend::Cpu;
    options
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckArgs {
    path: PathBuf,
    template: Option<String>,
    #[serde(default)]
    deny_warnings: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DocsArgs {
    symbol: String,
    entry: Option<PathBuf>,
    template: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ContextArgs {
    #[serde(default)]
    targets: Vec<String>,
    source: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FixArgs {
    entry: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PatchArgs {
    entry: PathBuf,
    ops: Option<PatchBatch>,
    baseline: Option<String>,
    #[serde(default)]
    writable: Vec<PathBuf>,
    #[serde(default)]
    rollback: bool,
    template: Option<String>,
    data: Option<Value>,
    options: Option<PreviewOptions>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PreviewArgs {
    entry: PathBuf,
    template: Option<String>,
    data: Option<Value>,
    options: Option<PreviewOptions>,
}

fn decode<T: DeserializeOwned>(arguments: Value) -> CliResult<T> {
    Ok(serde_json::from_value(arguments)?)
}

fn rpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn tool_result(success: bool, value: Value) -> Value {
    let text = value
        .get("text")
        .or_else(|| value.get("error"))
        .and_then(Value::as_str)
        .map_or_else(|| value.to_string(), str::to_owned);
    json!({"isError": !success, "structuredContent": value, "content": [{"type":"text", "text": text}]})
}

fn tools() -> Vec<Value> {
    let string = || json!({"type":"string"});
    let boolean = || json!({"type":"boolean"});
    let object = || json!({"type":"object"});
    let tool = |name: &str, description: &str, required: &[&str], properties: Value| {
        json!({
            "name": name, "description": description,
            "inputSchema": {"type":"object", "properties":properties, "required":required, "additionalProperties":false},
        })
    };
    vec![
        tool(
            "check",
            "Validate a file or directory inside the workspace.",
            &["path"],
            json!({"path":string(), "template":string(), "deny_warnings":boolean()}),
        ),
        tool(
            "docs",
            "Read live symbol and entry-contract documentation.",
            &["symbol"],
            json!({"symbol":string(), "entry":string(), "template":string()}),
        ),
        tool(
            "fret_context_pack",
            "Read a bounded @fret(1) reference for selected tags, project templates, or tokens.",
            &[],
            json!({"targets":{"type":"array","items":string()}, "source":string()}),
        ),
        tool(
            "fret_apply_and_verify",
            "Publish a revision-pinned source edit or Protocol 2 patch only after CPU verification passes.",
            &["entry"],
            json!({
                "entry":string(), "template":string(), "data":object(),
                "additional_entries":{"type":"array","items":string()},
                "edits":{"type":"object","required":["files"],"additionalProperties":false,"properties":{
                    "files":{"type":"array","items":{"type":"object","required":["uri","version","edits"],"additionalProperties":false,
                        "properties":{"uri":string(),"version":string(),"edits":{"type":"array","items":{
                            "type":"object","required":["start","end","replacement"],"additionalProperties":false,
                            "properties":{"start":{"type":"integer","minimum":0},"end":{"type":"integer","minimum":0},"replacement":string()}
                        }}}}}
                }},
                "ops":{"type":"object","required":["protocol","baseline","ops"],"additionalProperties":false,
                    "properties":{"protocol":{"const":2},"baseline":string(),"ops":{"type":"array","items":object()}}}
            }),
        ),
        tool(
            "fret_fixes",
            "Find revision-pinned machine fixes for common Fret authoring mistakes.",
            &["entry"],
            json!({"entry":string()}),
        ),
        tool(
            "fret_stress",
            "Synthesize data and run six headless CPU stress fixtures for an entry.",
            &["entry"],
            json!({"entry":string(), "template":string(), "data":object(), "options":object()}),
        ),
        tool(
            "patch_sandbox",
            "Inspect the baseline, apply a Protocol 2 patch batch, or roll back the latest draft.",
            &["entry"],
            json!({"entry":string(), "template":string(), "data":object(), "options":object(), "baseline":string(), "ops":{"type":"object","required":["protocol","baseline","ops"],"additionalProperties":false,"properties":{"protocol":{"const":2},"baseline":string(),"ops":{"type":"array","items":object()}}}, "writable":{"type":"array","items":string()}, "rollback":boolean()}),
        ),
        tool(
            "preview_check",
            "Check a CPU preview of the current draft or workspace entry.",
            &["entry"],
            json!({"entry":string(), "template":string(), "data":object(), "options":object()}),
        ),
        tool(
            "add",
            "Install a checksum-verified registry recipe with server write permission.",
            &["recipe"],
            json!({"recipe":string(), "from":string(), "mode":{"enum":["copy","import"]}, "dest":string(), "force":boolean()}),
        ),
    ]
}
