use std::{collections::BTreeMap, path::Path};

use fret_tooling::{
    Severity,
    project::{ProjectFiles, compile_project},
};

#[test]
fn package_lint_group_levels_reach_tooling_diagnostics() {
    let source = "@fret(1)\nexport component Main() { row(size: 100dp, aspect_ratio: 2.0) }\n";
    for (level, expected) in [
        ("allow", None),
        ("warn", Some(Severity::Warning)),
        ("deny", Some(Severity::Error)),
    ] {
        let files = BTreeMap::from([
            (
                "app/fret.toml",
                format!(
                    "[package]\nname = \"app\"\nversion = \"1.0.0\"\nrole = \"app\"\nentry = \"src/main.fret\"\n[lints]\nlayout = \"{level}\"\n"
                ),
            ),
            ("app/src/main.fret", source.to_owned()),
        ]);
        let fs = ProjectFiles::new(
            |path: &Path| {
                files
                    .get(path.to_str()?)
                    .map(|text| text.as_bytes().to_vec())
            },
            |path: &Path| {
                let names = match path.to_str()? {
                    "app" => vec!["fret.toml".into(), "src".into()],
                    "app/src" => vec!["main.fret".into()],
                    _ => return None,
                };
                Some(names)
            },
            |_| false,
        );
        let project =
            compile_project(&fs, Path::new("app"), |path| path.display().to_string()).unwrap();
        let issue = project
            .diagnostics
            .iter()
            .find(|issue| issue.code == "aspect_ratio_overconstrained");
        assert_eq!(
            issue.map(|issue| issue.severity),
            expected,
            "{:?}",
            project.diagnostics
        );
        if let Some(issue) = issue {
            assert_eq!(issue.uri, "app/src/main.fret");
            assert_eq!(&source[issue.span.start..issue.span.end], "2.0");
        }
    }
}
