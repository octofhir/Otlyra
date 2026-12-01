//! An OS-bound save destination, granted by the launcher and not by a client.

use std::io;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::io::Write;
#[cfg(unix)]
use std::sync::Arc;
#[cfg(unix)]
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(unix)]
use rustix::fs::{self, AtFlags, Mode, OFlags};

/// An existing directory explicitly designated when the socket starts.
///
/// The protocol's path is only a comparison, never a path for writing. Every
/// operation on an attachment uses one open directory descriptor. Replacing
/// its original pathname cannot redirect any operation into the replacement.
#[derive(Clone)]
pub(crate) struct AutomationDirectory {
    path: PathBuf,
    #[cfg(unix)]
    configured: PathBuf,
    #[cfg(unix)]
    directory: Arc<rustix::fd::OwnedFd>,
}

impl AutomationDirectory {
    /// There is deliberately no platform download directory or mkdir fallback.
    pub(crate) fn from_environment() -> Option<Self> {
        Self::open(Path::new(&std::env::var_os("OTLYRA_DOWNLOAD_DIR")?)).ok()
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    #[cfg(unix)]
    pub(crate) fn open(configured: &Path) -> io::Result<Self> {
        if !configured.is_absolute() {
            return Err(io::Error::other("download directory must be absolute"));
        }
        let path = configured.canonicalize()?;
        let directory = fs::open(
            &path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        let result = Self {
            path,
            configured: configured.to_owned(),
            directory: Arc::new(directory),
        };
        result.verify_path()?;
        Ok(result)
    }

    #[cfg(not(unix))]
    pub(crate) fn open(_configured: &Path) -> io::Result<Self> {
        Err(io::Error::other(
            "descriptor-bound download writes are unavailable",
        ))
    }

    pub(crate) fn matches(&self, requested: &Path) -> bool {
        #[cfg(unix)]
        {
            // Accept the original absolute spelling (e.g. /var on macOS) and
            // its canonical spelling. Do not query arbitrary client paths.
            (requested == self.configured || requested == self.path)
                && self.verify_path().is_ok()
                && requested.canonicalize().is_ok_and(|path| path == self.path)
        }
        #[cfg(not(unix))]
        {
            let _ = requested;
            false
        }
    }

    pub(super) fn write(&self, filename: &str, bytes: &[u8]) -> Result<PathBuf, String> {
        #[cfg(unix)]
        {
            self.write_unix(filename, bytes)
                .map_err(|error| error.to_string())
        }
        #[cfg(not(unix))]
        {
            let _ = (filename, bytes);
            Err("descriptor-bound download writes are unavailable".to_owned())
        }
    }

    #[cfg(unix)]
    fn verify_path(&self) -> io::Result<()> {
        let pinned = fs::fstat(&*self.directory)?;
        let current = fs::statat(fs::CWD, &self.path, AtFlags::SYMLINK_NOFOLLOW)?;
        if (pinned.st_dev, pinned.st_ino) != (current.st_dev, current.st_ino) {
            return Err(io::Error::other("the trusted download directory changed"));
        }
        Ok(())
    }

    #[cfg(unix)]
    fn write_unix(&self, filename: &str, bytes: &[u8]) -> io::Result<PathBuf> {
        self.verify_path()?;
        let filename = super::safe_leaf(filename).unwrap_or_else(|| "download".to_owned());
        let root = &*self.directory;
        let (part, mut file) = self.stage()?;
        let result = (|| {
            file.write_all(bytes)?;
            file.sync_data()?;
            self.verify_path()?;
            let pinned = fs::fstat(&file)?;
            let named = fs::statat(root, &part, AtFlags::SYMLINK_NOFOLLOW)?;
            if (pinned.st_dev, pinned.st_ino) != (named.st_dev, named.st_ino) {
                return Err(io::Error::other("the staged download changed"));
            }
            for index in 0..=super::MOST_COLLISIONS {
                let name = super::indexed_name(&filename, index);
                // No replacement and no symlink traversal, including for a
                // dangling symlink or a concurrent save under the same name.
                match fs::linkat(root, &part, root, &name, AtFlags::empty()) {
                    Ok(()) => return Ok(self.path.join(name)),
                    Err(rustix::io::Errno::EXIST) => continue,
                    Err(error) => return Err(error.into()),
                }
            }
            Err(io::Error::other(
                "the download name and its numbered copies are taken",
            ))
        })();
        let _ = fs::unlinkat(root, &part, AtFlags::empty());
        result
    }

    #[cfg(unix)]
    fn stage(&self) -> io::Result<(String, std::fs::File)> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        for _ in 0..=super::MOST_COLLISIONS {
            let serial = NEXT.fetch_add(1, Ordering::Relaxed);
            let name = format!(
                ".otlyra-{}-{serial}{}",
                std::process::id(),
                super::PART_SUFFIX
            );
            match fs::openat(
                &*self.directory,
                &name,
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            ) {
                Ok(fd) => return Ok((name, fd.into())),
                Err(rustix::io::Errno::EXIST) => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Err(io::Error::other(
            "no staging name is available for this download",
        ))
    }
}
