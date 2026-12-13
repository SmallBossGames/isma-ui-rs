//! Test helpers shared across the domain crate's unit tests: unique temp
//! directories and fake CLI tool scripts (the reference tests fake the CLIs
//! the same way, without a JVM).

use std::path::PathBuf;

/// A fresh unique temporary directory for one test.
pub fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "isma-{}-{}",
        tag,
        crate::external::launcher::unique_id()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

/// Writes an executable bash script into a fresh temp dir and returns its
/// path.
pub fn write_script(tag: impl AsRef<str>, name: &str, body: &str) -> PathBuf {
    let dir = temp_dir(tag.as_ref());
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/bash\n{body}")).expect("write script");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("chmod script");
    }
    path
}
