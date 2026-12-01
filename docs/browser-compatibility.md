# Browser compatibility baseline

The local browser journeys are the first part of [the competitiveness plan](../BROWSER_COMPETITIVENESS_PLAN.md). They check task outcomes rather than whether a URL opens. This is not a measure of overall web compatibility.

## Run locally

```sh
cargo build --locked --release -p otlyra-app
python3 tools/browser-journeys.py --binary target/release/otlyra --record
python3 tools/browser-journeys.py --binary target/release/otlyra --check
python3 tools/browser-journeys.py --binary target/release/otlyra --check --isolation-only --output target/browser-isolation.json
python3 -m unittest discover -s tools -p 'test_*.py'
```

The runner uses the Python standard library and the existing BiDi transport. It serves fixtures only on `127.0.0.1` and starts fresh Otlyra processes with `--no-secrets --bidi 0` and temporary profile and download directories. It disables Keychain use and removes proxy environment variables from the browser process. It does not visit public sites or use the regular profile or download directory.

- `--record` writes an observation to `target/browser-journeys-record.json` by default; use `--output` to choose another path. A result mismatch is recorded without failing the recording command. A timeout, premature browser exit, or harness error still fails the command.
- `--check` requires at least one pass and rejects any mismatch, timeout, browser exit, or harness error. A gap must match the journey, status, and key in `EXPECTED_GAPS`; a new or changed gap fails. If a probe now passes, the check reports the stale expectation and fails until its entry is removed. `--record` does not update the expectations.
- `capability_gap` means a probe reproduced a limitation. `not_implemented` means the journey did not run. The separate `opt_in_required` status applies only to window parity when `--windowed-parity` was not requested. No skip counts as a pass. Use `--record` to capture an individual gap probe. `--check` only writes JSON if `--output` is given.
- Repeat `--journey NAME` to select specific journeys. Elapsed times include startup, automation, and shutdown; they are not browser performance benchmarks.

## Runner isolation and CI

`--isolation-only` points two disposable processes at a seeded mock regular profile in a temporary directory, never at the user's profile. Both start with an empty browser request trace, make exactly one fixture request, and cannot see the mock profile's storage marker. The second process cannot see a value added in the first, and the mock profile's file list and bytes remain unchanged. The runner rejects non-loopback navigation targets before sending a BiDi command; the negative check does not attempt an external request. The JSON report records startup counts, relative fixture paths, and the isolation checks. This is a runner and browser-level check, not an OS network capture or sandbox.

CI runs the Python unit tests independently of Cargo. The existing macOS Rust job runs the local journeys and isolation check against the release binary built for the screenshot step. No native desktop is needed for either check. This does not provision the existing Rust job's adjacent `../otter` dependency; on a fresh runner without that checkout, the Rust job is still blocked before the journey step. The workflow was not run on GitHub in this change.

## Recorded baseline

December 1, 2026: on macOS 26.7.1 (arm64), the first debug run passed four journeys. Its binary SHA-256 was `424b50fc2019c908e81560b629e68982089c28b8984c277563039661e83ac394`. The expanded run on the same Mac used the existing `target/debug/otlyra` with SHA-256 `ca2609aa0047e1d723087456ba33f2ea7b298f7600bd8b4491a14ecabcd982ad`: six headless journeys passed, two probes hit capability gaps, and one journey is not implemented. One additional journey passed with `--windowed-parity`.

| Journey | Status | Outcome checked |
|---|---|---|
| Navigation and back | Pass | A pointer click opens an article, and Back restores the list. |
| Sign in and reopen | Pass | A form POST sets an HTTP-only cookie. The server recognizes it when the site is reopened in another tab. A fresh Otlyra process is signed out on the same server. |
| Form validation | Pass | The page's submit handler rejects an empty name; the user can type a name and submit it to a confirmation page. Native constraint validation is not covered. |
| Keyboard input in an embedded frame | `iframe-input-unrouted` | The child confirms it loaded. Real pointer and keyboard input targeting the iframe does not reach the child field, and BiDi exposes no child context. |
| Modules and Fetch | Pass | An imported module formats data fetched from the local server and displays the expected notes. |
| Long page | Pass | Wheel input moves the page. After visiting another page and going back, the previous vertical position is restored. |
| File download | `download-behavior-unimplemented` | Clicking an HTTP attachment opens `about:downloads`; no file is written without confirmation. Once [BiDi download behavior](https://www.w3.org/TR/webdriver-bidi/#command-browser-setDownloadBehavior) is supported, the probe checks saved bytes in its temporary directory. |
| 20 tabs | Pass | All 20 contexts have the expected URLs; three selected tabs show their distinct content, and closing a background tab removes only that tab. |
| Crash recovery | `session-crash-recovery-fixture-missing` | Restoring a session after a browser crash is not covered. |
| Windowed and headless automation parity | Pass with opt-in | In independent sessions, the module/Fetch journey returns the same title text, rendered notes, and URL. The windowed session also returns a composited PNG. |

The parity check compares page results in headless BiDi with the offscreen compositor used by `--bidi --window`; neither start opens a native macOS window. It does not check the OS event loop, swapchain, or native dialogs.

The same seven workflows passed on the [archived release baseline](browser-reference.md#release-startup-baseline). Both capability probes returned the same gaps. The report is `target/qa/stage1-journeys-release.json`. This was a build with the previous Otter revision, not a runtime test of the rebased engine.

## Follow-up run on upstream Otter

The debug browser built against clean Otter `55d9c5971` passed eight journeys with `--check --windowed-parity` before the download change. The file download journey passed separately after the change; the only remaining expected skip is crash recovery. The [isolation check](#runner-isolation-and-ci) passed separately. The JSON reports are `target/qa/clean-otter-journeys.json` and `target/qa/clean-otter-isolation.json`.

- Form validation now uses the browser's own `required` constraint and `invalid` event before a valid submission; the fixture no longer blocks submission in JavaScript.
- The embedded-frame journey now sends real pointer and keyboard input to an ordinary, same-origin frame and verifies what its child document received. This does not add direct BiDi frame addressing, cross-origin frame input, or nested frame focus traversal.
- The file download journey now sets [BiDi download behavior](https://w3c.github.io/webdriver-bidi/#command-browser-setDownloadBehavior), clicks the attachment, and compares the saved file byte for byte with the fixture. The launcher preauthorizes its temporary directory through `OTLYRA_DOWNLOAD_DIR`; a client cannot name another destination.

To reproduce the iframe check, download check, and opt-in parity:

```sh
python3 tools/browser-journeys.py --binary target/debug/otlyra --check --journey embedded-frame-keyboard
python3 tools/browser-journeys.py --binary target/debug/otlyra --check --journey file-download
python3 tools/browser-journeys.py --binary target/debug/otlyra --check --windowed-parity --journey windowed-headless-parity
```

The local journey runs did not cover public sites or native window behavior. See the [separate WPT run](wpt-baseline.md) for standards cases and the [reference runs](browser-reference.md) for browser comparisons and measurements.
