# Navigation feedback and performance

## Interface guidelines

- Acknowledge an accepted address immediately. Keep the requested URL visible and turn Reload into Stop in the same position. An active tab can show a thin, indeterminate indicator below the toolbar; loading in a background tab neither moves that indicator nor changes the foreground controls.
- Show a short waiting state only while there is no document to draw. Replace it with the first usable content, or a clear error if navigation fails. Keep the sidebar and toolbar interactive throughout. Do not mask the document or show a percentage without a real denominator.
- Give Stop an accessible name, preserve focus, and verify light and dark appearance and 1× and 2× display scales. With Reduce Motion, show a static mark without scheduling an animation. Activity should reinforce a state change, not obscure it.

References: [Apple HIG: Loading](https://developer.apple.com/design/human-interface-guidelines/loading), [Progress indicators](https://developer.apple.com/design/human-interface-guidelines/progress-indicators), and [Motion](https://developer.apple.com/design/human-interface-guidelines/motion).

## What the first Google measurement shows

One isolated debug run on an Apple Silicon Mac, with a new disposable profile and Otter at `55d9c5971224e79a43ca86865579b646f890549a`. The top-level navigation to `https://google.com/` redirected to `https://www.google.com/`. The values below come from the same `page.timing` record:

| Measurement | Time |
|---|---:|
| Start to full main HTML response arriving at the document loader, including the redirect | 706 ms |
| Initial document build after the response | 893 ms |
| Start to requested resources being ready for the final load turn | 1,715 ms |
| Linked scripts in that final turn | 5,441 ms |
| Load event dispatch and bounded settling | 47 ms |
| Start to completion of that load turn | 7,205 ms |

For this run, linked script execution took much longer than downloading the main HTML. The 706 ms figure is not time to first byte; the 7,205 ms figure is not time to first visible content. This was a debug build, not a release benchmark or a comparison with another browser. The Google response can change; keep it as a sanity check rather than a CI gate.

Three more clean-profile debug runs on an M3 Pro (macOS 26.7.1) received the full HTML in 735, 767, and 806 ms. The linked-script phase took 14,014, 12,973, and 13,989 ms, and the script watchdog fired on every run. The machine was heavily loaded. These are elapsed times, not CPU profiles; they confirm where this run stalled without establishing release performance.

A separate debug stack sample on the same machine found the main thread under `PageScripts::run_external` in 477 of 578 samples and inside Otter's interpreter in 387. One recurring path was `note_backedge_and_maybe_osr` → `JitCodeRegistry::available_code_bytes` → `retained_generated_bytes`. Its full registry scan is a debug assertion, not a release optimization target. HTML arrived in 685 ms and the external script watchdog fired again. The stack counts are inclusive and can include off-CPU time.

## Optimized build

Three runs of the same optimized Otlyra binary (`281ab0dc88a9d364c60e5fde0fb8a5c2c9cb08061d3579f9e8f174e2dc2bb55c`), each with an isolated profile:

| Run | Full HTML arrived | Linked scripts | Load turn finished |
|---|---:|---:|---:|
| With stack sampling and concurrent host work | 882 ms | 3,056 ms | 4,476 ms |
| Without sampling | 531 ms | 268 ms | 1,179 ms |
| Without sampling | 519 ms | 273 ms | 1,149 ms |

No script watchdog fired on these runs. The HTML payload differed between runs; the host was not controlled. Do not compare these as an A/B or attribute the difference solely to the sampler. In the slow optimized run, one linked script accounted for about 2.69 s. The largest sampled branches were Otter's interpreter and the microtask checkpoint within the same script turn, not the debug JIT audit. Reproduce this with fixed bytes, on a quiet machine, before ranking changes to the interpreter, JIT, or compiler.

For another trace, build Otlyra, then launch it in a disposable profile:

```sh
cargo build --locked --release -p otlyra-app
OTLYRA_LOG=page.timing=info target/release/otlyra --no-secrets --url https://google.com/
```

## CSS-ready frame before deferred scripts

The native content owner now hands off a styled scene before running the classic `defer` queue. A linked stylesheet and its applicable imports still block unstyled paint. Pictures and script downloads do not block that scene. The native window acknowledges only a submitted scene for the same document. If an acknowledgement is missing, the owner waits at most 100 ms; hidden, replaced, and headless scenes do not depend on presentation.

The regression fixture checks the pixels with the script still held, and checks `defer` in document order followed by `DOMContentLoaded` in `interactive` and window `load` in `complete`. It also covers cancellation, a rejected acknowledgement, and resuming the parser after a blocking script fails. The change does not replace or reconfigure Otter.

On one native Otlyra run of the fixture, the renderer's presentation report for the styled document came about 1,011 ms before the load turn ended. The linked `defer` took 1,004 ms. This confirms the presentation pipeline no longer waits for that script. A renderer report is not an OS capture timestamp and cannot be compared directly to a measured screen frame in another browser.

## Compare the first visible frame

Use the same loopback fixture in all browsers. The tool measures from the server receiving the HTML request to the first captured frame with the CSS-only color marker. It records the preceding captured frame so the result has a sampling bracket. It does not report a DOM event, a blank frame, or an estimated paint timestamp as the first frame.

```sh
python3 tools/first-visible-frame.py otlyra --binary target/release/otlyra --runs 3
python3 tools/first-visible-frame.py chrome --binary '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' --runs 3
python3 tools/first-visible-frame.py safari --manual
```

In the Safari run, use a new private window and follow the tool's Start prompt. Allow macOS Screen & System Audio Recording for the runner before requesting native capture. The collector does not save images. The `--events-only` mode can check network and script ordering without capture permission, but it does not produce a first-frame measurement.

## Start linked CSS while parsing

The HTML parser now reports a real link as it attaches to the document, before the next token or before the script runner is initialized. The browser resolves its URL using the document and its current base. It reuses the request (or its completed result) when normal discovery, another link, or an import needs the same URL. Detached or retargeted elements cannot claim the old response. This is not a byte scan for apparent tags in script text or templates. The early path leaves responses with an enforcing CSP header, links after a CSP meta policy, and links with non-default request attributes to ordinary discovery.

Eight alternating pairs on the same loopback fixture (`--events-only`, two frozen debug builds):

| Time from the server receiving the HTML request | Before | After |
|---|---:|---:|
| Median arrival of the `base.css` request | 1,458 ms | 253 ms |
| Median response start for the last CSS import | 2,128 ms | 2,362 ms |
| Median arrival of the beacon sent after `load` | 3,201 ms | 3,472 ms |

The first stylesheet request arrived earlier in all eight pairs; the median paired change was −1,163 ms. Each resource was requested once in every run. CSS import and load timings varied in both directions. The median time between the first stylesheet response starting and the import request increased from about 7 ms to 1,450 ms: the content owner can still be busy before it processes the reply. The machine was heavily loaded. This benchmark demonstrates earlier requests, not a first-paint or page-load improvement.

To repeat, keep copies of both debug executables. Run the following twice per pair, alternating the executable that goes first:

```sh
python3 tools/first-visible-frame.py otlyra --binary "$OTLYRA_BUILD" --events-only
```

Compare `request:base.css`, `response-start:marker.css`, and the event beacon from the same report. Count requests by path separately from response records.

## Next measurements and changes

1. **Measure the critical path.** Extend the Stage 11 performance harness with loopback fixtures for slow headers, slow body, render-blocking CSS, and long deferred JavaScript. Record navigation acceptance, response start/end, HTML parse, CSS-ready layout, script work, and the first frame that presents content for that navigation. Also measure input-to-present while a document loads. Do not treat chrome, a blank frame, or the `load` event as the first content frame. Keep timing traces local and disabled by default.
2. **Reduce the gap before stylesheet imports.** Trace the top-level CSS response delivery separately from import discovery and request start. Make the CSS response available without making its task wait unnecessarily for a browser-owned initialization turn. Verify that an import is only fetched for a still-applicable owner and that a late response cannot fetch resources for a replaced document.
3. **Target the measured bottlenecks.** Profile long external script turns in an optimized build before changing Otter. Measure script compilation, execution, DOM calls, style recalculation, and layout separately. Compare the same cold and warm loopback runs on Otlyra, Safari, and Chrome on one machine; collect 30 samples and publish p50 and p95. Use public sites as a second check. Keep the existing privacy defaults and do not add background requests or an alternate engine.

Measurement references: [W3C Navigation Timing](https://www.w3.org/TR/navigation-timing-2/), [Chrome Performance panel](https://developer.chrome.com/docs/devtools/performance/reference), and [web.dev: LCP phase breakdown](https://web.dev/articles/optimize-lcp/).
