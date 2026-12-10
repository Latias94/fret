use std::{
    collections::BTreeMap,
    ffi::OsString,
    io::{self, Write as _},
    sync::Arc,
};

use fret_data::{
    asset::{AssetProvider, AssetUri, LoadOutcome, load_blueprint},
    patch::CompiledModule,
    runtime::FretBundle,
};
use fret_tooling::project::ProjectCompilation;
use fret_tooling::syntax::ast::AstNode as _;
use fret_tooling::{Diagnostic, Severity};
use serde::Serialize;

use crate::{
    CliResult, check,
    preview::{self, PreviewOptions, PreviewReport},
};

pub(super) const USAGE: &str =
    "Usage: fret skin check <source.fret> [--suite l1-l2] [--json] [preview options]";

pub(super) fn run(mut args: impl Iterator<Item = OsString>) -> CliResult<bool> {
    match args.next().as_deref().and_then(|command| command.to_str()) {
        Some("check") => preview::run_with_defaults(args, true),
        Some("-h" | "--help") => {
            println!("{USAGE}");
            Ok(true)
        }
        _ => Err(USAGE.into()),
    }
}

#[derive(Serialize)]
struct Suite<'a> {
    uri: &'a str,
    suite: &'static str,
    status: &'static str,
    l1: StaticCheck,
    l2: RuntimeCheck,
}

#[derive(Serialize)]
struct StaticCheck {
    status: &'static str,
    diagnostics: Vec<Diagnostic>,
}

#[derive(Serialize)]
struct RuntimeCheck {
    status: &'static str,
    entries: BTreeMap<String, PreviewReport>,
}

pub(super) fn check_suite(
    provider: &mut dyn AssetProvider,
    uri: &AssetUri,
    project: Option<&ProjectCompilation>,
    options: &PreviewOptions,
    json: bool,
) -> CliResult<bool> {
    let mut suite = Suite {
        uri: uri.as_str(),
        suite: "l1-l2",
        status: "failed",
        l1: StaticCheck {
            status: "failed",
            diagnostics: Vec::new(),
        },
        l2: RuntimeCheck {
            status: "skipped",
            entries: BTreeMap::new(),
        },
    };
    if let Some(project) = project {
        let prepared = preview::prepare_project(provider, uri, project, &options.catalog);
        suite.inspect(
            prepared.compiled.as_ref(),
            prepared.bundle,
            prepared.diagnostics,
            uri,
            options,
        )?;
    } else {
        match load_blueprint(provider, uri) {
            Ok(LoadOutcome::Ready(blueprint)) => {
                let (compiled, diagnostics) =
                    check::inspect_blueprint(&blueprint, provider, &options.catalog);
                suite.inspect(compiled.as_ref(), None, diagnostics, uri, options)?;
            }
            Ok(LoadOutcome::Pending { uris, .. }) => suite.l1.diagnostics.extend(
                uris.iter()
                    .map(|uri| Diagnostic::unresolved(uri.as_str(), "waiting for skin source")),
            ),
            Err(error) => {
                suite.l1.diagnostics = check::load_diagnostics(&error, uri, &options.catalog)
            }
        }
    }
    write_suite(suite, json)
}

fn write_suite(mut suite: Suite<'_>, json: bool) -> CliResult<bool> {
    let success = suite.status != "failed";
    let mut stdout = io::stdout().lock();
    if json {
        serde_json::to_writer_pretty(&mut stdout, &suite)?;
        writeln!(stdout)?;
    } else {
        writeln!(stdout, "L1 static {}", suite.l1.status)?;
        for diagnostic in &suite.l1.diagnostics {
            writeln!(stdout, "{diagnostic}")?;
        }
        writeln!(stdout, "L2 runtime {}", suite.l2.status)?;
        for (name, entry) in &mut suite.l2.entries {
            writeln!(stdout, "\n{name}")?;
            entry.write_text(&mut stdout)?;
        }
    }
    Ok(success)
}

impl Suite<'_> {
    fn inspect(
        &mut self,
        compiled: Option<&Arc<CompiledModule>>,
        bundle: Option<&FretBundle>,
        diagnostics: Vec<Diagnostic>,
        uri: &AssetUri,
        options: &PreviewOptions,
    ) -> CliResult<()> {
        self.l1.diagnostics = diagnostics;
        let Some(compiled) = compiled.filter(|_| {
            !self
                .l1
                .diagnostics
                .iter()
                .any(|item| item.severity == Severity::Error)
        }) else {
            return Ok(());
        };
        let module = preview::entry_module(compiled.documents())
            .ok_or("expected an @fret(1) skin module")?;
        for component in module.components() {
            let Some(name) = preview::component_name(&component) else {
                continue;
            };
            let entry = name.text();
            let selected = options.entry.as_deref().map_or_else(
                || {
                    component
                        .visibility()
                        .is_some_and(|visibility| !visibility.is_package())
                },
                |selected| entry == selected,
            );
            if !selected || !compiled.is_entry_template(entry) {
                continue;
            }
            let required = preview::component_parameters(&component);
            let generic = component.type_params().is_some();
            let report = if required.is_empty() && !generic {
                preview::skin_entry(uri, compiled, bundle, entry, options)?
            } else {
                PreviewReport::unprovided_parameters(uri, entry, options, &required, generic)?
            };
            self.l2.entries.insert(entry.to_owned(), report);
        }
        if self.l2.entries.is_empty() {
            let message = options.entry.as_ref().map_or_else(
                || "no exported components in the skin".into(),
                |entry| format!("unknown entry component `{entry}`"),
            );
            self.l1
                .diagnostics
                .push(Diagnostic::unresolved(uri.as_str(), message));
            return Ok(());
        }
        self.l1.status = "passed";
        self.l2.status = if self.l2.entries.values().any(PreviewReport::has_failures) {
            "failed"
        } else if self
            .l2
            .entries
            .values()
            .any(PreviewReport::has_runtime_limits)
        {
            "limited"
        } else {
            "passed"
        };
        self.status = self.l2.status;
        Ok(())
    }
}
