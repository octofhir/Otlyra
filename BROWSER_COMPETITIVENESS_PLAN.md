# How Otlyra can compete with other browsers

## Goal

The first goal is to make Otlyra a browser for development and QA on Apple Silicon Macs: a native window and local, disposable MCP and BiDi sessions that never connect to the personal profile. The second goal is an everyday browsing mode for a verified set of sites. Build both on the current engine and Otter, without embedding another engine. Tab trees, cloud sync, extensions, and mobile versions are out of scope.

## Plan

First, establish a compatibility baseline and isolate web content from the personal profile. Then finish the privacy work and everyday browsing workflows, expand automation, measure performance, and verify a signed release.

### Stage 1: Build a reproducible set of browser workflows

- Add 10 local workflows in `tools/fixtures/browser-journeys/`: navigation and going back, signing in and reopening the site, a form with validation, an embedded frame with keyboard input, an app that uses modules and Fetch, a long page, a file download, working with 20 tabs, crash recovery, and equivalent automation results in windowed and headless modes. Record the expected result for each workflow and distinguish site incompatibilities from test tool failures. Use `tools/bidi-smoke.py` and `tools/fixtures/web-apis.html` as examples.
- Add `tools/browser-journeys.py` and `docs/browser-compatibility.md` to record which workflows pass and which fail, and why. Pin a revision and select cases from [Web Platform Tests](https://web-platform-tests.org/running-tests/from-local-system.html) for HTML Forms, URL, Fetch/CORS, Web Storage, and CSS. Run them locally; do not report the results as an overall measure of web support. Record browser and macOS versions, window dimensions, and the results for Otlyra, Safari, and Chrome on the same Mac. Keep the hash of the tested Otlyra build, the measurement procedure, and the measurements available before isolation. Use other browsers only for comparison.
- Verification: `cargo build --locked --release -p otlyra-app`, `python3 tools/browser-journeys.py --binary target/release/otlyra --record`, `just startup-benchmark 30`, `just reference tests/pages/tables.html 820 1400`.

### Stage 2: Test the workflow harness

- Add `tools/test_browser_journeys.py` to verify that timeouts, crashes, skipped checks, and incorrect content are distinguishable from success. Verify that the local test server does not use a personal profile or external sites. Run the harness tests and local workflows in `.github/workflows/ci.yml`. Record existing failures explicitly and reject new ones.
- Verification: `python3 -m unittest discover -s tools -p 'test_*.py'`, `python3 tools/browser-journeys.py --binary target/release/otlyra --check`.

### Stage 3: Move untrusted content into a macOS sandbox

- Create `crates/otlyra-app/src/bin/otlyra-content.rs` and `assets/macos/content.entitlements`. Include the helper in `just bundle` and keep `otlyra` as the default target for `cargo run`. First, use a signed helper to verify that Otter starts, input and rendered frames can cross the process boundary, and macOS enforces access restrictions. Verify that distinct isolation keys get distinct processes; separate connections to a service do not guarantee separate processes. Do not substitute a separate thread for the sandbox or fall back to running without one.
- Keep `WindowBrowser` in `crates/otlyra-app/src/browser/threaded.rs` on the UI side. Move the owner of `PageWorld` from `browser/threaded/owner.rs` to the content process. Define size-limited messages in `browser/content_ipc.rs` for navigation, input, rendered frames, and requests. Bind each process to a profile and a schemeful site; switch processes when a top-level tab navigates to a different site. Keep the UI, built-in pages, Metal, keys, profile, and network connections on the trusted side. Only allow IPC operations that the specific document may perform. Validate the context and document generation before acting, and do not pass profile paths or network descriptors to the content process.
- In `browser/world/frames.rs`, route third-party frames to processes for their own sites. Until that path exists, do not run a third-party frame in the parent process. Test WebSocket, Worker, and frame rendering in the native window separately.
- Documentation: [Apple App Sandbox](https://developer.apple.com/documentation/xcode/configuring-the-macos-app-sandbox), [Apple XPC](https://developer.apple.com/documentation/xpc), [JIT under Hardened Runtime](https://developer.apple.com/documentation/bundleresources/entitlements/com.apple.security.cs.allow-jit), [Chromium Site Isolation design](https://www.chromium.org/developers/design-documents/site-isolation/).
- Verification: `cargo test -p otlyra-app -p otlyra-platform`, `just bundle`, `codesign --verify --deep --strict target/Otlyra.app`.

### Stage 4: Verify the process boundary

- Add `crates/otlyra-app/tests/content_isolation.rs`. Test a signed build with a test file, a Keychain entry, and a local server. Verify that the content process cannot read or write the personal profile, read the Keychain entry, or connect directly to the network, but that a normal page still works through the broker. Verify that regular and disposable profiles, two different sites, and a third-party frame do not share a content process. Killing an unresponsive process must leave the UI and a tab on another site working, and the affected tab must be able to reload.
- Verify rejection of an invalid context, a stale message, an oversized message, and a message sent to a full queue. Do not open the everyday browsing channel until these checks pass.
- Verification: `cargo test -p otlyra-app --test content_isolation -- --ignored`, `cargo test -p otlyra-app --test window_interaction`.

### Stage 5: Finish the privacy policy

- Complete stages 6 and 8 of the [privacy plan](BROWSER_PRIVACY_PLAN.md): pass the same site context to network and disk operations, block third-party cookies by default, partition state and caches, protect HTTPS and redirects, and clear site data. Apply the same access rules to requests from the window, MCP, BiDi, frames, and Workers.
- In `crates/otlyra-app/src/bidi/server.rs`, validate the origin of connections to the local endpoint. In `docs/privacy.md`, list allowed background requests, document the absence of app telemetry, distinguish requests made by sites from those made by the browser itself, and explain the data policy and the limits of disposable sessions. Do not add remote control or the ability to attach to a regular profile.
- Documentation: [WHATWG Fetch](https://fetch.spec.whatwg.org/), [W3C: storage partitioning](https://privacycg.github.io/storage-partitioning/), [WebKit Tracking Prevention](https://webkit.org/tracking-prevention/).
- Verification: `cargo test -p otlyra-net -p otlyra-app -p otlyra-script`.

### Stage 6: Verify privacy at the network and filesystem levels

- Complete stages 7 and 9 of the [privacy plan](BROWSER_PRIVACY_PLAN.md). In `crates/otlyra-app/tests/profile_isolation.rs`, keep regression coverage for `--no-secrets`, screenshots, dumps, MCP, and BiDi. Test an installed, signed build: expect zero requests from the app during startup and 60 seconds of idle time with a clean profile. Separately test opening built-in pages and use navigation to a local site as a positive control. Measure external connections and DNS on a dedicated Mac; distinguish macOS system requests from Otlyra traffic.
- Verification: `cargo test -p otlyra-app --test profile_isolation --test privacy_network`, `cargo test -p otlyra-net --test cookies_on_the_wire --test cache_on_the_wire --test redirects`. Save the results for the signed app as described in `docs/privacy.md`.

### Stage 7: Support the first everyday browsing workflows

- In `crates/otlyra-app/src/browser/world/frames.rs` and `browser/input.rs`, route input, focus, and scrolling to the correct document without extending the parent page's privileges to the frame. Fix the form, authentication, and download failures identified in stage 1. Pay particular attention to OAuth redirects, `SameSite`, going back through history, and recovery after restart.
- In `crates/otlyra-app/src/browser/session.rs`, `profile.rs`, and `preferences.rs`, save only URLs, tab order, pinned tabs, groups, and the selected tab in the regular profile. Write session state atomically and leave restore off by default. When restoring, do not load a site until the user opens its tab. In `bookmarks.rs` and `browser/system_pages.rs`, add local HTML bookmark import and export with no network access.
- Verification: `cargo test -p otlyra-app -p otlyra-script`, `cargo build --locked --release -p otlyra-app`, `python3 tools/browser-journeys.py --binary target/release/otlyra --check`.

### Stage 8: Test everyday workflows

- In `crates/otlyra-app/tests/session_restore.rs`, cover recovery after forced termination, a corrupted session file, the order of pinned tabs and groups, no session files in disposable mode, and zero requests before opening a restored tab. Add keyboard and frame focus scenarios to `window_interaction.rs`. Check VoiceOver and IME manually in the native window using the [IME matrix](docs/ime-matrix.md).
- On a Mac with a clean profile, run the 10 workflows 10 times and test 20 public sites listed in advance in `docs/browser-compatibility.md`, covering documentation, news, search, and web apps. The target for the test channel is 10/10 local workflows without crashes or hangs and at least 18/20 tasks completed on public sites. Verify the task outcome, not just that a URL opens. Publish the failures and use dedicated test accounts.
- Verification: `cargo test -p otlyra-app --test session_restore --test interface_golden --test window_interaction`, `python3 tools/browser-journeys.py --binary target/release/otlyra --check`.

### Stage 9: Expand MCP and BiDi through the shared automation layer

- Extend the shared command path in `crates/otlyra-app/src/browser/driver.rs`, `mcp.rs`, and `bidi/mod.rs`. Add disposable BiDi user contexts with separate state and support for removal, explicit tab and frame targeting, cancellable waits for state changes, and bounded event subscriptions. Element references are valid only in their document and become stale after navigation. In MCP, return concise results and explicit errors so a task can continue after a tab switch, navigation, or dialog.
- Use a separate temporary directory for each session's files and ask for permission before saving outside it. Do not grant general filesystem access or access to personal cookies, history, or Keychain. In `docs/automation.md`, list supported methods, protocol versions, limitations, input and output rules, and a reproducible example.
- Documentation: [W3C WebDriver BiDi](https://www.w3.org/TR/webdriver-bidi/), [MCP over stdio](https://modelcontextprotocol.io/specification/2025-06-18/basic/transports).
- Verification: `cargo test -p otlyra-app mcp`, `cargo test -p otlyra-app bidi`, `cargo build --locked --release -p otlyra-app`.

### Stage 10: Verify automation client compatibility

- Extend `tools/bidi-smoke.py` and add `tools/mcp-smoke.py`. Use the same local pages to check two isolated sessions, entering a frame, switching tabs, receiving an event, cancelling a wait, and handling a stale element reference. Repeat 20 times without test timeouts, crashes, or shared state. Run the published example with a WebDriver client and a client based on the official MCP SDK; record the versions in `docs/automation.md`. Windowed and headless runs must return the same results for commands documented as supported in both modes.
- Verification: `python3 tools/bidi-smoke.py target/release/otlyra`, `python3 tools/mcp-smoke.py target/release/otlyra`, `cargo test -p otlyra-app --test profile_isolation`.

### Stage 11: Measure performance and prepare macOS distribution

- Add `tools/browser-performance.py` and run it from `.github/workflows/startup-performance.yml`. Run 30 repetitions on the existing dedicated Mac. Separate cold loads without a cache from repeat loads with a warm cache. Record median and p95 for navigation to ready, input to the next rendered frame, tab switch to the next rendered frame, and total process memory with 20 tabs. Compare with the stage 1 baseline and with Safari and Chrome on the same machine. Allow no more than a 10% p95 regression for any metric between verified releases. Improve p95 for the two slowest local workflows by at least 20% compared with the first measurements after isolation, without weakening it. Publish [Speedometer 3.1](https://browserbench.org/Speedometer3.1/) scores only if the full suite completes; do not substitute them for windowed performance measurements.
- Use the phase definitions, loopback fixtures, and interface checks in [Navigation feedback and performance](docs/navigation-performance.md). Measure the first present that contains the requested document separately from the browser chrome and from the load event.
- Extend `just bundle` and `tools/macos-signing.sh` to sign the app and helper with a Developer ID certificate and enable Hardened Runtime. Add signature verification and notarization to `.github/workflows/macos-release.yml`. In `SECURITY.md`, document how to report vulnerabilities, which versions are supported, and how fixes are released. For the test channel, manual installation of a signed update is sufficient and requires no background requests.
- Documentation: [Apple: notarizing macOS software](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution).
- Verification: `python3 tools/browser-performance.py --binary target/release/otlyra --samples 30 --check`, `just startup-check 30`, `just bundle`.

### Stage 12: Verify release readiness

- In `docs/release-checklist.md`, add checks for a clean install on the oldest supported and current macOS versions, upgrading from a previous signed release, rejecting a tampered package, keeping local settings, and making no background requests. A release marked "for development and QA" must pass the local workflow, isolation, network, and automation checks. Do not recommend it as a primary browser until it also passes the everyday browsing matrix from stage 8, the performance targets from stage 11, and an independent review of the sandbox and network boundary.
- Verification: `just ci`, `codesign --verify --deep --strict target/Otlyra.app`, `xcrun stapler validate target/Otlyra.app`, `spctl --assess --type execute target/Otlyra.app`, and repeat the required workflows using the signed artifact.
