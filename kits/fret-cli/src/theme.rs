use std::{
    env,
    ffi::OsString,
    fmt::Write as _,
    fs, io,
    path::{Path, PathBuf},
};

use fret_data::{
    asset::{AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, load_blueprint},
    parse_blueprint,
};
use fret_tooling::{catalog::ProjectCatalog, format_source};
use serde_json::json;

use crate::{
    CliResult,
    files::{Sources, read_source},
    next, set_once, source_option,
    transaction::{Write, publish},
    utf8,
};

pub(super) const USAGE: &str = "Usage: fret theme init [--out <theme.fret>] [--name <brand>] \
[--base app|studio] [--with-skin] [--catalog <path>] [--force] [--json]";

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
    let mut sources = Sources::default();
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
            Some("--catalog") => source_option(&mut sources, &arg, &mut args)?,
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
    let result = (|| {
        let absolute = std::path::absolute(&out)?;
        let directory = absolute
            .ancestors()
            .skip(1)
            .find(|path| path.is_dir())
            .ok_or("no existing parent directory for --out")?;
        let (files, _) = sources.resolve(directory)?;
        scaffold(
            &out,
            &theme_uri,
            skin.as_deref(),
            name,
            base,
            force,
            files.catalog(),
        )
    })();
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
    catalog: &ProjectCatalog,
) -> CliResult<()> {
    let mut theme = format!("@fret(1)\n\n// {name:?} palette for the {base} kit.\n\n");
    for (index, (mode, colors)) in PALETTES.iter().enumerate() {
        if index == 0 {
            writeln!(theme, "export tokens BrandTokens {{")?;
        } else {
            writeln!(theme, "\nexport theme {mode} for BrandTokens {{")?;
        }
        for &(group, entries) in *colors {
            writeln!(theme, "    {group} {{")?;
            for &(key, value) in entries {
                let assignment = if index == 0 { ": Color =" } else { " =" };
                writeln!(theme, "        {key}{assignment} {value}")?;
            }
            theme.push_str("    }\n");
        }
        theme.push_str("}\n");
        if index == 0 {
            writeln!(theme, "\nexport theme {mode} for BrandTokens {{}}")?;
        }
    }
    let theme = format_source(&theme)?;
    let companion = if let Some(skin) = skin {
        let filename = theme_uri.as_str();
        let label = format!("{name:?}");
        let reference = format!("./{filename}");
        let source = format_source(&format!(
            "@fret(1)\n\nimport {{ BrandTokens }} from {reference:?}\n{}",
            STARTER_SKIN.replace("__BRAND_LABEL__", &label)
        ))?;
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
        blueprint.compile(catalog.tags())?;
        Some(source)
    } else {
        parse_blueprint(&theme)?.compile(catalog.tags())?;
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

type Colors = &'static [(&'static str, &'static str)];
type Palette = (&'static str, &'static [(&'static str, Colors)]);

const PALETTES: &[Palette] = &[
    (
        "light",
        &[
            ("surface", &[("base", "#FFFFFF"), ("raised", "#F5F5FA")]),
            (
                "text",
                &[
                    ("primary", "#12122A"),
                    ("secondary", "#3E3E55"),
                    ("muted", "#4A4A60"),
                    ("disabled", "#6B6B6B"),
                    ("on_accent", "#FFFFFF"),
                ],
            ),
            (
                "accent",
                &[
                    ("primary", "#3730A3"),
                    ("hover", "#4338CA"),
                    ("active", "#312E81"),
                    ("text", "#3730A3"),
                ],
            ),
            ("border", &[("default", "#56557D"), ("focus", "#3730A3")]),
        ],
    ),
    (
        "dark",
        &[
            ("surface", &[("base", "#12122A"), ("raised", "#21213A")]),
            (
                "text",
                &[
                    ("primary", "#F7F7FF"),
                    ("secondary", "#D2D2DF"),
                    ("muted", "#C4C4D7"),
                    ("disabled", "#AFAFBE"),
                    ("on_accent", "#12122A"),
                ],
            ),
            (
                "accent",
                &[
                    ("primary", "#B4BDFF"),
                    ("hover", "#C6CDFF"),
                    ("active", "#A7B1FD"),
                    ("text", "#B4BDFF"),
                ],
            ),
            ("border", &[("default", "#9E9EC0"), ("focus", "#C6CDFF")]),
        ],
    ),
    (
        "high_contrast",
        &[
            ("surface", &[("base", "#000000"), ("raised", "#12122A")]),
            (
                "text",
                &[
                    ("primary", "#FFFFFF"),
                    ("secondary", "#EBEBFF"),
                    ("muted", "#D4D4E8"),
                    ("disabled", "#C8C8D8"),
                    ("on_accent", "#12122A"),
                ],
            ),
            (
                "accent",
                &[
                    ("primary", "#DBDFFF"),
                    ("hover", "#EBEDFF"),
                    ("active", "#C9D0FF"),
                    ("text", "#DBDFFF"),
                ],
            ),
            ("border", &[("default", "#B3B3C3"), ("focus", "#FFFFFF")]),
        ],
    ),
];

const STARTER_SKIN: &str = r#"
export skin BrandControl {
    w: clamp(96dp, .fit, .fill)
    h: clamp(32dp, .fit, .fill)
    pad_x: 16dp
    radius: 6dp
    bg: $BrandTokens.accent.primary
    color: $BrandTokens.text.on_accent
    when .hover && !.disabled { bg: $BrandTokens.accent.hover }
    when (.pressed || .checked) && !.disabled { bg: $BrandTokens.accent.active }
    when .focus_visible && !.disabled {
        outline: { width: 2dp, offset: 2dp, color: $BrandTokens.border.focus }
    }
    when .disabled { bg: $BrandTokens.surface.raised; color: $BrandTokens.text.disabled }
}

component BrandTrigger(label: String, disabled: Bool = false) wraps headless::Button {
    row(skin: BrandControl, disabled: disabled, a11y_label: label, align_y: .center) as export part trigger: Skin<Paint, Typography> {
        text(label, hit: .none)
    }
}

export component BrandButton() {
    col(pad: 16dp, gap: 8dp, bg: $BrandTokens.surface.base) {
        BrandTrigger(label: __BRAND_LABEL__)
        BrandTrigger(label: "Unavailable", disabled: true)
    }
}

export component BrandToggle(inout checked: Bool = false) wraps headless::Toggle {
    col(w: .fit, value <=>? checked) {
        row(skin: BrandControl, a11y_label: "Keep enabled", align_y: .center) as export part trigger: Skin<Paint, Typography> {
            text("Keep enabled", hit: .none)
        }
    }
}
"#;
