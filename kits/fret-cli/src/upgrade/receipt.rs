use std::{
    fs::{self, File},
    io::{self, BufReader, BufWriter, Write as _},
    path::PathBuf,
};

use fret_tooling::{sha256, upgrade::UpgradeReceipt};
use tempfile::NamedTempFile;

use crate::{CliResult, add::UPGRADE_STORE, files::PinnedDirectory};

pub(super) struct Location<'a> {
    workspace: &'a PinnedDirectory,
    directory: PinnedDirectory,
    path: PathBuf,
}

impl<'a> Location<'a> {
    pub(super) fn new(workspace: &'a PinnedDirectory, package: &str) -> CliResult<Self> {
        workspace.verify()?;
        let path = workspace.path().join(UPGRADE_STORE);
        let directory = PinnedDirectory::new(&path)?;
        if directory.path() != path {
            return Err("the upgrade store must not be a path alias".into());
        }
        let path = directory
            .path()
            .join(format!("receipt-{}.json", sha256(package.as_bytes())));
        Ok(Self {
            workspace,
            directory,
            path,
        })
    }

    pub(super) fn read(&self) -> CliResult<UpgradeReceipt> {
        if !self.exists()? {
            return Err("no upgrade receipt for this import".into());
        }
        let receipt = serde_json::from_reader(BufReader::new(File::open(&self.path)?))?;
        self.exists()?;
        Ok(receipt)
    }

    pub(super) fn stage(&self) -> CliResult<NamedTempFile> {
        self.exists()?;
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
        self.exists()?;
        pending.persist(&self.path)?;
        Ok(())
    }

    fn exists(&self) -> CliResult<bool> {
        self.workspace.verify()?;
        self.directory.verify()?;
        let metadata = match fs::symlink_metadata(&self.path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        if !metadata.is_file() || self.path.canonicalize()? != self.path {
            return Err("the upgrade receipt must be a regular, in-scope file".into());
        }
        Ok(true)
    }
}
