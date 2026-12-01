# Otlyra: privacy plan progress

Status: [ ] — incomplete, [X] — complete.

## Stages

[X] Stage 1: Rules and initial network test
[X] Stage 2: Profile separation
[X] Stage 3: Isolation checks and network retest
[ ] Stage 4: Tab sidebar
[ ] Stage 5: Sidebar checks
[ ] Stage 6: Unified policy for requests and site data
[ ] Stage 7: Network policy checks
[ ] Stage 8: Navigation protection and data controls
[ ] Stage 9: Pre-release checks
[ ] Stage 10: Threshold for leaving experimental mode

## Notes

- December 1, 2026. The initial network test and its limitations are recorded in [docs/privacy.md](docs/privacy.md). Local startup measurement: 20 runs of a debug build with CPU rendering, with p50/p95 of 247/334 ms to the window and 462/653 ms to the first frame. This was not a release-build measurement or a check against the dedicated runner's thresholds.
- December 1, 2026. Disposable modes do not open the regular profile. Localhost integration tests and two native macOS tests passed. The network retest gave the same result. Storing a real key in the user's Keychain was not verified; test keys were used to encrypt and read the data back.
- Added tab commands to MCP, process shutdown through BiDi, and the built-in `about:automation` help page. Opening the help page makes no network requests.
- Groups, nested folders, tab trees, and sidebar design requirements are covered in [BROWSER_SIDEBAR_PLAN.md](BROWSER_SIDEBAR_PLAN.md).
- The first version of the sidebar is in place: a persistent column and a narrow mode, neither of which covers the page. Verified the initial content size, input, accessibility, and screenshots in both themes at 1× and 2× scales. Native launches passed with both CPU and GPU rendering. The sidebar mode still resets on exit; manual VoiceOver checks and a release-build benchmark are pending.
- The sidebar now has session-only pinned tabs and collapsible groups. The [sidebar plan](BROWSER_SIDEBAR_PLAN.md) keeps the opener tree separate, and the [browser roadmap](BROWSER_COMPETITIVENESS_PLAN.md) covers the content sandbox, compatibility checks, and automation.
