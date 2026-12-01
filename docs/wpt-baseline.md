# Web Platform Tests baseline

This is a fixed sample of Window variants from the [official WPT repository](https://github.com/web-platform-tests/wpt) at commit [`62499105bf7640eb75359b43fa4c19324941f158`](https://github.com/web-platform-tests/wpt/commit/62499105bf7640eb75359b43fa4c19324941f158). It measures selected API behavior, not overall web compatibility. It is separate from the [local browser journeys](browser-compatibility.md).

## Reproduce the sample

Use Python 3.9 or later and either a checkout of the pinned revision or the ten original files listed below. No WPT files are vendored. To prepare just those files, run the following in Bash from the Otlyra checkout:

```bash
revision=62499105bf7640eb75359b43fa4c19324941f158
wpt=$(mktemp -d "${TMPDIR:-/tmp}/otlyra-wpt.XXXXXX")
python3 tools/browser-wpt.py --list-sources > "$wpt/sources.txt" || exit 1
while read -r sha name; do
  mkdir -p "$wpt/$(dirname "$name")" || exit 1
  curl --fail --silent --show-error --location \
    "https://raw.githubusercontent.com/web-platform-tests/wpt/$revision/$name" \
    --output "$wpt/$name" || exit 1
done < "$wpt/sources.txt"

python3 tools/browser-wpt.py --binary target/debug/otlyra --wpt "$wpt" \
  --record --output target/browser-wpt-baseline.json
```

Only the preparation step contacts an external host. The runner checks SHA-256 for each input, serves only the allowlisted files on a loopback port, and opens a fresh headless BiDi process with `--no-secrets` for each case. The upstream assertions and `testharness.js` are unchanged. The runner generates Window wrappers for the selected script tests and adds an [official completion callback](https://web-platform-tests.org/writing-tests/testharness-api.html) to the report hook. It does not execute Worker variants, reftests, server-side WPT scripts, or host substitutions.

`--record` accepts assertion failures but still reports them and rejects harness or browser errors. Use `--check` instead to require every subtest to pass. Optional JSON output contains each subtest's result and the binary hash.

## First recorded run

December 1, 2026: macOS 26.7.1 arm64, headless debug build with SHA-256 `ca2609aa0047e1d723087456ba33f2ea7b298f7600bd8b4491a14ecabcd982ad`. All five WPT test files completed. The counts below are only for these files on this binary.

| Area | Upstream test source | Pass / fail | Example finding |
|---|---|---:|---|
| HTML Forms | [`form-validation-checkValidity.html`](https://github.com/web-platform-tests/wpt/blob/62499105bf7640eb75359b43fa4c19324941f158/html/semantics/forms/constraints/form-validation-checkValidity.html) | 44 / 86 | Required and pattern-mismatched input can incorrectly pass `checkValidity()`. |
| URL | [`urlsearchparams-size.any.js`](https://github.com/web-platform-tests/wpt/blob/62499105bf7640eb75359b43fa4c19324941f158/url/urlsearchparams-size.any.js) | 3 / 1 | Setting `URL.search` leaves an existing `URLSearchParams` with its old size. |
| Fetch | [`scheme-data.any.js`](https://github.com/web-platform-tests/wpt/blob/62499105bf7640eb75359b43fa4c19324941f158/fetch/api/basic/scheme-data.any.js) | 1 / 7 | The `data:` response reports type `default` instead of `basic`. |
| Web Storage | [`storage_getitem.window.js`](https://github.com/web-platform-tests/wpt/blob/62499105bf7640eb75359b43fa4c19324941f158/webstorage/storage_getitem.window.js) | 8 / 0 | Named lookup and `getItem` work for both storage types in this case. |
| CSS | [`display-valid.html`](https://github.com/web-platform-tests/wpt/blob/62499105bf7640eb75359b43fa4c19324941f158/css/css-display/parsing/display-valid.html) | 36 / 72 | For example, CSSOM does not serialize `block flow` to `block`. |
| Network CORS | [`cors-basic.any.js`](https://github.com/web-platform-tests/wpt/blob/62499105bf7640eb75359b43fa4c19324941f158/fetch/api/cors/cors-basic.any.js) | Not run | Needs multiple WPT origins and ports, test HTTPS, and WPT response-header pipes. The `data:` test is not a substitute. |

For network CORS, prepare a separate checkout at the pinned revision using the [official local environment instructions](https://web-platform-tests.org/running-tests/from-local-system.html). With the test hosts and certificate configured on a dedicated test machine, run `./wpt serve` in that checkout and open `http://web-platform.test:8000/fetch/api/cors/cors-basic.any.html` in a disposable Otlyra session (`--no-secrets`). The small runner above cannot serve that test. Otlyra is not a product in upstream `wpt run`.

No WPT run on Safari or Chrome, full WPT run, or support percentage is recorded here.

## Follow-up run on upstream Otter

The same official cases ran against a debug build with clean Otter `55d9c5971`. The Fetch `data:` set improved from 1/8 to 8/8: responses supply the declared or default Content-Type, return the original body bytes, and use the `basic` response type. Page Fetch and XHR also filter cookie-setting headers before exposing the response. This does not complete the separate network CORS matrix.

HTML constraint validation improved from 44/130 to 118/130, including the `min`, `max`, and `step` cases for dates and times. The 12 remaining failures concern the `pattern` attribute. URL (3/4), Web Storage (8/8), and CSS (36/108) were unchanged.

## CSSOM display follow-up

The same five files completed on a debug build with SHA-256 `d41e5da40551a3637ef1f233d0ae4a66d0670fd912845d6415504270a0bb25ab`. The display sample improved from 36/108 to 60/108. For example, `block flow` now reads back as `block` and `flex inline` as `inline-flex`. Inline CSSOM and `CSS.supports()` use the cascade's parser instead of treating arbitrary strings as supported values.

All 48 remaining display failures are values the current Stylo build does not accept: 27 cases involving `run-in`, 14 combining `flow-root` with `list-item`, and 7 other ruby cases. The new API no longer reports those values as supported just because it can store their text. The other four files kept their previous counts; network CORS was not rerun.
