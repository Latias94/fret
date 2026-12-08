use std::{
    env,
    ffi::OsString,
    fmt::Write as _,
    fs, io,
    path::{Path, PathBuf},
};

use fret_data::{
    asset::{
        AssetBytes, AssetProvider, AssetStatus, AssetUri, LoadOutcome, MemoryAssetProvider,
        load_blueprint,
    },
    parse_blueprint,
};
use fret_tooling::standard_tags;
use fret_ui_assets::BuiltinAssetProvider;
use serde_json::json;

use crate::{
    CliResult,
    files::read_source,
    next, set_once,
    transaction::{Write, publish},
    utf8,
};

pub(super) const USAGE: &str = "Usage: fret theme init [--out <theme.fret>] [--name <brand>] \
[--base app|studio] [--with-skin] [--force] [--json]";

pub(super) fn run(mut args: impl Iterator<Item = OsString>) -> CliResult<bool> {
    match args.next().as_deref().and_then(|arg| arg.to_str()) {
        Some("init") => init(args),
        Some("-h" | "--help") => {
            println!("{USAGE}");
            Ok(true)
        }
        _ => Err(USAGE.into()),
    }
}

fn init(mut args: impl Iterator<Item = OsString>) -> CliResult<bool> {
    let mut out = None;
    let mut name = None;
    let mut base = None;
    let mut with_skin = false;
    let mut force = false;
    let mut json = false;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => {
                println!("{USAGE}");
                return Ok(true);
            }
            Some("--out" | "-o") => {
                set_once(&mut out, PathBuf::from(next(&mut args, &arg)?), "--out")?;
            }
            Some("--name") => set_once(&mut name, utf8(next(&mut args, &arg)?)?, "--name")?,
            Some("--base") => set_once(&mut base, utf8(next(&mut args, &arg)?)?, "--base")?,
            Some("--with-skin") => with_skin = true,
            Some("--force") => force = true,
            Some("--json") => json = true,
            _ => return Err(format!("unknown option {arg:?}\n{USAGE}").into()),
        }
    }

    let out = out.unwrap_or_else(|| PathBuf::from("theme.fret"));
    let name = name.as_deref().unwrap_or("Brand").trim();
    let base = base.as_deref().unwrap_or("app");
    if !matches!(base, "app" | "studio") {
        return Err("expected --base app or studio".into());
    }
    if name.is_empty()
        || name.contains(|ch: char| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
    {
        return Err("expected a nonempty single-line --name".into());
    }
    let file = out
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("expected a UTF-8 theme filename")?;
    let stem = file
        .strip_suffix(".fret")
        .filter(|stem| !stem.is_empty())
        .ok_or("expected --out to end in .fret")?;
    let theme_uri = AssetUri::new(file)?;
    let skin = with_skin.then(|| out.with_file_name(format!("{stem}.skin.fret")));
    let result = scaffold(&out, &theme_uri, skin.as_deref(), name, base, force);
    if json {
        let report = json!({
            "status": if result.is_ok() { "passed" } else { "failed" },
            "name": name, "base": base, "theme": out, "skin": skin,
            "error": result.as_ref().err().map(ToString::to_string),
        });
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        result?;
        println!("Created {}", out.display());
        if let Some(skin) = skin {
            println!("Created {}", skin.display());
        }
        return Ok(true);
    }
    Ok(result.is_ok())
}

