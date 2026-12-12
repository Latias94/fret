use std::{
    collections::BTreeSet,
    env,
    fmt::Write,
    fs, io,
    path::{Path, PathBuf},
};

use fret_data::asset::{AssetUri, PackageRoots};

#[path = "build/classification.rs"]
mod classification;
#[path = "build/sha256.rs"]
mod sha256;

struct Package {
    id: &'static str,
    directory: &'static str,
    required_kits: &'static [&'static str],
}

const PACKAGES: &[Package] = &[
    Package {
        id: "@fret_ui/app",
        directory: "fret-ui-app",
        required_kits: &["fret-base", "fret-datetime", "fret-grid", "fret-table"],
    },
    Package {
        id: "@fret_ui/game",
        directory: "fret-ui-game",
        required_kits: &[],
    },
    Package {
        id: "@fret_ui/hud_recipes",
        directory: "fret-ui-hud",
        required_kits: &["fret-base", "fret-game"],
    },
    Package {
        id: "@fret_ui/icons",
        directory: "fret-ui-icons",
        required_kits: &[],
    },
    Package {
        id: "@fret_ui/stories",
        directory: "fret-ui-stories",
        required_kits: &[
            "fret-base",
            "fret-datetime",
            "fret-devtools",
            "fret-game",
            "fret-graph",
            "fret-grid",
            "fret-inspector",
            "fret-table",
            "fret-timeline",
        ],
    },
    Package {
        id: "@fret_ui/studio",
        directory: "fret-ui-studio",
        required_kits: &[
            "fret-base",
            "fret-graph",
            "fret-grid",
            "fret-inspector",
            "fret-table",
            "fret-timeline",
        ],
    },
];

struct Asset {
    uri: AssetUri,
    offset: usize,
    length: usize,
    digest: [u8; 32],
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=assets");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=build/classification.rs");
    println!("cargo:rerun-if-changed=build/sha256.rs");

    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").ok_or("missing crate directory")?);
    let output = PathBuf::from(env::var_os("OUT_DIR").ok_or("missing build output directory")?);
    let assets = root.join("assets");
    require_directory(&assets)?;

    let mut roots = PackageRoots::new();
    let mut packages = Vec::new();
    for package in PACKAGES {
        let directory = assets.join(package.directory);
        require_directory(&directory)?;
        roots.insert_library(package.id)?;
        packages.push((package, directory));
    }
    let mut payload = Vec::new();
    let mut bundles = Vec::new();
    let mut cues = BTreeSet::new();
    for (package, directory) in packages {
        let mut files = Vec::new();
        collect_files(&directory, "", &mut files)?;
        files.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
        for required in ["fret.toml", "src/index.fret"] {
            if !files.iter().any(|(name, _)| name == required) {
                return Err(format!("{} is missing {required}", directory.display()).into());
            }
        }

        let mut entries = Vec::with_capacity(files.len());
        for (relative, path) in files {
            let bytes = fs::read(&path).map_err(|error| {
                io::Error::new(error.kind(), format!("{}: {error}", path.display()))
            })?;
            let uri = roots.resolve(&format!("{}/{relative}", package.id))?;
            if relative.ends_with(".fret") {
                classification::record_document_cues(&bytes, &uri, &roots, &mut cues)
                    .map_err(|error| format!("{uri}: {error}"))?;
            }
            entries.push(Asset {
                uri,
                offset: payload.len(),
                length: bytes.len(),
                digest: sha256::digest(&bytes),
            });
            payload.extend_from_slice(&bytes);
        }
        bundles.push((package, entries));
    }
    let mut catalog = String::from("static PACKAGES: &[EmbeddedPackage] = &[\n");
    for (package, entries) in bundles {
        let host_cues: Vec<_> = cues
            .iter()
            .filter(|uri| uri.package_id() == Some(package.id))
            .map(AssetUri::as_str)
            .collect();
        writeln!(
            catalog,
            "    EmbeddedPackage {{ id: {:?}, required_kits: &{:?}, host_cues: &{host_cues:?}, assets: &[",
            package.id, package.required_kits,
        )?;
        for Asset {
            uri,
            offset,
            length,
            digest,
        } in entries
        {
            let kind = classification::asset_kind(uri.rel_path(), cues.contains(&uri));
            writeln!(
                catalog,
                "        EmbeddedAsset {{ uri: {:?}, kind: AssetKind::{kind}, \
                 content_hash: {:?}, revision: {}, bytes: asset_bytes({offset}, {length}) }},",
                uri.as_str(),
                sha256::hex(digest),
                sha256::revision(digest),
            )?;
        }
        catalog.push_str("    ] },\n");
    }
    catalog.push_str("];\n");

    // The catalog and its embedded payload come from the same read of each file.
    fs::write(output.join("assets.bin"), payload)?;
    fs::write(output.join("assets.rs"), catalog)?;
    Ok(())
}

fn require_directory(path: &Path) -> io::Result<()> {
    if !fs::symlink_metadata(path)?.is_dir() {
        return Err(invalid_asset(path, "expected a regular directory"));
    }
    Ok(())
}

fn collect_files(
    directory: &Path,
    prefix: &str,
    files: &mut Vec<(String, PathBuf)>,
) -> io::Result<()> {
    println!("cargo:rerun-if-changed={}", directory.display());
    let mut names = BTreeSet::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        let name = name
            .to_str()
            .filter(|name| portable_name(name))
            .ok_or_else(|| invalid_asset(&path, "expected a portable asset name"))?;
        if !names.insert(name.to_ascii_lowercase()) {
            return Err(invalid_asset(
                &path,
                "case-insensitive asset name collision",
            ));
        }

        let relative = format!("{prefix}{name}");
        let kind = entry.file_type()?;
        if kind.is_dir() {
            collect_files(&path, &format!("{relative}/"), files)?;
        } else if kind.is_file() {
            println!("cargo:rerun-if-changed={}", path.display());
            files.push((relative, path));
        } else {
            return Err(invalid_asset(&path, "expected a regular file or directory"));
        }
    }
    Ok(())
}

fn invalid_asset(path: &Path, message: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("{}: {message}", path.display()),
    )
}

fn portable_name(name: &str) -> bool {
    if name.is_empty()
        || name.starts_with('.')
        || name.ends_with('.')
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return false;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        && !stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|suffix| matches!(suffix.as_bytes(), [b'1'..=b'9']))
}
