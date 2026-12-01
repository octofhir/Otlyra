# Browser compatibility baseline

The local browser journeys are the first part of [the competitiveness plan](../BROWSER_COMPETITIVENESS_PLAN.md). They check task outcomes rather than whether a URL opens. This is not a measure of overall web compatibility.

## Run locally

```sh
cargo build --locked --release -p otlyra-app
python3 tools/browser-journeys.py --binary target/release/otlyra --record
python3 tools/browser-journeys.py --binary target/release/otlyra --check
python3 -m unittest discover -s tools -p 'test_*.py'
```

The runner uses the Python standard library and the existing BiDi transport. It serves only local fixtures on `127.0.0.1` and starts a fresh headless Otlyra process with `--no-secrets --bidi 0` and a temporary profile directory for each implemented journey. It disables Keychain use and removes proxy environment variables from the browser process. It does not open a native window, visit public sites, or use the regular profile.

- `--record` writes an observation to `target/browser-journeys-record.json` by default; use `--output` to choose another path. A result mismatch is recorded without failing the recording command. A timeout, premature browser exit, or harness error still fails the command.
- `--check` reruns the same journeys and requires every implemented one to pass. It does not read the recorded report as an allowlist. It prints results and writes JSON only if `--output` is given.
- `not_implemented` means the workflow was not run and does not count as a pass. Elapsed times include startup, automation, and shutdown; they are not browser performance benchmarks.

## First recorded run

December 1, 2026: macOS 26.7.1 on Apple Silicon (arm64), headless BiDi, existing `target/debug/otlyra` build. Both recording and a separate strict check passed all four implemented journeys. The binary SHA-256 was `424b50fc2019c908e81560b629e68982089c28b8984c277563039661e83ac394`.

| Journey | Status | Outcome checked |
|---|---|---|
| Navigation and back | Pass | A pointer click opens an article, and Back restores the list. |
| Sign in and reopen | Not implemented | Sign-in state across visits or launches is not covered. |
| Form validation | Pass | The page's submit handler rejects an empty name; the user can type a name and submit it to a confirmation page. Native constraint validation is not covered. |
| Keyboard input in an embedded frame | Not implemented | Frame focus and events are not covered. |
| Modules and Fetch | Pass | An imported module formats data fetched from the local server and displays the expected notes. |
| Long page | Not implemented | Scrolling and restoration are not covered. |
| File download | Not implemented | Download completion and file contents are not covered. |
| 20 tabs | Pass | All 20 contexts have the expected URLs; three selected tabs show their distinct content, and closing a background tab removes only that tab. |
| Crash recovery | Not implemented | Restoring a session after a browser crash is not covered. |
| Windowed and headless automation parity | Not implemented | Only the headless path was run. |

No Safari or Chrome comparison, Web Platform Tests subset, public site matrix, release build, or performance baseline was run in this slice.
