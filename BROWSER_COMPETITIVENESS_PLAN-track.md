# Otlyra: Competitiveness Plan Progress

Status: [ ] — incomplete, [X] — complete.

## Stages

[ ] Stage 1: Reproducible browser workflows
[ ] Stage 2: Workflow harness checks
[ ] Stage 3: macOS content sandbox
[ ] Stage 4: Process boundary checks
[ ] Stage 5: Privacy policy
[ ] Stage 6: Network and filesystem privacy checks
[ ] Stage 7: Everyday browsing workflows
[ ] Stage 8: Everyday browsing checks
[ ] Stage 9: Shared MCP and BiDi automation
[ ] Stage 10: Automation client compatibility
[ ] Stage 11: Performance and macOS distribution
[ ] Stage 12: Release readiness

## Notes

- December 1, 2026. Commit `01f3f21` adds the first four local workflows and an automated runner. The [compatibility baseline](docs/browser-compatibility.md) records the current coverage and measurements. Stage 1 stays open until the workflow and reference runs are recorded or their blockers are identified.
- December 1, 2026. Recorded the [table rendering comparison](docs/browser-reference.md) with Chrome for Testing in a temporary profile. Safari was not run.
- December 1, 2026. The expanded journey run passed six headless workflows and one offscreen parity workflow. The iframe keyboard and download probes detected capability gaps; crash recovery is not implemented. The [pinned WPT subset](docs/wpt-baseline.md) reproduced differences in forms, URL, Fetch, and CSS. The full network CORS setup remains pending.
- December 1, 2026. The neighboring Otter checkout advanced to `2dba2c32d`, based on public upstream `55d9c5971`. Otlyra passed `cargo check --locked --offline -p otlyra-app` against it. The browser journeys, WPT results, and [30-launch release baseline](docs/browser-reference.md#release-startup-baseline) were recorded with the previous engine revision. The startup budget was not met.
- December 1, 2026. Otter now matches upstream `55d9c5971` without local commits. The browser built against that revision passes eight local journeys and the runner isolation check. The iframe and form journeys now exercise real browser input and constraints. The runner rejects new or stale expected gaps; the GitHub Rust job still needs the adjacent engine checkout. The WebSocket handshake now rejects requests carrying a web Origin. See the [journey report](docs/browser-compatibility.md) and [WPT follow-up](docs/wpt-baseline.md).
