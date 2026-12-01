use std::fs;
use std::io::{ErrorKind, Read};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::{Arc, RwLock};

use anyhow::{Error, bail, format_err};

/// File metadata used to detect changes to a cached configuration file.
///
/// Keying on device, inode, size, and mtime (or file absence) detects atomic replacements even
/// within a single coarse filesystem timestamp tick, as well as deletions and size changes.
/// Equal-length in-place edits with a preserved mtime or inode reuse across unobserved
/// replacements are not distinguishable from metadata alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileStamp {
    Missing,
    Present {
        dev: u64,
        ino: u64,
        size: u64,
        mtime: i64,
        mtime_nsec: i64,
    },
}

impl FileStamp {
    fn from_metadata(meta: &fs::Metadata) -> Self {
        Self::Present {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.len(),
            mtime: meta.mtime(),
            mtime_nsec: meta.mtime_nsec(),
        }
    }

    fn read_path(path: &Path) -> Result<Self, Error> {
        match fs::metadata(path) {
            Ok(meta) => Ok(Self::from_metadata(&meta)),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(Self::Missing),
            Err(err) => bail!("unable to stat '{}' - {err}", path.display()),
        }
    }
}

/// Process-local cache for a parsed configuration file, validated against its [`FileStamp`].
pub(crate) struct FileCache<T> {
    entry: RwLock<Option<(FileStamp, Arc<T>)>>,
}

impl<T> FileCache<T> {
    pub(crate) const fn new() -> Self {
        Self {
            entry: RwLock::new(None),
        }
    }

    /// Return the cached value if `path` still has the same [`FileStamp`], otherwise open and read
    /// `path`, bind the stamp directly to the opened file descriptor (or `Missing` on `ENOENT`),
    /// and parse its contents with `parse`.
    pub(crate) fn get<F>(&self, path: &Path, parse: F) -> Result<Arc<T>, Error>
    where
        F: FnOnce(&str) -> Result<T, Error>,
    {
        self.get_with_read(
            path,
            |file| {
                let mut content = String::new();
                file.read_to_string(&mut content)
                    .map_err(|err| format_err!("unable to read '{}' - {err}", path.display()))?;
                Ok(content)
            },
            parse,
        )
    }

