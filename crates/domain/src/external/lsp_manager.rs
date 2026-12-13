//! The `isma-lsp` process manager (Kotlin `Lsp/LspProcessManager.cs`):
//! resolves the script path, starts the server once and hands out the shared
//! transport.

use std::{
    io,
    sync::{Arc, Mutex},
};

use super::launcher::{CliLauncher, ToolConfigError};
use super::lsp_transport::{LspTransport, ProcessTransport};

pub struct LspProcessManager {
    launcher: CliLauncher,
    transport: Mutex<Option<Arc<dyn LspTransport>>>,
}

impl LspProcessManager {
    /// Resolves the script from `ISMA_LSP_SCRIPT`.
    pub fn from_env() -> Result<Self, ToolConfigError> {
        Ok(Self::new(CliLauncher::lsp()?))
    }

    pub fn new(launcher: CliLauncher) -> Self {
        Self {
            launcher,
            transport: Mutex::new(None),
        }
    }

    pub fn launcher(&self) -> &CliLauncher {
        &self.launcher
    }

    /// Starts the server once; later calls return the shared transport.
    pub fn start(&self) -> io::Result<Arc<dyn LspTransport>> {
        let mut transport = self.transport.lock().expect("transport lock");
        if let Some(existing) = transport.as_ref() {
            return Ok(existing.clone());
        }
        if !self.launcher.path().exists() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("LSP script not found: {}", self.launcher.path().display()),
            ));
        }
        let started = Arc::new(ProcessTransport::spawn(self.launcher.path())?);
        *transport = Some(started.clone());
        Ok(started)
    }

    /// Closes the shared transport, if started.
    pub fn stop(&self) {
        if let Some(transport) = self.transport.lock().expect("transport lock").take() {
            transport.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::external::launcher::unique_id;
    use std::{fs, os::unix::fs::PermissionsExt};

    #[test]
    fn start_is_idempotent_and_missing_script_fails() {
        let dir = std::env::temp_dir().join(format!("isma-lsp-manager-{}", unique_id()));
        fs::create_dir_all(&dir).unwrap();
        let script = dir.join("isma-lsp");
        fs::write(&script, "#!/bin/sh\nsleep 30\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let manager = LspProcessManager::new(CliLauncher::with_path("isma-lsp", &script));
        let first = manager.start().unwrap();
        let second = manager.start().unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        manager.stop();

        let missing = LspProcessManager::new(CliLauncher::with_path("isma-lsp", dir.join("gone")));
        assert!(matches!(
            missing.start(),
            Err(error) if error.kind() == io::ErrorKind::NotFound
        ));

        fs::remove_file(&script).ok();
        fs::remove_dir(&dir).ok();
    }
}
