//! The browser's profile boundary. Only a persistent run gets a path.

use std::path::{Path, PathBuf};

/// Whether this run can open a browser profile on disk.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ProfileMode {
    /// Read and write the profile in this directory.
    Persistent(PathBuf),
    /// Use only in-memory browser state.
    #[default]
    Ephemeral,
}

impl ProfileMode {
    /// Resolve the regular profile once, at startup. Without a usable path the
    /// browser still works, but has nowhere to keep what this run does.
    pub fn persistent() -> Self {
        if let Some(directory) = std::env::var_os("OTLYRA_CONFIG_DIR") {
            return Self::Persistent(PathBuf::from(directory));
        }
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let base = if cfg!(target_os = "macos") {
            home.map(|home| home.join("Library").join("Application Support"))
        } else if cfg!(target_os = "windows") {
            std::env::var_os("APPDATA").map(PathBuf::from)
        } else {
            std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .or_else(|| home.map(|home| home.join(".config")))
        };
        base.map_or(Self::Ephemeral, |base| {
            Self::Persistent(base.join("Otlyra"))
        })
    }

    /// No path to read or write in an ephemeral run, even if a profile exists.
    pub fn directory(&self) -> Option<&Path> {
        match self {
            Self::Persistent(directory) => Some(directory),
            Self::Ephemeral => None,
        }
    }
}
