//! The working directory for user preferences: `~/.config/isma-ui-rs` on
//! Linux. The Avalonia reference keeps `~/.config/isma/preferences.json`;
//! this app writes its own directory so the two never clobber each other.

use std::path::PathBuf;

pub fn preferences_path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("isma-ui-rs").join("preferences.json")
}