fn scaffold(
    out: &Path,
    theme_uri: &AssetUri,
    skin: Option<&Path>,
    name: &str,
    base: &str,
    force: bool,
) -> CliResult<()> {
    let mut theme = format!("@fret(1)\n\n// {name:?} palette based on @fret-ui/{base}.\n");
    let mut builtin = BuiltinAssetProvider::new();
    for (mode, selected, colors) in PALETTES {
        let uri = format!("@fret-ui/{base}/themes/{mode}.fret");
        let AssetStatus::Ready { bytes, .. } = builtin.fetch(&uri) else {
            return Err(format!("missing built-in palette {uri}").into());
        };
        let source = std::str::from_utf8(bytes.as_ref())?;
        let blueprint = parse_blueprint(source)?;
        let block = blueprint
            .declarations("tokens")
            .next()
            .ok_or("expected built-in @tokens")?;
        let indent = if let Some(header) = selected {
            writeln!(theme, "\n{header} {{\n    @tokens {{")?;
            "        "
        } else {
            theme.push_str("\n@tokens {\n");
            "    "
        };
        for token in &block.children {
            let span = token.span;
            let key = token.tag.trim_start_matches('$');
            let color = colors
                .iter()
                .find_map(|&(name, value)| (name == key).then_some(value));
            let value_span = token.arg(0).ok_or("expected a built-in token value")?.span;
            let value_text =
                color.unwrap_or(&source[value_span.start..value_span.start + value_span.len]);
            if selected.is_some() {
                let prefix = source[span.start..value_span.start].trim_start();
                let key_src = prefix
                    .strip_prefix("export ")
                    .unwrap_or(prefix)
                    .split(':')
                    .next()
                    .unwrap_or(key)
                    .trim();
                writeln!(theme, "{indent}{key_src}: {value_text}")?;
            } else {
                writeln!(
                    theme,
                    "{indent}{}{value_text}",
                    &source[span.start..value_span.start]
                )?;
            }
        }
        if selected.is_some() {
            theme.push_str("    }\n");
        }
        theme.push_str("}\n");
    }
    let companion = if let Some(skin) = skin {
        let filename = theme_uri.as_str();
        let label = format!("{name:?}");
        let source = format!(
            "@fret(1)\n\nimport {filename:?}\n{STARTER_STYLES}\n{}",
            STARTER_CONTROLS.replace("__BRAND_LABEL__", &label)
        );
        let skin_uri = AssetUri::new(
            skin.file_name()
                .and_then(|name| name.to_str())
                .ok_or("expected a skin filename")?,
        )?;
        let mut assets = MemoryAssetProvider::default();
        assets.insert(filename, AssetBytes::Shared(theme.as_bytes().into()))?;
        assets.insert(
            skin_uri.as_str(),
            AssetBytes::Shared(source.as_bytes().into()),
        )?;
        let LoadOutcome::Ready(blueprint) = load_blueprint(&mut assets, &skin_uri)? else {
            return Err("generated skin imports are not ready".into());
        };
        blueprint.compile(&standard_tags())?;
        Some(source)
    } else {
        parse_blueprint(&theme)?.compile(&[])?;
        None
    };

    let out = env::current_dir()?.join(out);
    let ancestor = out
        .parent()
        .ok_or("expected an output filename")?
        .ancestors()
        .find(|path| path.is_dir())
        .ok_or("no existing parent directory for --out")?;
    let root = ancestor.canonicalize()?;
    let destination = root.join(out.strip_prefix(ancestor)?);
    let write = |path: PathBuf, content: String| -> CliResult<Write> {
        let before = match fs::symlink_metadata(&path) {
            Ok(_) if !force => {
                return Err(format!(
                    "{} already exists (pass --force to replace it)",
                    path.display()
                )
                .into());
            }
            Ok(metadata) if metadata.is_file() => Some(read_source(&root, &path)?),
            Ok(_) => return Err(format!("{} is not a regular file", path.display()).into()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        Ok(Write {
            path,
            before,
            after: content.into_bytes(),
        })
    };
    let mut writes = vec![write(destination.clone(), theme)?];
    if let Some((skin, content)) = skin.zip(companion) {
        writes.push(write(
            destination.with_file_name(skin.file_name().ok_or("expected a skin filename")?),
            content,
        )?);
    }
    publish(&root, writes)
}

type Palette = (
    &'static str,
    Option<&'static str>,
    &'static [(&'static str, &'static str)],
);

const PALETTES: &[Palette] = &[
    (
        "light",
        None,
        &[
            ("text.secondary", "#3E3E55"),
            ("text.muted", "#4A4A60"),
            ("text.disabled", "#6B6B6B"),
            ("accent.primary", "#3730A3"),
            ("accent.hover", "#4338CA"),
            ("accent.active", "#312E81"),
            ("accent.text", "#3730A3"),
            ("border.default", "#56557D"),
            ("border.control", "#56557D"),
            ("border.strong", "#56557D"),
            ("border.focus", "#3730A3"),
        ],
    ),
    (
        "dark",
        Some(r#"export theme dark @theme(palette: "dark")"#),
        &[
            ("text.secondary", "#D2D2DF"),
            ("text.muted", "#C4C4D7"),
            ("text.disabled", "#9999AA"),
            ("text.on-accent", "#12122A"),
            ("accent.primary", "#B4BDFF"),
            ("accent.hover", "#C6CDFF"),
            ("accent.active", "#A7B1FD"),
            ("accent.text", "#B4BDFF"),
            ("border.default", "#9E9EC0"),
            ("border.control", "#9E9EC0"),
            ("border.strong", "#9E9EC0"),
            ("border.focus", "#C6CDFF"),
        ],
    ),
    (
        "high_contrast",
        Some("export theme high_contrast @theme(contrast: true)"),
        &[
            ("text.muted", "#D4D4E8"),
            ("accent.primary", "#DBDFFF"),
            ("accent.hover", "#EBEDFF"),
            ("accent.active", "#C9D0FF"),
            ("accent.text", "#C9D0FF"),
            ("border.default", "#B3B3C3"),
        ],
    ),
];

const STARTER_STYLES: &str = r#"
style (.brand-surface) {
    padding: $(space.lg)
    gap: $(space.sm)
    bg: $(surface.base)
    align-items: "start"
}

style (.brand-control) {
    min-width: 96px
    min-height: $(control.height)
    padding-inline: $(space.lg)
    radius: $(radius.md)
    bg: $(accent.primary)
    align-items: "center"
    justify-content: "center"
    cursor: "pointer"
}

style (.brand-control:hover:not(:disabled)) {
    bg: $(accent.hover)
}

style (.brand-control:active:not(:disabled)) {
    bg: $(accent.active)
}

style (.brand-control:checked:not(:disabled)) {
    bg: $(accent.active)
}

style (.brand-control:focus-visible:not(:disabled)) {
    ring-width: 2px
    ring-offset: 2px
    ring-color: $(border.focus)
}

style (.brand-control:disabled) {
    bg: $(surface.raised)
    cursor: "auto"
}
"#;

const STARTER_CONTROLS: &str = r#"export template BrandButton {
    col {
        class: "brand-surface"
        base_button {
            key: "primary"
            class: "brand-control"
            aria-label: __BRAND_LABEL__
            text(__BRAND_LABEL__) {
                color: $(text.on-accent)
                pointer-filter: "ignore-tree"
            }
        }
        base_button {
            key: "disabled"
            class: "brand-control"
            aria-label: "Unavailable"
            disabled: true
            text("Unavailable") {
                color: $(text.disabled)
                pointer-filter: "ignore-tree"
            }
        }
    }
}

export template BrandToggle {
    col {
        class: "brand-surface"
        toggle {
            default-value: false
            box @part(trigger) {
                key: "toggle"
                class: "brand-control"
                aria-label: "Keep enabled"
                text("Keep enabled") {
                    color: $(text.on-accent)
                    pointer-filter: "ignore-tree"
                }
            }
        }
    }
}
"#;