    fn get_with_read<R, F>(&self, path: &Path, read_fd: R, parse: F) -> Result<Arc<T>, Error>
    where
        R: FnOnce(&mut fs::File) -> Result<String, Error>,
        F: FnOnce(&str) -> Result<T, Error>,
    {
        let current = FileStamp::read_path(path)?;
        {
            let cache = self.entry.read().unwrap();
            if let Some((stamp, data)) = cache.as_ref()
                && *stamp == current
            {
                return Ok(Arc::clone(data));
            }
        }

        // Derive the stamp from the open descriptor itself so Missing can never be paired with
        // content read from a briefly present file, and present content always carries the stamp
        // of the exact inode it was read from.
        let (stamp, content, cacheable) =
            match fs::File::open(path) {
                Ok(mut file) => {
                    let before = FileStamp::from_metadata(&file.metadata().map_err(|err| {
                        format_err!("unable to stat '{}' - {err}", path.display())
                    })?);
                    let content = read_fd(&mut file)?;
                    let after = FileStamp::from_metadata(&file.metadata().map_err(|err| {
                        format_err!("unable to stat '{}' - {err}", path.display())
                    })?);
                    (before, content, before == after)
                }
                Err(err) if err.kind() == ErrorKind::NotFound => {
                    (FileStamp::Missing, String::new(), true)
                }
                Err(err) => bail!("unable to read '{}' - {err}", path.display()),
            };

        let data = Arc::new(parse(&content)?);

        if cacheable {
            *self.entry.write().unwrap() = Some((stamp, Arc::clone(&data)));
        }

        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::SystemTime;

    use super::*;

    fn replace_with_mtime(path: &Path, content: &str, mtime: SystemTime) -> Result<(), Error> {
        let tmp = path.with_extension("tmp");
        fs::write(&tmp, content)?;
        fs::File::options()
            .write(true)
            .open(&tmp)?
            .set_modified(mtime)?;
        fs::rename(&tmp, path)?;
        assert_eq!(fs::metadata(path)?.modified()?, mtime);
        Ok(())
    }

    #[test]
    fn reloads_on_atomic_replace_with_same_mtime_and_size() -> Result<(), Error> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("test.cfg");
        let cache = FileCache::<String>::new();
        let loads = AtomicUsize::new(0);
        let read = || {
            cache.get(&path, |raw| {
                loads.fetch_add(1, Ordering::SeqCst);
                Ok(raw.to_owned())
            })
        };

        fs::write(&path, "rev-1")?;
        let mtime = fs::metadata(&path)?.modified()?;
        assert_eq!(read()?.as_str(), "rev-1");
        assert_eq!(read()?.as_str(), "rev-1");
        assert_eq!(loads.load(Ordering::SeqCst), 1);

        // Atomic replacement with the exact same mtime and byte length gets a new inode.
        replace_with_mtime(&path, "rev-2", mtime)?;
        assert_eq!(read()?.as_str(), "rev-2");
        assert_eq!(loads.load(Ordering::SeqCst), 2);
        assert_eq!(read()?.as_str(), "rev-2");
        assert_eq!(loads.load(Ordering::SeqCst), 2);

        // In-place overwrite with different length and restored mtime also invalidates.
        fs::write(&path, "rev-3-longer")?;
        fs::File::options()
            .write(true)
            .open(&path)?
            .set_modified(mtime)?;
        assert_eq!(read()?.as_str(), "rev-3-longer");
        assert_eq!(loads.load(Ordering::SeqCst), 3);

        // Removing the file clears cached contents and caches the Missing state.
        fs::remove_file(&path)?;
        assert_eq!(read()?.as_str(), "");
        assert_eq!(loads.load(Ordering::SeqCst), 4);
        assert_eq!(read()?.as_str(), "");
        assert_eq!(loads.load(Ordering::SeqCst), 4);

        // Recreating with the original mtime reloads again instead of matching a stale stamp.
        replace_with_mtime(&path, "rev-4", mtime)?;
        assert_eq!(read()?.as_str(), "rev-4");
        assert_eq!(loads.load(Ordering::SeqCst), 5);
        Ok(())
    }

    #[test]
    fn absent_path_cannot_retain_present_file_data() -> Result<(), Error> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("test.cfg");
        let cache = FileCache::<String>::new();
        fs::write(&path, "ephemeral-grant")?;

        // Remove the path after File::open succeeds (during parse). The cached stamp must come
        // from the opened descriptor (Present), never Missing, so the subsequent lookup on the
        // absent path misses and returns empty data.
        let first = cache.get(&path, |raw| {
            fs::remove_file(&path)?;
            Ok(raw.to_owned())
        })?;
        assert_eq!(first.as_str(), "ephemeral-grant");
        assert!(matches!(
            cache.entry.read().unwrap().as_ref().map(|(s, _)| *s),
            Some(FileStamp::Present { .. })
        ));

        let after_remove = cache.get(&path, |raw| Ok(raw.to_owned()))?;
        assert_eq!(after_remove.as_str(), "");
        assert_eq!(
            cache.entry.read().unwrap().as_ref().map(|(s, _)| *s),
            Some(FileStamp::Missing)
        );
        Ok(())
    }

    #[test]
    fn skips_caching_when_file_changes_in_place_during_read() -> Result<(), Error> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("test.cfg");
        let cache = FileCache::<String>::new();
        fs::write(&path, "first")?;

        // Modify the opened file in place while reading so fstat differs before and after read.
        let loaded = cache.get_with_read(
            &path,
            |file| {
                let mut content = String::new();
                file.read_to_string(&mut content)?;
                fs::write(&path, "second-longer")?;
                Ok(content)
            },
            |raw| Ok(raw.to_owned()),
        )?;
        assert_eq!(loaded.as_str(), "first");
        assert!(cache.entry.read().unwrap().is_none());

        let next = cache.get(&path, |raw| Ok(raw.to_owned()))?;
        assert_eq!(next.as_str(), "second-longer");
        assert!(cache.entry.read().unwrap().is_some());
        Ok(())
    }
}
