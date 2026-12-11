use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use fret_data::asset::{AssetBytes, AssetProvider, AssetStatus, AssetUri};

use super::{MANIFEST_FILENAME, ProjectCompilation, ProjectFiles, compile_project};

/// The compiler filesystem projection of host-provided embedded packages.
#[derive(Debug)]
pub struct EmbeddedPackages {
    parent: PathBuf,
    assets: BTreeMap<PathBuf, (AssetUri, AssetBytes, String)>,
    children: BTreeMap<PathBuf, BTreeSet<String>>,
}

impl EmbeddedPackages {
    /// Place embedded libraries at the compiler's normal version lookup paths.
    pub fn new<'a>(
        parent: &Path,
        provider: &mut dyn AssetProvider,
        paths: impl IntoIterator<Item = &'a str>,
    ) -> Result<Self, String> {
        let mut assets = BTreeMap::new();
        let mut children = BTreeMap::<PathBuf, BTreeSet<String>>::new();
        for name in paths {
            let uri = provider
                .package_roots()
                .resolve(name)
                .map_err(|error| error.to_string())?;
            let package = uri
                .package_id()
                .ok_or_else(|| format!("{uri}: expected a package asset"))?;
            let base = parent.join(package);
            let AssetStatus::Ready { mut bytes, .. } = provider.fetch(name) else {
                return Err(format!("{uri}: missing embedded asset"));
            };
            let origin = format!("embedded:{uri}:{}", crate::sha256(bytes.as_ref()));
            if uri.rel_path() == MANIFEST_FILENAME {
                let mut manifest: toml::Table = parse_table(&uri, bytes.as_ref())?;
                if let Some(dependencies) = manifest
                    .get_mut("dependencies")
                    .and_then(toml::Value::as_table_mut)
                {
                    for (id, dependency) in dependencies {
                        if let Some(spec) = dependency.as_table_mut()
                            && spec.contains_key("path")
                        {
                            let mut from = package.split('/').peekable();
                            let mut to = id.split('/').peekable();
                            while from.peek().is_some() && from.peek() == to.peek() {
                                from.next();
                                to.next();
                            }
                            let relative =
                                "../".repeat(from.count()) + &to.collect::<Vec<_>>().join("/");
                            spec.insert("path".into(), relative.into());
                        }
                    }
                }
                bytes = AssetBytes::Shared(
                    toml::to_string(&manifest)
                        .map_err(|error| format!("{uri}: {error}"))?
                        .into_bytes()
                        .into(),
                );
            }
            let path = base.join(uri.rel_path());
            for path in path.ancestors().take_while(|path| *path != parent) {
                if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
                    children
                        .entry(parent.to_owned())
                        .or_default()
                        .insert(name.to_string_lossy().into_owned());
                }
            }
            assets.insert(path, (uri, bytes, origin));
        }
        Ok(Self {
            parent: parent.to_owned(),
            assets,
            children,
        })
    }

    pub fn read(&self, file: &Path) -> Option<Vec<u8>> {
        Some(self.assets.get(file)?.1.as_ref().to_vec())
    }

    pub fn list(&self, path: &Path) -> impl Iterator<Item = &String> {
        self.children.get(path).into_iter().flatten()
    }

    pub fn uri(&self, file: &Path) -> Option<&AssetUri> {
        Some(&self.assets.get(file)?.0)
    }

    pub fn origin(&self, file: &Path) -> Option<&str> {
        Some(&self.assets.get(file)?.2)
    }

    /// Compiles a specific source (or its public facade) as the entry of a preview App.
    pub fn compile_entry(
        &self,
        uri: &AssetUri,
        overlay: impl Fn(&AssetUri) -> Option<Vec<u8>>,
    ) -> Result<Option<ProjectCompilation>, String> {
        let Some(id) = uri.package_id() else {
            return Ok(None);
        };
        let root = self.parent.join(id);
        let path = root.join(MANIFEST_FILENAME);
        let Some(bytes) = self.read(&path) else {
            return Ok(None);
        };
        let mut manifest: toml::Table = parse_table(uri, &bytes)?;
        let entry = if uri.rel_path().starts_with("src/")
            && self.assets.contains_key(&root.join(uri.rel_path()))
        {
            uri.rel_path()
        } else {
            let key = if uri.rel_path().is_empty() {
                ".".to_owned()
            } else {
                format!("./{}", uri.rel_path())
            };
            let Some(entry) = manifest
                .get("exports")
                .and_then(toml::Value::as_table)
                .and_then(|exports| exports.get(&key))
                .and_then(toml::Value::as_str)
            else {
                return Ok(None);
            };
            entry
        }
        .to_owned();
        let Some(package) = manifest
            .get_mut("package")
            .and_then(toml::Value::as_table_mut)
        else {
            return Err(format!("{uri}: missing [package] in the embedded manifest"));
        };
        package.insert("role".into(), "app".into());
        package.insert("entry".into(), entry.clone().into());
        manifest.remove("exports");

        let replacement = toml::to_string(&manifest)
            .map_err(|error| format!("{uri}: {error}"))?
            .into_bytes();
        let entry = root.join(&entry);
        let fs = ProjectFiles::new(
            |file: &Path| {
                if file == path {
                    Some(replacement.clone())
                } else {
                    self.uri(file)
                        .and_then(&overlay)
                        .or_else(|| self.read(file))
                }
            },
            |directory: &Path| Some(self.list(directory).cloned().collect()),
            |_| false,
        );
        let mut project = compile_project(&fs, &root, |source| {
            if source == entry {
                return uri.to_string();
            }
            self.uri(source)
                .map_or_else(|| source.display().to_string(), ToString::to_string)
        });
        if let Some(project) = &mut project {
            let origins = project
                .input_files()
                .filter_map(|(file, _)| Some((file.clone(), self.origin(&file)?.to_owned())))
                .collect();
            project.set_input_origins(origins);
        }
        Ok(project)
    }
}

fn parse_table(uri: &AssetUri, bytes: &[u8]) -> Result<toml::Table, String> {
    let text = std::str::from_utf8(bytes).map_err(|error| format!("{uri}: {error}"))?;
    toml::from_str(text).map_err(|error| format!("{uri}: {error}"))
}
