# Site storage in Otlyra

## What works today

| Store | Scope and lifetime |
|---|---|
| `localStorage` | One area per origin within a browser profile or disposable session. The regular profile saves it to disk. A single background writer serializes saves and clears; a later snapshot cannot be replaced by an older one. |
| `sessionStorage` | In memory, separate per top-level tab and origin. A same-origin iframe shares its tab's area; a different origin or tab does not. |
| IndexedDB | One in-memory store per browser session, keyed by HTTP(S) origin. A committed database survives navigation and is visible in other tabs of the same origin. It is not written to any profile directory yet. |
| Cache Storage | Not implemented. Otlyra's ordinary HTTP cache is separate from the web-facing `caches` API. |

`about:cookies` also lists sites that have only local or session storage. It displays the storage types, not keys or values. Its remove action clears cookies and Web Storage for the selected site; it does not promise to clear IndexedDB or the HTTP cache. Disposable profiles still do not open the regular profile or start its storage writer.

References: [WHATWG Web Storage](https://html.spec.whatwg.org/multipage/webstorage.html), [Storage Standard](https://storage.spec.whatwg.org/#storage-sheds), [IndexedDB](https://w3c.github.io/IndexedDB/#database), [Cache Storage](https://w3c.github.io/ServiceWorker/#cache-storage).

## IndexedDB boundaries

- The browser assigns the storage key once at document creation. Scheme, hostname, and port are part of it; a different profile or automation session has a separate store. Opaque contexts, sandboxed documents, and third-party frames are denied access until their origin and partition rules are implemented. First-party same-origin frames share the store.
- A transaction reads a private snapshot. It publishes only on a successful commit to the revision it read. Aborting does not publish; a conflicting write aborts rather than overwriting another tab's data. The prototype does not yet implement the standard's cross-document transaction and upgrade queues. [IndexedDB transaction scheduling](https://w3c.github.io/IndexedDB/#transaction-scheduling)
- The store is bounded to 4 MiB per serialized database, 16 MiB per origin, and 64 MiB per browser session, with database-count limits. It retains structured-clone graphs but does not support every value type, including Blob/File.
- IndexedDB is independent of Web Storage and the HTTP cache. It currently ends at browser shutdown even for a regular profile. Neither temporary profiles nor regular profiles write IndexedDB snapshots to disk in this release.

Verification:

```sh
cargo test -p otlyra-script -p otlyra-app --lib indexeddb
cargo test -p otlyra-script --test dom_api indexed_db
cargo test -p otlyra-app --test indexeddb_profile_isolation
```

## Next work

1. **Verify Web Storage across browser sessions.** Cover saving, clearing, and reopening a regular profile through the browser, plus the same workflow in two disposable sessions. Add origin- and browsing-context isolation cases to `tools/browser-journeys.py`. Verify with `cargo test -p otlyra-script --lib storage::tests` and `cargo test -p otlyra-app --test profile_isolation`.
2. **Complete shared IndexedDB scheduling and site clearing.** Queue overlapping transactions and coordinate upgrades across tabs; do not silently overwrite committed records. Add IndexedDB to the explicit site-data clearing controls. Add a dedicated IndexedDB selection to `tools/browser-wpt.py`. Then add on-disk storage for regular profiles, with atomic commits, restart tests, and an unchanged memory-only path for disposable profiles.
3. **Add Cache Storage on the same boundary.** Use a profile-owned, asynchronous store separate from HTTP caching, with quotas and site clearing. Implement secure-context checks and test request/response round-tripping, matching, and expiry policy before integrating Service Workers.
