# Otlyra: Tab Sidebar

## Goal

Replace the overlay with a permanent column on the left. Add a section for pinned tabs, then named, collapsible groups. The first release keeps tab organization until quit without changing bookmarks, history, or profiles.

Take the separation between regular and pinned tabs, folders, and the visibility of the active tab in a collapsed folder from [Arc](https://resources.arc.net/hc/en-us/articles/22513842649623-Arc-for-Windows-2023-2026-Release-Notes). Nested folders are manual organization. [Tree Style Tab](https://github.com/piroor/treestyletab#tree-style-tab-aka-tst) builds a different kind of tree based on which tab opened a link. Keep these models separate. Do not add a browser engine, WebView, pages, remote icons, sync, Spaces, or automatic tab closing.

## Sidebar design

- **Column:** 248 logical pixels expanded, 52 compact. Switch to compact when the expanded column would leave less than 360 for content. The sidebar fills the window height. Its header contains the mode toggle; the New Tab button and scrollable list follow. The address and navigation controls stay on the right, above the page. Put Pinned above Tabs without empty sections or duplicate controls. Use `surface_sunken` and one `hairline` divider without an outer frame, shadow, or transparency.
- **Tab row:** 34 high, with an 8-pixel outer inset (`Theme::inset`), 4 between rows, and `Theme::gap` (6) within each row. Use `Theme::radius` (8) and a single-line title in `font_size` (13), elided at the end. An idle row has no fill; use `hover` and `press` when appropriate. Keep `selection` and the short `accent` marker on the active row, including on hover. Give keyboard focus its own outline. Reserve space for close and tab actions so the title does not shift when the buttons appear on hover or focus. Each button target is at least `control_size` (28). Use the existing loading icon, static under Reduce Motion.
- **Compact column:** one 36-pixel-wide control per row (52 minus two 8-pixel insets). Use the first letter of the locally available title, or the existing tab icon if there is no letter. Keep the full title in the tooltip and accessible name. Use lines instead of clipped section titles. Leave the `+` at the top and keep the active marker and focus outline visible. Cmd+W still closes the tab.
- **Groups:** use a 34-pixel header with a disclosure arrow, name, and tab count. Indent members by 12 (two `Theme::gap`s) in the expanded column. Keep the active member visible under the header when collapsed. Keep the disclosure arrow in compact mode and make the name and state available in the tooltip and to screen readers.
- **Drag and drop:** draw one 1-pixel `accent` insertion line. To drop into a group, outline its header instead. Draw no marker at an invalid target. Do not resize rows or add a floating tab preview.
- **Themes and accessibility:** use both palettes from `crates/otlyra-app/src/widget/theme.rs`. Check contrast against the actual fills: at least 4.5:1 for text and 3:1 for important icons and focus outlines. Expose the full tab name and selection in either mode, the group's name and disclosure state, and names for controls. Keep hidden rows out of keyboard traversal. Focus must be visible and not rely on fill color alone. See [WCAG 2.2 contrast guidance](https://www.w3.org/TR/WCAG22/#contrast-minimum).

## Plan

Stages 1–2 expand stages 4–5 of the [privacy plan](BROWSER_PRIVACY_PLAN.md); do not implement them twice. Ship the fixed column with the existing flat list and no profile changes first. Add pinning and groups next.

### Stage 1: Put the sidebar beside the page

- **Implement:** give the expanded column its own space. Keep tabs and New Tab in compact mode. Toggle explicitly with the button or existing shortcut; do not open on hover or close on a page click. Use compact mode temporarily in a narrow window without losing the user's choice. Do not animate width in this stage: avoid relayout on every frame. Keep tab highlights and Reduce Motion.
- **Files:** `crates/otlyra-app/src/ui/sidebar.rs` for both modes and their widths; `ui.rs` in the same crate for controls, focus, scrolling to the active tab, and accessible names. Keep `SelectTabId` and `CloseTabId`.
- **Geometry:** compute one `ContentGeometry` from the full `Viewport` and sidebar width in `crates/otlyra-app/src/browser/threaded.rs`. Send the reduced viewport to the content owner, including through `SurfaceReady` before the first script. In `compose`, put scenes and placeholders to the right of the sidebar. In `send`, convert pointer coordinates to content-local coordinates. Reverse the offset for page context-menu anchors and accessibility in `a11y.rs`: move the document root and system surface controls without copying the tree on each pointer move. Retain capture during drags, match frame acknowledgments to their layer geometry, and invalidate after the sidebar boundary changes.
- **Examples:** the "Window content ownership" section in `docs/interface.md` and `copy_layer` / `frame_complete` in `crates/otlyra-app/src/browser/threaded.rs`. Leave the synchronous `Browser` used by BiDi, MCP, and screenshots unchanged in this stage.
- **Verification:** `cargo test -p otlyra-app --lib`.

### Stage 2: Verify geometry, input, and rendering

- **Implement:** in `crates/otlyra-app/src/browser/threaded/tests.rs` and its `tests/initial_environment.rs`, check the script's first viewport, mode transitions at 1×/2×, clicks and scroll on both sides of the divider, context-menu anchors, and accessibility bounds. A page click must not hide the sidebar. Long lists must scroll. Reordering must preserve the identity of the selected tab. Changing mode should emit one content resize; a stationary sidebar should not request frames.
- **Captures:** use the offscreen `FramePump` with a 1024×768 expanded layout and a 560×640 compact layout, in light and dark at 1×/2×. Include an active, hovered, and focused row, a long title, and an overflowing list. Check the divider, active marker, focus outline, elision before controls, and compact alignment. Verify that hover does not move names or resize rows.
- **Examples:** `page_input_find_and_inspector_survive_the_owner_boundary` and `activation_and_scale_changes_keep_full_content_damage` in `browser/threaded/tests.rs`. `interface_golden` and `window_interaction` alone do not cover the native sidebar.
- **Verification:** `cargo test -p otlyra-app --lib browser::threaded::tests`; `cargo test -p otlyra-app --test interface_golden --test window_interaction`. Before release, check VoiceOver on a desktop and compare `just startup-benchmark 20` with the baseline.

### Stage 3: Add pinned tabs

- **Implement:** add `Tab::pinned` and `Browser::set_tab_pinned(TabId, bool)`. Put pinned tabs in their own section above regular tabs. Pinning moves the tab to the end of its new section without navigation or a new `TabId`. Drag to reorder within the same section. Closing closes the tab; reopening restores its pin with a new `TabId`; duplicating creates a regular tab.
- **Files:** put ordering and edits in `crates/otlyra-app/src/browser/tab_organization.rs` and `browser/tabs.rs`. Update `WindowTab` and `tab_labels` in `browser/threaded.rs` and carry the same `Intent::Organize` edit through the UI projection and content owner. Expose the flag in `TabLabel` in `browser/frame.rs`. Build both sections in `ui.rs` and `ui/sidebar.rs`. Expose Pin Tab and Unpin Tab through tab actions (`UiAction::SetTabPinned`). Update `TabLabel` fixtures in `examples/interface.rs`, `tests/interface_golden.rs`, and `tests/surface_snapshot.rs`. Do not add a disk format.
- **Verification:** `cargo test -p otlyra-app --lib`.

### Stage 4: Test pinned tabs

- **Implement:** cover ordering, closing, reopening, and duplication in `crates/otlyra-app/src/browser/tab_tests.rs`. Cover pinning and selection while the owner is busy and actions for stale `TabId`s in `browser/threaded/tests/action_targets.rs`. Check that moving an open tab neither reloads its page nor clears document focus.
- **Captures:** include both sections and a valid drag target. The line marks one gap, and there is no empty pinned section when all tabs are regular.
- **Verification:** `cargo test -p otlyra-app --lib tab_tests`; `cargo test -p otlyra-app --lib action_targets`.

### Stage 5: Add manual groups of pinned tabs

- **Implement:** add `TabGroupId` and `TabGroup`. Use `UiAction::CreateTabGroup`, `RenameTabGroup`, `MoveTabToGroup`, `SetTabGroupCollapsed`, and `RemoveTabGroup`. Each tab can belong to one named, single-level group. Create and rename groups, move tabs using the menu or by dropping on a group header, and collapse or remove groups. Removal leaves the tabs pinned. The active member stays visible when collapsed. Unpinning clears membership.
- **Files:** keep group state and apply shared edits in `crates/otlyra-app/src/browser/mod.rs`, `browser/tabs.rs`, and `browser/tab_organization.rs`. Route commands by `TabId` or `TabGroupId` and project them into native chrome in `browser/threaded.rs` and `browser/threaded/owner.rs`. Build disclosure controls, menus, and indented rows in `ui.rs` and `ui/sidebar.rs`. Leave `browsingContext.getTree` unchanged: it describes pages and frames, not sidebar organization.
- **Verification:** `cargo test -p otlyra-app --lib`.

### Stage 6: Test groups

- **Implement:** cover moving between groups, unpinning, and removing without closing in `crates/otlyra-app/src/browser/tab_tests.rs`. In `browser/threaded/tests/action_targets.rs`, verify that actions for a removed group do not affect a replacement. In the offscreen window test, check that collapsing never navigates or closes a tab, the active member stays visible, hidden rows cannot take focus, and dropping on a group header moves the tab only after release.
- **Captures:** show expanded and collapsed groups, the active tab in a collapsed group, and a valid group drop target. Check the arrow direction, name, count, indentation, and that only the target header is outlined.
- **Verification:** `cargo test -p otlyra-app --lib`; `cargo test -p otlyra-app --test interface_golden --test window_interaction`.

## Opener tree for regular tabs

### Stage 7: Add the opener tree

- **Implement:** in `crates/otlyra-app/src/browser/tab_tree.rs` and `browser/tabs.rs`, keep ordinary tabs in depth-first order with `opener: Option<TabId>` and `branch_collapsed`. Set the opener when the page context-menu command explicitly opens a link in a new tab; Cmd+T, address-bar commands, duplicates, restored tabs, and automated tab creation stay at the root. Links opened from pinned tabs start a new root. Closing or pinning a parent promotes its children to the nearest live ordinary ancestor or to the root. A drag reorders whole branches among siblings; it does not change the opener.
- **Interface:** in `ui.rs` and `ui/sidebar.rs`, put a separate disclosure control on ordinary parent rows. A collapsed branch keeps only the active tab and its ancestors visible. Give keyboard focus to a visible ancestor when the old row is hidden. Keep pinned tabs and manual groups outside the tree. Carry the same edits through `browser/threaded.rs`; do not expose opener relationships as browsing-context or page permissions.
- **Verification:** `cargo test -p otlyra-app --lib sidebar`.

### Stage 8: Test the opener tree

- **Implement:** in `crates/otlyra-app/src/browser/tab_tests.rs`, cover order, whole-branch reordering, detachment, closing, and reinstating closed tabs as roots. In `browser/threaded/tests.rs`, open links through the actual context menu and fold the branch in both sidebar modes. In `browser/threaded/tests/action_targets.rs`, verify that closing a parent before the window learns about its new child cannot discard the child.
- **Verification:** `cargo test -p otlyra-app --lib tab_tests`; `cargo test -p otlyra-app --lib action_targets`; `cargo test -p otlyra-app --test window_interaction`.

## Follow-up work

Consider nested manual folders only after testing flat groups. If organization is persisted later, keep it in the regular profile, do not serialize temporary `TabId`s, and do not load pages just because state was read.
