use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
};

use fret_data::asset::{AssetProvider, AssetStatus};
use fret_ui_assets::BuiltinAssetProvider;
use serde::{Deserialize, Serialize};
use tempfile::TempDir;

use super::path::{MAX_JSON_BYTES, portable_path, read_bounded, read_file};
use crate::{CliResult, files::PinnedDirectory, transaction::workspace_path};

pub(super) const MANIFEST: &str = "fret-registry.json";

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Origin {
    Builtin {
        version: String,
    },
    Local {
        #[serde(skip_serializing_if = "Option::is_none")]
        uri: Option<String>,
        manifest_sha256: String,
    },
    Https {
        uri: String,
        manifest_sha256: String,
    },
    Git {
        uri: String,
        commit: String,
        manifest_sha256: String,
    },
}

pub(super) enum Source<'a> {
    Builtin(BuiltinAssetProvider),
    Local {
        directory: PinnedDirectory,
        workspace: Option<&'a PinnedDirectory>,
        manifest: String,
        uri: Option<String>,
    },
    Https {
        manifest: String,
        transport: &'a dyn Transport,
    },
    Git {
        url: String,
        snapshot: Box<dyn GitSnapshot>,
    },
}

impl<'a> Source<'a> {
    pub(super) fn open(
        root: &'a PinnedDirectory,
        from: Option<&str>,
        transport: &'a dyn Transport,
        restrict_local: bool,
    ) -> CliResult<Self> {
        let Some(from) = from.filter(|from| *from != "builtin") else {
            return Ok(Self::Builtin(BuiltinAssetProvider::new()));
        };
        if let Some(remote) = from.strip_prefix("git+") {
            let (url, revision) = remote.split_once('#').unwrap_or((remote, "HEAD"));
            https_url(url)?;
            if revision.is_empty()
                || revision.starts_with('-')
                || !revision
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-._/".contains(&byte))
            {
                return Err("expected a Git commit, tag, or ref after '#'".into());
            }
            return Ok(Self::Git {
                url: url.into(),
                snapshot: transport.git(url, revision)?,
            });
        }
        if from.starts_with("https://") {
            let path = https_url(from)?;
            let manifest = if path.is_empty() {
                format!("{from}/{MANIFEST}")
            } else if path.ends_with('/') {
                format!("{from}{MANIFEST}")
            } else {
                from.into()
            };
            return Ok(Self::Https {
                manifest,
                transport,
            });
        }
        if from.contains("://") || from.is_empty() {
            return Err("expected a local registry path, HTTPS URL, or git+https URL".into());
        }
        let workspace = restrict_local.then_some(root);
        let path = if restrict_local {
            root.verify()?;
            let path = workspace_path(root.path(), Path::new(from))?;
            require_local_scope(root, &path)?;
            path
        } else {
            root.path().join(from)
        };
        let metadata =
            fs::symlink_metadata(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        let (directory, manifest) = if metadata.is_dir() {
            (PinnedDirectory::new(&path)?, MANIFEST.into())
        } else if metadata.is_file() && !metadata.file_type().is_symlink() {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or("expected a UTF-8 registry manifest name")?;
            portable_path(name)?;
            (
                PinnedDirectory::new(path.parent().ok_or("expected a registry directory")?)?,
                name.into(),
            )
        } else {
            return Err(format!(
                "{} is not a regular registry file or directory",
                path.display()
            )
            .into());
        };
        if restrict_local {
            require_local_scope(root, directory.path())?;
        }
        let uri = directory
            .path()
            .join(&manifest)
            .strip_prefix(root.path())
            .ok()
            .and_then(Path::to_str)
            .map(|uri| uri.replace('\\', "/"));
        Ok(Self::Local {
            directory,
            workspace,
            manifest,
            uri,
        })
    }

    pub(super) fn manifest(&self) -> CliResult<(Vec<u8>, Origin)> {
        let bytes = match self {
            Self::Local {
                directory,
                workspace,
                manifest,
                ..
            } => local_file(directory, *workspace, manifest, MAX_JSON_BYTES)?,
            Self::Https {
                manifest,
                transport,
            } => transport.https(manifest, MAX_JSON_BYTES)?,
            Self::Git { snapshot, .. } => snapshot.read(MANIFEST, MAX_JSON_BYTES)?,
            Self::Builtin(_) => {
                return Err("the built-in catalog has no registry JSON source".into());
            }
        };
        let manifest_sha256 = fret_tooling::sha256(&bytes);
        let origin = match self {
            Self::Local { uri, .. } => Origin::Local {
                uri: uri.clone(),
                manifest_sha256,
            },
            Self::Https { manifest, .. } => Origin::Https {
                uri: manifest.clone(),
                manifest_sha256,
            },
            Self::Git { url, snapshot } => Origin::Git {
                uri: url.clone(),
                commit: snapshot.commit().into(),
                manifest_sha256,
            },
            Self::Builtin(_) => {
                return Err("the built-in catalog has no registry JSON source".into());
            }
        };
        Ok((bytes, origin))
    }

    pub(super) fn asset(&mut self, uri: &str, limit: usize) -> CliResult<Vec<u8>> {
        if let Self::Builtin(provider) = self {
            return match provider.fetch(uri) {
                AssetStatus::Ready { bytes, .. } if bytes.as_ref().len() <= limit => {
                    Ok(bytes.as_ref().to_vec())
                }
                AssetStatus::Ready { .. } => {
                    Err(format!("{uri} exceeds the {limit}-byte registry limit").into())
                }
                _ => Err(format!("missing built-in asset {uri}").into()),
            };
        }
        portable_path(uri)?;
        match self {
            Self::Local {
                directory,
                workspace,
                ..
            } => local_file(directory, *workspace, uri, limit),
            Self::Https {
                manifest,
                transport,
            } => {
                let (base, _) = manifest
                    .rsplit_once('/')
                    .ok_or("missing registry URL path")?;
                transport.https(&format!("{base}/{}", encode_url_path(uri)), limit)
            }
            Self::Git { snapshot, .. } => snapshot.read(uri, limit),
            Self::Builtin(_) => Err("expected an external registry source".into()),
        }
    }
}

fn require_local_scope(root: &PinnedDirectory, path: &Path) -> CliResult<()> {
    root.verify()?;
    if path == root.path() || !path.starts_with(root.path()) {
        return Err(format!(
            "{}: local registry must be strictly inside the workspace",
            path.display()
        )
        .into());
    }
    Ok(())
}

fn local_file(
    directory: &PinnedDirectory,
    workspace: Option<&PinnedDirectory>,
    name: &str,
    limit: usize,
) -> CliResult<Vec<u8>> {
    if let Some(root) = workspace {
        require_local_scope(root, directory.path())?;
    }
    directory.verify()?;
    let bytes = read_file(directory.path(), name, limit)?;
    directory.verify()?;
    if let Some(root) = workspace {
        root.verify()?;
    }
    bytes.ok_or_else(|| format!("missing registry file {name:?}").into())
}

fn https_url(url: &str) -> CliResult<&str> {
    let rest = url
        .strip_prefix("https://")
        .ok_or("expected an HTTPS registry URL")?;
    let end = rest.find('/').unwrap_or(rest.len());
    let (authority, path) = rest.split_at(end);
    if authority.is_empty()
        || !authority
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".:-[]".contains(&byte))
        || path.contains(|ch: char| ch.is_whitespace() || ch.is_control() || "\\?#".contains(ch))
    {
        return Err("expected an HTTPS URL without credentials, a query, or a fragment".into());
    }
    Ok(path)
}

