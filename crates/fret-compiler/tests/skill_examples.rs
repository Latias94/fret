use fret_compiler::{CompileOptions, MemoryPackageFs, Severity, compile_package, format_source};
use fret_loader::{MountProfile, blake3_128_domain, verify_fretb_envelope};

const SKILL: &str = include_str!("../../../.agents/skills/fret-authoring/SKILL.md");
const BEST_PRACTICES: &str =
    include_str!("../../../.agents/skills/fret-authoring/references/best-practices.md");
const RECIPES: &str = include_str!("../../../.agents/skills/fret-authoring/references/recipes.md");

fn fenced_fret_blocks(markdown: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut in_fret = false;
    let mut current = String::new();
    for line in markdown.lines() {
        let trimmed = line.trim();
        if !in_fret {
            if trimmed == "```fret" {
                in_fret = true;
                current.clear();
            }
        } else if trimmed == "```" {
            in_fret = false;
            blocks.push(std::mem::take(&mut current));
        } else {
            current.push_str(line);
            current.push('\n');
        }
    }
    assert!(!in_fret, "unterminated ```fret fenced block");
    blocks
}

#[test]
fn authoring_skill_is_concise_and_all_fret_examples_compile_and_verify() {
    assert!(
        SKILL.lines().count() < 300,
        "SKILL.md must stay under 300 lines (got {})",
        SKILL.lines().count()
    );
    let docs = [
        ("SKILL.md", SKILL),
        ("references/best-practices.md", BEST_PRACTICES),
        ("references/recipes.md", RECIPES),
    ];
    let mut total = 0usize;
    for (doc_name, markdown) in docs {
        let blocks = fenced_fret_blocks(markdown);
        assert!(
            !blocks.is_empty(),
            "{doc_name} must include at least one runnable ```fret block"
        );
        for (idx, source) in blocks.into_iter().enumerate() {
            total += 1;
            let (_, syntax_diags) = fret_compiler::parse_module_source(doc_name, &source);
            assert!(
                syntax_diags.is_empty(),
                "{doc_name} block #{idx} syntax errors:\n{syntax_diags:#?}\nsource:\n{source}"
            );
            let formatted = format_source(&source).unwrap_or_else(|err| {
                panic!("{doc_name} block #{idx} failed format_source: {err}")
            });
            assert_eq!(
                format_source(&formatted).unwrap(),
                formatted,
                "{doc_name} block #{idx} formatter not idempotent"
            );
            let mut fs = MemoryPackageFs::new();
            fs.insert_text(
                "fret.toml",
                "[package]\nname = \"skill_example\"\nversion = \"1.0.0\"\nrole = \"app\"\nentry = \"src/main.fret\"\n",
            );
            fs.insert_text("src/main.fret", &source);
            let out = compile_package(&fs, "", None, &CompileOptions::default());
            let errors: Vec<_> = out
                .diagnostics
                .iter()
                .filter(|d| d.severity == Severity::Error)
                .collect();
            assert!(
                errors.is_empty(),
                "{doc_name} block #{idx} failed compilation:\n{errors:#?}\nsource:\n{source}"
            );
            let warnings: Vec<_> = out
                .diagnostics
                .iter()
                .filter(|d| d.severity == Severity::Warning)
                .collect();
            assert!(
                warnings.is_empty(),
                "{doc_name} block #{idx} emitted warnings:\n{warnings:#?}\nsource:\n{source}"
            );
            let bytes = out
                .fretb
                .unwrap_or_else(|| panic!("{doc_name} block #{idx} did not emit a .fretb bundle"));
            verify_fretb_envelope(
                &bytes,
                None,
                &MountProfile::default(),
                blake3_128_domain,
                |_, _| false,
            )
            .unwrap_or_else(|err| panic!("{doc_name} block #{idx} emitted invalid .fretb: {err}"));
        }
    }
    assert!(total >= 6, "expected at least 6 verified skill examples");
}
