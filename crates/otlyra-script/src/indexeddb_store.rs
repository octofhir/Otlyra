//! Browser-owned IndexedDB snapshots.
//!
//! The script binding owns the structured-clone format and database semantics.
//! The store only shares bounded, opaque snapshots across documents of one
//! origin and atomically accepts a commit against the version it read. Each
//! browser instance owns its own store; neither ordinary nor temporary stores
//! persist IndexedDB to disk yet.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, MutexGuard};

const MAX_DATABASES: usize = 1024;
const MAX_DATABASES_PER_ORIGIN: usize = 32;
const MAX_DATABASE_BYTES: usize = 4 * 1024 * 1024;
const MAX_ORIGIN_BYTES: usize = 16 * 1024 * 1024;
const MAX_STORE_BYTES: usize = 64 * 1024 * 1024;
const MAX_ORIGIN_KEY_BYTES: usize = 512;
const MAX_NAME_BYTES: usize = 1024;
const MAX_TOMBSTONES: usize = 2048;

/// A commit the backing store could not accept.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum IndexedDbError {
    /// There is no canonical, non-opaque HTTP(S) origin for the caller.
    #[error("IndexedDB requires an HTTP(S) origin")]
    InvalidOrigin,
    /// A snapshot or database count would exceed the storage limits.
    #[error("IndexedDB exceeded its storage quota")]
    QuotaExceeded,
    /// No new revision can be assigned without reusing an old revision.
    #[error("IndexedDB could not assign a new revision")]
    RevisionExhausted,
}

struct Record {
    revision: u64,
    snapshot: Option<String>,
}

#[derive(Default)]
struct Origin {
    records: HashMap<String, Record>,
    databases: usize,
    bytes: usize,
}

#[derive(Default)]
struct State {
    revision: u64,
    /// An absent key without an explicit tombstone shares this fence. It
    /// advances when tombstones are discarded so their old checks cannot win.
    missing_revision: u64,
    origins: HashMap<String, Origin>,
    tombstones: BTreeMap<u64, (String, String)>,
    databases: usize,
    bytes: usize,
}

impl State {
    fn advance(&mut self) -> Result<u64, IndexedDbError> {
        self.revision = self
            .revision
            .checked_add(1)
            .ok_or(IndexedDbError::RevisionExhausted)?;
        Ok(self.revision)
    }

    fn record(&self, origin: &str, name: &str) -> Option<&Record> {
        self.origins.get(origin)?.records.get(name)
    }

    fn remember_deletion(&mut self, origin: &str, name: &str, revision: u64) {
        self.tombstones
            .insert(revision, (origin.to_owned(), name.to_owned()));
        if self.tombstones.len() <= MAX_TOMBSTONES {
            return;
        }
        let (_, (origin, name)) = self.tombstones.pop_first().expect("over quota");
        self.missing_revision = revision;
        let owner = self
            .origins
            .get_mut(&origin)
            .expect("tombstone has an origin");
        owner.records.remove(&name);
        if owner.records.is_empty() {
            self.origins.remove(&origin);
        }
    }
}

/// The IndexedDB data shared by one browser instance, partitioned by origin.
#[derive(Default)]
pub struct IndexedDbStore {
    state: Mutex<State>,
}

impl std::fmt::Debug for IndexedDbStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never put database names or contents in debug output.
        formatter
            .debug_struct("IndexedDbStore")
            .finish_non_exhaustive()
    }
}

fn valid_origin(origin: &str) -> bool {
    origin.len() <= MAX_ORIGIN_KEY_BYTES
        && url::Url::parse(origin).is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https") && url.origin().ascii_serialization() == origin
        })
}

impl IndexedDbStore {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Read a snapshot and the revision a commit must compare against. An
    /// absent database can still have a nonzero revision after a deletion.
    #[must_use]
    pub fn read(&self, origin: &str, name: &str) -> (u64, Option<String>) {
        if !valid_origin(origin) || name.len() > MAX_NAME_BYTES {
            return (0, None);
        }
        let state = self.state();
        state.record(origin, name).map_or_else(
            || (state.missing_revision, None),
            |record| (record.revision, record.snapshot.clone()),
        )
    }