fn encode_url_path(path: &str) -> String {
    use std::fmt::Write as _;

    let mut encoded = String::with_capacity(path.len());
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

pub(super) trait Transport {
    fn https(&self, url: &str, limit: usize) -> CliResult<Vec<u8>>;
    fn git(&self, url: &str, revision: &str) -> CliResult<Box<dyn GitSnapshot>>;
}

pub(super) trait GitSnapshot {
    fn commit(&self) -> &str;
    fn read(&self, path: &str, limit: usize) -> CliResult<Vec<u8>>;
}

pub(super) struct CommandTransport;

impl Transport for CommandTransport {
    fn https(&self, url: &str, limit: usize) -> CliResult<Vec<u8>> {
        command_bytes(
            Command::new("curl")
                .args([
                    "--disable",
                    "--fail",
                    "--silent",
                    "--show-error",
                    "--globoff",
                ])
                .args(["--proto", "=https", "--location", "--max-redirs", "0"])
                .args([
                    "--connect-timeout",
                    "15",
                    "--max-time",
                    "120",
                    "--max-filesize",
                ])
                .arg(limit.to_string())
                .args(["--", url]),
            limit,
            "HTTPS registry download",
        )
    }

    fn git(&self, url: &str, revision: &str) -> CliResult<Box<dyn GitSnapshot>> {
        let directory = tempfile::Builder::new()
            .prefix("fret-registry-")
            .tempdir()?;
        git_status(git_in(directory.path()).args(["init", "--quiet", "--bare", "--template="]))?;
        git_status(git_in(directory.path()).args([
            "fetch",
            "--quiet",
            "--depth=1",
            "--no-tags",
            "--no-recurse-submodules",
            "--no-auto-maintenance",
            "--",
            url,
            revision,
        ]))?;
        let commit = command_bytes(
            git_in(directory.path()).args(["rev-parse", "--verify", "FETCH_HEAD^{commit}"]),
            128,
            "Git registry revision",
        )?;
        let commit = std::str::from_utf8(&commit)?.trim();
        if !matches!(commit.len(), 40 | 64) || !commit.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err("Git did not resolve a registry commit".into());
        }
        Ok(Box::new(GitRepository {
            directory,
            commit: commit.into(),
        }))
    }
}

