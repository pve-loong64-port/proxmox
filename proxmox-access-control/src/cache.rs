use std::path::Path;
use std::sync::{Arc, RwLock};

use anyhow::{Error, bail};

struct CacheEntry<T> {
    data: Option<Arc<T>>,
    last_mtime: i64,
    last_mtime_nsec: i64,
}

/// Process-local cache for a parsed configuration file.
pub(crate) struct FileCache<T> {
    entry: RwLock<CacheEntry<T>>,
}

impl<T> FileCache<T> {
    pub(crate) const fn new() -> Self {
        Self {
            entry: RwLock::new(CacheEntry {
                data: None,
                last_mtime: 0,
                last_mtime_nsec: 0,
            }),
        }
    }

    pub(crate) fn get<F>(&self, path: &Path, load: F) -> Result<Arc<T>, Error>
    where
        F: FnOnce() -> Result<T, Error>,
    {
        let stat = match nix::sys::stat::stat(path) {
            Ok(stat) => Some(stat),
            Err(nix::errno::Errno::ENOENT) => None,
            Err(err) => bail!("unable to stat '{}' - {err}", path.display()),
        };

        {
            // limit scope
            let cache = self.entry.read().unwrap();
            if let Some(ref config) = cache.data {
                if let Some(stat) = stat {
                    if stat.st_mtime == cache.last_mtime
                        && stat.st_mtime_nsec == cache.last_mtime_nsec
                    {
                        return Ok(config.clone());
                    }
                } else if cache.last_mtime == 0 && cache.last_mtime_nsec == 0 {
                    return Ok(config.clone());
                }
            }
        }

        let config = Arc::new(load()?);

        let mut cache = self.entry.write().unwrap();
        if let Some(stat) = stat {
            cache.last_mtime = stat.st_mtime;
            cache.last_mtime_nsec = stat.st_mtime_nsec;
        }
        cache.data = Some(config.clone());

        Ok(config)
    }
}