    /// Commit `value`, or delete the database for `None`, only if `expected`
    /// still matches its current revision. `Ok(false)` is a conflict, not a
    /// quota error, and has no effect on the stored data.
    pub fn compare_and_swap(
        &self,
        origin: &str,
        name: &str,
        expected: u64,
        value: Option<String>,
    ) -> Result<bool, IndexedDbError> {
        if !valid_origin(origin) {
            return Err(IndexedDbError::InvalidOrigin);
        }
        if name.len() > MAX_NAME_BYTES {
            return Err(IndexedDbError::QuotaExceeded);
        }
        let mut state = self.state();
        let old = state.record(origin, name);
        let revision = old.map_or(state.missing_revision, |record| record.revision);
        if revision != expected {
            return Ok(false);
        }
        let old_size = old
            .and_then(|record| record.snapshot.as_ref())
            .map(String::len);
        let Some(snapshot) = value else {
            if let Some(size) = old_size {
                let revision = state.advance()?;
                let owner = state
                    .origins
                    .get_mut(origin)
                    .expect("database has an owner");
                owner.records.insert(
                    name.to_owned(),
                    Record {
                        revision,
                        snapshot: None,
                    },
                );
                owner.bytes -= size;
                owner.databases -= 1;
                state.databases -= 1;
                state.bytes -= size;
                state.remember_deletion(origin, name, revision);
            }
            return Ok(true);
        };

        let owner = state.origins.get(origin);
        let creates_database = old_size.is_none();
        let owner_bytes = owner.map_or(0, |owner| owner.bytes);
        let new_size = snapshot.len();
        if new_size > MAX_DATABASE_BYTES {
            return Err(IndexedDbError::QuotaExceeded);
        }
        let replaced_bytes = old_size.unwrap_or(0);
        let next_owner_bytes = owner_bytes - replaced_bytes + new_size;
        let next_bytes = state.bytes - replaced_bytes + new_size;
        if next_owner_bytes > MAX_ORIGIN_BYTES
            || next_bytes > MAX_STORE_BYTES
            || creates_database
                && (state.databases >= MAX_DATABASES
                    || owner.is_some_and(|owner| owner.databases >= MAX_DATABASES_PER_ORIGIN))
        {
            return Err(IndexedDbError::QuotaExceeded);
        }

        let tombstone = old
            .filter(|record| record.snapshot.is_none())
            .map(|record| record.revision);
        let revision = state.advance()?;
        if let Some(tombstone) = tombstone {
            state.tombstones.remove(&tombstone);
        }
        let owner = state.origins.entry(origin.to_owned()).or_default();
        owner.records.insert(
            name.to_owned(),
            Record {
                revision,
                snapshot: Some(snapshot),
            },
        );
        owner.bytes = next_owner_bytes;
        if creates_database {
            owner.databases += 1;
            state.databases += 1;
        }
        state.bytes = next_bytes;
        Ok(true)
    }

    /// The origin's live database names in sorted order.
    #[must_use]
    pub fn names(&self, origin: &str) -> Vec<String> {
        if !valid_origin(origin) {
            return Vec::new();
        }
        let state = self.state();
        let mut names: Vec<_> = state
            .origins
            .get(origin)
            .into_iter()
            .flat_map(|owner| &owner.records)
            .filter(|(_, record)| record.snapshot.is_some())
            .map(|(name, _)| name.clone())
            .collect();
        names.sort_unstable();
        names
    }

    /// The origins with at least one live database, in sorted order.
    #[must_use]
    pub fn origins(&self) -> Vec<String> {
        let mut origins: Vec<_> = self
            .state()
            .origins
            .iter()
            .filter(|(_, owner)| owner.databases != 0)
            .map(|(origin, _)| origin.clone())
            .collect();
        origins.sort_unstable();
        origins
    }

