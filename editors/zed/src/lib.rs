#![forbid(unsafe_code)]

use zed_extension_api::{self as zed, settings::LspSettings};

const SERVER: &str = "fret-lsp";

struct FretExtension;

impl zed::Extension for FretExtension {
    fn new() -> Self {
        Self
    }

    fn language_server_command(
        &mut self,
        _language_server_id: &zed::LanguageServerId,
        worktree: &zed::Worktree,
    ) -> zed::Result<zed::Command> {
        let binary = LspSettings::for_worktree(SERVER, worktree)
            .unwrap_or_default()
            .binary;
        let command = binary
            .as_ref()
            .and_then(|binary| binary.path.clone())
            .filter(|path| !path.is_empty())
            .or_else(|| worktree.which(SERVER))
            .ok_or_else(|| "Install fret-lsp on PATH or set lsp.fret-lsp.binary.path".to_owned())?;
        let mut env = worktree.shell_env();
        let args = binary.map_or_else(Vec::new, |binary| {
            env.extend(binary.env.into_iter().flatten());
            binary.arguments.unwrap_or_default()
        });

        Ok(zed::Command { command, args, env })
    }
}

zed::register_extension!(FretExtension);