fn git_in(directory: &Path) -> Command {
    let mut git = Command::new("git");
    git.arg("-C").arg(directory).args([
        "--literal-pathspecs",
        "-c",
        "protocol.allow=never",
        "-c",
        "protocol.https.allow=always",
        "-c",
        "http.followRedirects=false",
        "-c",
        "http.lowSpeedLimit=1",
        "-c",
        "http.lowSpeedTime=30",
    ]);
    for name in [
        "GIT_DIR",
        "GIT_COMMON_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_CONFIG",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_PARAMETERS",
        "GIT_NAMESPACE",
        "GIT_ALLOW_PROTOCOL",
        "GIT_SSL_NO_VERIFY",
        "GIT_ASKPASS",
        "SSH_ASKPASS",
    ] {
        git.env_remove(name);
    }
    git.env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        );
    git
}

fn git_status(command: &mut Command) -> CliResult<()> {
    let status = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status()
        .map_err(|error| format!("could not start Git registry transport: {error}"))?;
    if !status.success() {
        return Err(format!("Git registry transport failed with {status}").into());
    }
    Ok(())
}

struct GitRepository {
    directory: TempDir,
    commit: String,
}

impl GitSnapshot for GitRepository {
    fn commit(&self) -> &str {
        &self.commit
    }

    fn read(&self, path: &str, limit: usize) -> CliResult<Vec<u8>> {
        let entry = command_bytes(
            git_in(self.directory.path()).args([
                "ls-tree",
                "-z",
                "--full-tree",
                &self.commit,
                "--",
                path,
            ]),
            path.len() + 128,
            "Git registry tree entry",
        )?;
        let entry = std::str::from_utf8(&entry)?;
        let blob = entry
            .split_once('\t')
            .filter(|(_, name)| name.strip_suffix('\0') == Some(path))
            .and_then(|(meta, _)| {
                meta.strip_prefix("100644 blob ")
                    .or_else(|| meta.strip_prefix("100755 blob "))
            })
            .ok_or_else(|| format!("expected a regular Git registry file at {path:?}"))?;
        command_bytes(
            git_in(self.directory.path()).args(["cat-file", "blob", blob]),
            limit,
            path,
        )
    }
}

fn command_bytes(command: &mut Command, limit: usize, label: &str) -> CliResult<Vec<u8>> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|error| format!("could not start {label}: {error}"))?;
    let reader = child.stdout.take().expect("child has piped stdout");
    let result = read_bounded(reader, limit, label);
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    let bytes = result?;
    if status.success() {
        Ok(bytes)
    } else {
        Err(format!("{label} failed with {status}").into())
    }
}