    /// Clear matching origins. This also invalidates commits based on the
    /// old versions of their databases, and forgets their deleted names.
    pub fn forget(&self, wanted: impl Fn(&str) -> bool) {
        let mut state = self.state();
        let origins: Vec<_> = state
            .origins
            .keys()
            .filter(|origin| wanted(origin))
            .cloned()
            .collect();
        if let Ok(revision) = state.advance() {
            // Untracked absence has no origin-specific record. A clear
            // conservatively fences old absent reads, not other live databases.
            state.missing_revision = revision;
        }
        for origin in origins {
            let owner = state
                .origins
                .remove(&origin)
                .expect("matched an existing origin");
            state.databases -= owner.databases;
            state.bytes -= owner.bytes;
            for record in owner
                .records
                .into_values()
                .filter(|record| record.snapshot.is_none())
            {
                state.tombstones.remove(&record.revision);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "https://a.test";
    const B: &str = "https://b.test";

    fn create(store: &IndexedDbStore, origin: &str, name: &str, value: &str) {
        let (revision, absent) = store.read(origin, name);
        assert!(absent.is_none());
        assert_eq!(
            store.compare_and_swap(origin, name, revision, Some(value.to_owned())),
            Ok(true)
        );
    }

    #[test]
    fn only_one_concurrent_commit_can_replace_the_same_revision() {
        let store = IndexedDbStore::default();
        create(&store, A, "db", "0");
        let ready = std::sync::Barrier::new(2);
        let commit = |value: &str| {
            let (revision, seen) = store.read(A, "db");
            assert_eq!(seen.as_deref(), Some("0"));
            ready.wait();
            store
                .compare_and_swap(A, "db", revision, Some(value.to_owned()))
                .unwrap()
        };
        let (one, two) = std::thread::scope(|scope| {
            let one = scope.spawn(|| commit("1"));
            let two = scope.spawn(|| commit("2"));
            (one.join().unwrap(), two.join().unwrap())
        });
        assert_ne!(one, two);
        assert_eq!(
            store.read(A, "db").1.as_deref(),
            Some(if one { "1" } else { "2" })
        );
    }

    #[test]
    fn stores_origins_and_database_names_are_independent() {
        let store = IndexedDbStore::default();
        let other_profile = IndexedDbStore::default();
        create(&store, A, "z", "1");
        create(&store, B, "z", "2");
        let pending_a = store.read(A, "z");
        let pending_b = store.read(B, "z");
        let pending_missing = store.read(A, "a");
        assert_eq!(pending_a.1.as_deref(), Some("1"));
        assert_eq!(pending_b.1.as_deref(), Some("2"));
        assert_eq!(other_profile.read(A, "z"), (0, None));

        assert_eq!(
            store.compare_and_swap(B, "z", pending_b.0, Some("3".into())),
            Ok(true)
        );
        assert_eq!(
            store.compare_and_swap(A, "a", pending_missing.0, Some("4".into())),
            Ok(true)
        );
        assert_eq!(
            store.compare_and_swap(A, "z", pending_a.0, Some("5".into())),
            Ok(true)
        );
        assert_eq!(store.names(A), ["a", "z"]);
        assert_eq!(store.names(B), ["z"]);
        assert_eq!(store.origins(), [A, B]);
    }

    #[test]
    fn opaque_and_noncanonical_keys_cannot_share_a_database() {
        let store = IndexedDbStore::default();
        create(&store, A, "db", "1");
        for origin in [
            "null",
            "",
            "about:blank",
            "file:///page",
            "data:text/html,hi",
            "blob:https://a.test/object",
            "https://a.test/",
            "https://a.test:443",
            "https://user@a.test",
        ] {
            assert_eq!(store.read(origin, "db"), (0, None));
            assert!(store.names(origin).is_empty());
            assert_eq!(
                store.compare_and_swap(origin, "db", 0, Some("2".into())),
                Err(IndexedDbError::InvalidOrigin)
            );
        }
        assert_eq!(store.read(A, "db").1.as_deref(), Some("1"));
        assert_eq!(store.origins(), [A]);
    }

    #[test]
    fn deleting_and_recreating_does_not_restore_stale_revisions() {
        let store = IndexedDbStore::default();
        create(&store, A, "db", "1");
        let old = store.read(A, "db").0;
        assert_eq!(store.compare_and_swap(A, "db", old, None), Ok(true));
        let (deleted, missing) = store.read(A, "db");
        assert!(missing.is_none());
        assert_ne!(deleted, old);
        assert!(store.names(A).is_empty());
        assert!(store.origins().is_empty());
        for stale in [0, old] {
            assert_eq!(
                store.compare_and_swap(A, "db", stale, Some("2".into())),
                Ok(false)
            );
        }
        create(&store, A, "db", "3");
        assert_eq!(store.compare_and_swap(A, "db", deleted, None), Ok(false));
        assert_eq!(store.read(A, "db").1.as_deref(), Some("3"));
    }

    #[test]
    fn discarding_old_tombstones_does_not_restore_stale_revisions() {
        let store = IndexedDbStore::default();
        let original = store.read(A, "db").0;
        create(&store, A, "db", "0");
        assert_eq!(
            store.compare_and_swap(A, "db", store.read(A, "db").0, None),
            Ok(true)
        );
        let tombstone = store.read(A, "db").0;
        for index in 0..MAX_TOMBSTONES {
            let name = index.to_string();
            create(&store, A, &name, "0");
            assert_eq!(
                store.compare_and_swap(A, &name, store.read(A, &name).0, None),
                Ok(true)
            );
        }
        assert_eq!(store.state().tombstones.len(), MAX_TOMBSTONES);
        assert!(store.names(A).is_empty());
        for stale in [original, tombstone] {
            assert_eq!(
                store.compare_and_swap(A, "db", stale, Some("1".into())),
                Ok(false)
            );
        }
        create(&store, A, "db", "2");
    }

    #[test]
    fn clearing_site_data_retires_stale_commits_but_leaves_other_live_origins() {
        let store = IndexedDbStore::default();
        create(&store, A, "db", "1");
        create(&store, B, "db", "2");
        let a = store.read(A, "db").0;
        let absent = store.read(A, "new").0;
        let b = store.read(B, "db").0;
        store.forget(|origin| origin == A);
        assert_eq!(store.origins(), [B]);
        assert_eq!(
            store.compare_and_swap(A, "db", a, Some("3".into())),
            Ok(false)
        );
        assert_eq!(
            store.compare_and_swap(A, "new", absent, Some("3".into())),
            Ok(false)
        );
        assert_eq!(
            store.compare_and_swap(B, "db", b, Some("4".into())),
            Ok(true)
        );
    }

    #[test]
    fn quota_errors_leave_previous_data_and_deleting_frees_capacity() {
        let store = IndexedDbStore::default();
        for index in 0..MAX_DATABASES_PER_ORIGIN {
            create(&store, A, &index.to_string(), "0");
        }
        assert_eq!(
            store.compare_and_swap(A, "extra", 0, Some("1".into())),
            Err(IndexedDbError::QuotaExceeded)
        );
        let original = store.read(A, "0");
        let huge = "x".repeat(MAX_DATABASE_BYTES + 1);
        assert_eq!(
            store.compare_and_swap(A, "0", original.0, Some(huge)),
            Err(IndexedDbError::QuotaExceeded)
        );
        assert_eq!(store.read(A, "0"), original);
        assert_eq!(store.compare_and_swap(A, "0", original.0, None), Ok(true));
        create(&store, A, "extra", "1");
        create(&store, B, "another", "2");
        assert_eq!(store.names(A).len(), MAX_DATABASES_PER_ORIGIN);
    }
}
