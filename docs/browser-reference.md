# Browser Reference Runs

## Table rendering

On December 1, 2026, `just reference tests/pages/tables.html 820 1400` produced two 820×1400 screenshots at 1× on macOS 26.7.1 (arm64). The browsers were Otlyra debug at `01f3f21` and Chrome for Testing 156.0.8078.4. The fixture was loaded from disk with no browser chrome.

The comparison found 37,990 different pixels out of 1,148,000 (3.309%). This is a rendering comparison for one fixture. Differences can include font rasterization; the count is not a measure of standards compliance or overall compatibility.

The captures are under `target/screenshots/reference/`: `tables.ours.png`, `tables.reference.png`, and `tables.difference.png`. To repeat the run, point `OTLYRA_REFERENCE` at a wrapper around Chrome for Testing that supplies an empty temporary `--user-data-dir`, disables background networking and sync, and rejects DNS lookups for this local-file test. Delete the temporary directory after the run. Do not reuse the regular Chrome profile.

Safari 27.2 was installed but was not measured. Run a separate comparison using a dedicated Mac with [isolated Safari WebDriver sessions](https://developer.apple.com/documentation/webkit/about-webdriver-for-safari) already enabled. This run did not change Safari's automation preferences.

## Release startup baseline

The December 1, 2026 run used an Apple M3 Pro on macOS 26.7.1, with Otlyra `01f3f21` and the previous Otter revision `d3337f755d77bc3f8686c74604a2b66a515448b5`. Both source trees came from Git archives so the working Otter rebase could not affect the build. The release executable's SHA-256 was `ce3d96a0ce7a868e13f31e129b670f728d4a3255d98c0eb9a8929ae262dda47a`; the build lockfile's SHA-256 was `d0524e349b25b2c951993233fd3cf07bfb57c597ffb598d558ba97dde75ae78c`.

The benchmark used the built-in About page, direct GPU rendering, and a 1024×768 logical window (2048×1536 pixels at 2×). It discarded three warmup launches and measured the next 30.

| Metric | p50 | p95 |
|---|---:|---:|
| Launch to visible window | 150.03 ms | 163.98 ms |
| Launch to first frame | 249.05 ms | 267.55 ms |
| Visible window to first frame | 99.48 ms | 113.46 ms |

Both launch metrics exceeded the dedicated runner's budget. This is a local baseline, not a passing release gate. The budgets were not changed.

```sh
python3 tools/startup-benchmark.py --binary target/release/otlyra --samples 30 \
  --output target/qa/stage1-startup-release.json
```
