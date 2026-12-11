use std::{
    fs::{self, File},
    io::{self, BufReader, BufWriter, Write as _},
    path::PathBuf,
};

use fret_tooling::{
    registry_lock::{read_package_mappings, read_projection_hashes},
    sha256,
    upgrade::{UpgradeReceipt, UpgradeState},
};
use tempfile::NamedTempFile;

use crate::{CliResult, add::UPGRADE_STORE, files::PinnedDirectory};

pub(super) struct Location<'a> {
    workspace: &'a PinnedDirectory,
    directory: PinnedDirectory,
    path: PathBuf,
    prefix: String,
}

impl<'a> Location<'a> {
    pub(super) fn new(
        workspace: &'a PinnedDirectory,
        package: &str,
        lock: &[u8],
    ) -> CliResult<Self> {
        workspace.verify()?;
        let path = workspace.path().join(UPGRADE_STORE);
        let directory = PinnedDirectory::new(&path)?;
        if directory.path() != path {
            return Err("the upgrade store must not be a path alias".into());
        }
        let mappings = read_package_mappings(lock)?;
        let projections = read_projection_hashes(lock)?;
        let generation = serde_json::to_vec(&(
            mappings
                .get(package)
                .ok_or("missing installed package generation")?,
            projections
                .get(package)
                .ok_or("missing installed package projection")?,
        ))?;
        let prefix = format!("receipt-{}", sha256(package.as_bytes()));
        let path = directory
            .path()
            .join(format!("{prefix}-{}.json", sha256(&generation)));
        Ok(Self {
            workspace,
            directory,
            path,
            prefix,
        })
    }

    pub(super) fn read(&self, current: &UpgradeState) -> CliResult<UpgradeReceipt> {
        if let Some(receipt) = self.read_at(&self.path)? {
            return Ok(receipt);
        }
        // A completed rollback points back to the old generation. Keep repeat
        // rollback idempotent without treating an inactive receipt as current.
        let prefix = format!("{}-", self.prefix);
        for entry in fs::read_dir(self.directory.path())? {
            let entry = entry?;
            if entry
                .file_name()
                .to_str()
                .and_then(|name| name.strip_prefix(&prefix))
                .and_then(|name| name.strip_suffix(".json"))
                .is_some_and(fret_tooling::registry_lock::valid_sha256)
                && let Some(receipt) = self.read_at(&entry.path())?
                && receipt.is_restored(current)
            {
                return Ok(receipt);
            }
        }
        self.read_at(&self.directory.path().join(format!("{}.json", self.prefix)))?
            .ok_or_else(|| "no upgrade receipt for this import".into())
    }

    fn read_at(&self, path: &std::path::Path) -> CliResult<Option<UpgradeReceipt>> {
        if !self.exists(path)? {
            return Ok(None);
        }
        let receipt = serde_json::from_reader(BufReader::new(File::open(path)?))?;
        if !self.exists(path)? {
            return Err("the upgrade receipt changed while reading it".into());
        }
        Ok(Some(receipt))
    }

    pub(super) fn stage(&self) -> CliResult<NamedTempFile> {
        self.exists(&self.path)?;
        Ok(NamedTempFile::new_in(self.directory.path())?)
    }

    pub(super) fn save(
        &self,
        mut pending: NamedTempFile,
        receipt: &UpgradeReceipt,
    ) -> CliResult<()> {
        {
            let mut writer = BufWriter::new(pending.as_file_mut());
            serde_json::to_writer(&mut writer, receipt)?;
            writer.flush()?;
        }
        pending.as_file().sync_all()?;
        self.exists(&self.path)?;
        pending.persist(&self.path)?;
        crate::transaction::sync_dir(self.directory.path())?;
        Ok(())
    }

    fn exists(&self, path: &std::path::Path) -> CliResult<bool> {
        self.workspace.verify()?;
        self.directory.verify()?;
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        if !metadata.is_file() || path.canonicalize()? != path {
            return Err("the upgrade receipt must be a regular, in-scope file".into());
        }
        Ok(true)
    }
}
