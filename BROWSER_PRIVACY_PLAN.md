# Otlyra: browser privacy and interface

## Goal

Make Otlyra a predictable browser on macOS: it sends no telemetry, does not contact external services on its own, and keeps regular profile data separate from disposable runs. Vertical tabs on the left are the primary tab interface in the native window. Settings change browser behavior, not just the state of a toggle.

Do not add pages, target compatibility with specific sites, or embed Servo, Chromium, Gecko, WebKit, or a system WebView. Keep Otter and the current libraries. Use other browsers only as references for behavior.

## Plan

First, document the rules and establish a baseline. Then separate profiles, finish the sidebar, and apply consistent network rules. Finally, add controls for local data and define what is required to move beyond the experimental build.

### Stage 1: Document network rules and establish a baseline

- **Work:** Describe in `docs/privacy.md` what Otlyra stores, when it uses the network, and what may appear in local diagnostics. Disallow telemetry, automatic crash reports, remote suggestions, address preloading, and external icon services. Do not add a telemetry toggle: there is no telemetry collector. Explain explicit navigation, requests made by open pages, and system certificate checks separately. Do not promise anonymity.
- **Verification:** In a separate environment, record the packaged `.app`'s network activity during a clean launch, idle time, typing without pressing Enter, opening settings, switching tabs, and exiting. Include DNS and failed attempts, not just server responses. Use explicit navigation to a local server as a positive control. Record the current startup p50 and p95 with `just startup-benchmark 20`, using the same Mac and build and noting the settings.
- **Documentation:** [Firefox Privacy Notice](https://www.mozilla.org/en-US/privacy/firefox/) shows how to explain remote suggestions, crash reports, and site traffic separately.

### Stage 2: Separate the regular profile from runs without a profile

- **Work:** Add `ProfileMode::Persistent` and `ProfileMode::Ephemeral` in `otlyra-app/src/profile.rs` (all source paths in this plan start with `crates/`). Choose the mode once in `main.rs`. A regular window uses the existing profile. `--no-secrets`, `--no-interface`, screenshots, dumps, BiDi, and MCP, including with `--window`, do not read or write the regular profile or request the Keychain key.
- **Files:** In `main.rs`, pass the mode to `browser_with_text` and `browser_cache`. In `preferences.rs`, `browser/system_pages.rs`, `browser/threaded/owner.rs`, and `browser/world/mod.rs`, use the same mode for reads and writes of settings, bookmarks, cookies, `localStorage`, the HTTP cache, and the script cache. Keep outputs the user explicitly requests: a screenshot, dump, startup report, or confirmed download.
- **Verification:** `cargo test -p otlyra-app --lib`.

### Stage 3: Verify isolation and the absence of background requests

- **Work:** Add `crates/otlyra-app/tests/profile_isolation.rs`. Seed a temporary regular profile with sentinel values, run the disposable modes against a local server, check that they cannot read those values, and compare the files before and after exit. Also test with an empty directory: the run must not create profile files. A regular window must retain settings and sign-in state across restarts. Test exit with a pending write.
- **Examples:** `crates/otlyra-app/tests/window_startup.rs` (temporary profile and native launch), `crates/otlyra-app/src/browser/threaded/tests/download_shutdown.rs` (shutdown with background work).
- **Verification:** `cargo test -p otlyra-app --test profile_isolation`; manually test Keychain and repeat the stage 1 network measurements. Scenarios without navigation make no external requests, and the capture includes the positive control.

### Stage 4: Make the sidebar the primary tab interface

- **Work:** Extend the existing `Sidebar` rather than writing a new one. In a regular window, the expanded panel takes up space on the left without covering content. The button and existing shortcut switch it to the narrow mode. In a narrow window, the sidebar collapses automatically without overwriting the user's choice. Hovering no longer opens it. Save the choice only in the regular profile.
- **Files:** In `crates/otlyra-app/src/ui/sidebar.rs`, add two modes and scroll to the active tab. In the same crate's `ui.rs` and `browser/threaded.rs`, use the same geometry for composition, content size, pointer hit testing, and accessibility. Preserve `TabId`, dragging, closing tabs, keyboard shortcuts, and Reduce Motion. Do not add pinning, groups, or network requests for icons.
- **Examples and documentation:** See the window geometry and tab command sections in `docs/interface.md`. Use [Firefox vertical tabs](https://support.mozilla.org/en-US/kb/use-sidebar-access-tools-and-vertical-tabs) as a reference for expanded and narrow modes.
- **Verification:** `cargo test -p otlyra-app --lib`.

### Stage 5: Verify the sidebar in the native window

- **Work:** In `crates/otlyra-app/tests/interface_golden.rs` and the same crate's `tests/window_interaction.rs`, test both modes, light and dark themes, 1× and 2× scales, many tabs, a narrow window, and restoring its width. Check focus, scrolling, keyboard tab switching, dragging, closing the active tab, and accessibility. Expanding or collapsing changes the content area once; idle time and hovering do not trigger extra frames or requests.
- **Example:** `crates/otlyra-app/src/browser/threaded/tests.rs`, `slow_javascript_does_not_hold_chrome_or_tab_input`.
- **Verification:** `cargo test -p otlyra-app --test interface_golden --test window_interaction`; a native run with VoiceOver and window resizing; `just startup-benchmark 20`. Compare with stage 1 on the same setup. Do not relax the existing startup thresholds.

### Stage 6: Apply one policy to requests and site data

- **Work:** Extend `RequestContext` in `crates/otlyra-app/src/fetcher.rs` to carry the initiator, the schemeful top-level site, and the request type. In the same crate's `browser/world/`, populate the context for nested documents, resources, and script requests. Distinguish top-level navigation from embedding and third-party cookie blocking from `SameSite` rules, including POST and redirect chains.
- **Files:** In `crates/otlyra-net/src/loader.rs` and `cookie/jar.rs`, apply the context when sending and receiving cookies at each hop. In `crates/otlyra-app/src/cookies.rs` and `crates/otlyra-script/src/storage.rs`, block third-party frames from using `document.cookie` and persistent storage when blocking is enabled. Scope session state to the tab, top-level site, and origin. Check this boundary for other storage available to scripts without expanding their access in this stage.
- **Caches:** In `crates/otlyra-net/src/cache/` and `crates/otlyra-script/src/code_cache.rs`, partition state by top-level site and resource key. Do not reuse old entries without a partition key. If a navigation chain changes sites, do not store the response in the previous partition. In `crates/otlyra-app/src/sockets.rs` and `browser/world/page_fetch.rs`, apply the same context checks to Worker, WebSocket, and EventSource. Do not add cookies to sockets in this stage.
- **Settings:** In `crates/otlyra-app/src/settings.rs`, enable third-party cookie blocking for clean profiles, preserve explicit values in existing profiles, and fix `Settings::persisted_eq`. Remove the nonfunctional DNT and unavailable session restore controls. Keep the JavaScript control hidden until one policy can block execution across documents, modules, frames, and Workers.
- **Documentation:** [WHATWG HTML: Origins and sites](https://html.spec.whatwg.org/multipage/browsers.html#sites), [Safari: third-party cookie blocking](https://webkit.org/blog/10218/full-third-party-cookie-blocking-and-more/), [W3C Privacy CG: storage partitioning](https://privacycg.github.io/storage-partitioning/). Firefox [partitions cookies by site](https://support.mozilla.org/en-US/kb/introducing-total-cookie-protection-standard-mode). For Otlyra's first stage of protection, block third-party cookies and do not promise that signed-in embeds will work.
- **Verification:** `cargo test -p otlyra-net -p otlyra-app -p otlyra-script`.

### Stage 7: Test the policy with real requests

- **Work:** Extend `crates/otlyra-net/tests/cookies_on_the_wire.rs`, `cache_on_the_wire.rs`, and `redirects.rs`; add `crates/otlyra-app/tests/privacy_network.rs`. Use local servers to verify that the same site embedded under two different top-level sites cannot see shared state in headers, `document.cookie`, storage, or a warm cache with validators. Cover nested frames, Worker, WebSocket, EventSource, GET and POST navigation, and redirects. A normal sign-in must persist when the site is reopened. A change to the blocking rule must survive a restart, and a reset must restore the documented value.
- **Verification:** `cargo test -p otlyra-net --test cookies_on_the_wire --test cache_on_the_wire --test redirects`; `cargo test -p otlyra-app --test privacy_network --test interface_golden`.

### Stage 8: Protect navigation and give users control over local data

- **Work:** Apply [Mixed Content](https://www.w3.org/TR/mixed-content/) rules before the network request and after each redirect. In `crates/otlyra-net/src/loader.rs`, do not downgrade HTTPS to HTTP without separate confirmation for top-level navigation, and do not forward `Authorization` to another origin. Do not add a new default `Referer` in this stage; document current behavior and the [Fetch](https://fetch.spec.whatwg.org/) and [Referrer Policy](https://w3c.github.io/webappsec-referrer-policy/) requirements for a future implementation. In `crates/otlyra-app/src/bidi/server.rs`, keep the listener on loopback and reject connections from web pages. Do not attach automation to the regular profile.
- **Data:** Add a "Clear site data" action with confirmation to the existing Privacy card (`crates/otlyra-app/src/settings.rs`). In `browser/system_pages.rs`, reuse the existing operations to remove cookies, storage, and both caches. Coordinate shutdown with the owners of background writes and close old page contexts before clearing. Do not remove bookmarks, settings, separately saved files, or system history. List exactly what is cleared. In `observability.rs` and its call sites, keep full URLs with parameters, secrets, and request bodies out of standard diagnostics.
- **Verification:** `cargo test -p otlyra-net -p otlyra-app`.

### Stage 9: Verify data clearing and network restrictions before release

- **Work:** Add mixed content, HTTPS downgrade, and header forwarding scenarios to `privacy_network.rs` and `crates/otlyra-net/tests/redirects.rs`. In `crates/otlyra-app/src/browser/system_page_tests.rs`, test clearing while a load is active, with open frames, and after restart. Operations started before clearing must not recreate deleted state. Check that local diagnostics contain no secret sentinel values and that BiDi rejects connections from web pages. Repeat the stage 1 network test.
- **Verification:** `cargo test --workspace`; `just ci`; `just startup-benchmark 20`. Keep `just startup-check 30` strict on the dedicated test Mac. Record known threshold violations separately instead of changing the thresholds.

### Stage 10: Set the threshold for leaving experimental mode

- **Work:** Record a threat model and a separate macOS content process isolation plan in `docs/privacy.md`. Start from the existing boundary between `WindowBrowser` and the content owner in `crates/otlyra-app/src/browser/threaded.rs` and `browser/threaded/owner.rs`. The content process must not have direct access to the profile, Keychain, the user's filesystem, or the network. Allowed actions go through an interface that can be tested. Do not call a separate thread a sandbox. Until isolation is implemented and verified, do not recommend the build as a primary browser for untrusted sites.
- **Documentation:** [Chromium Site Isolation](https://www.chromium.org/Home/chromium-security/site-isolation/) describes process separation as a security boundary. It is not a dependency or a ready-made design for Otlyra.
- **Verification:** Check the model against HTTP, Worker, WebSocket, EventSource, downloads, on-disk storage, and automation. For each path, identify the operation's owner and the test the next stage will use to verify that direct access is blocked.

After these stages, evaluate GPC separately: derive `Sec-GPC: 1` and `navigator.globalPrivacyControl` from the same value captured at navigation. This signals the user's preference; it is not a substitute for blocking. Blocklists, fingerprinting protection, sync, session restore, and a new private browsing interface are out of scope. See the [GPC specification](https://w3c.github.io/gpc/).
