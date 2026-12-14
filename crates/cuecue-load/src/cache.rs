//! A bounded cache of parsed files keyed by path, content and language version, shared across
//! loads (incremental evaluation layer 1).

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, Mutex, PoisonError};

use crate::instance::File;

/// Parsed files keyed by (path, content, language version). Unchanged files are not
/// re-parsed by later loads that share the cache. Thread-safe; cheap to share via `Arc`.
#[derive(Debug)]
pub struct ParseCache {
    capacity: usize,
    inner: Mutex<Inner>,
}

#[derive(Debug, Default)]
struct Inner {
    tick: u64,
    /// key hash → (file, last use).
    map: HashMap<u64, (Arc<File>, u64)>,
    hits: u64,
}

impl Default for ParseCache {
    fn default() -> Self {
        ParseCache::new(4096)
    }
}

pub(crate) fn key(path: &str, src: &str, version: Option<&str>) -> u64 {
    let mut h = DefaultHasher::new();
    (path, src, version).hash(&mut h);
    h.finish()
}

impl ParseCache {
    /// A cache holding at most `capacity` files. Zero disables retention.
    pub fn new(capacity: usize) -> ParseCache {
        ParseCache {
            capacity,
            inner: Mutex::default(),
        }
    }

    pub(crate) fn get(&self, path: &str, src: &str, version: Option<&str>) -> Option<Arc<File>> {
        let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        g.tick += 1;
        let tick = g.tick;
        let (f, used) = g.map.get_mut(&key(path, src, version))?;
        // The hash is only an index: confirm the hit.
        if f.path != path || f.src != src || f.language_version.as_deref() != version {
            return None;
        }
        *used = tick;
        let f = Arc::clone(f);
        g.hits += 1;
        Some(f)
    }

    pub(crate) fn insert(&self, file: &Arc<File>) {
        if self.capacity == 0 {
            return;
        }
        let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if g.map.len() >= self.capacity {
            // ponytail: O(n) LRU scan per eviction; fine for thousands of files, use an
            // intrusive list if caches grow much larger.
            if let Some(&k) = g
                .map
                .iter()
                .min_by_key(|(_, (_, used))| *used)
                .map(|(k, _)| k)
            {
                g.map.remove(&k);
            }
        }
        g.tick += 1;
        let tick = g.tick;
        let k = key(&file.path, &file.src, file.language_version.as_deref());
        g.map.insert(k, (Arc::clone(file), tick));
    }

    /// Number of cached files.
    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .map
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Lookups answered from the cache so far.
    pub fn hits(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .hits
    }

    /// Drops every entry.
    pub fn clear(&self) {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .map
            .clear();
    }
}
