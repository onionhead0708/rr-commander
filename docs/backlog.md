# Backlog — enhancement requests

Small enhancements and UI fixes requested by the user, to be picked up
later. Bigger work belongs in `PLAN.md` (phases); a decision taken while
doing an item gets an ADR in `docs/adr/`.

How to use this file:
- One `##` section per request: what was asked (user's wording kept),
  then "Notes" with what exists today and where to start.
- Status in the heading: `[open]`, `[in progress]`, `[done YYYY-MM-DD]`.
  When done, add the commit/ADR, and leave the entry here.
- Upstream file references are to `../doublecmd` and should be checked
  there before porting (it was not checked out when these were written).

---

## B-001 Extract dialog: "separate subfolder" checked by default [done 2026-12-18]

Done: ADR-000097 (on by default, the dialog remembers the last choice).

Requested 2026-12-16.

> When the popup to extract packed files appears, there is an option
> "Unpack each archive to a separate subfolder (name of the archive)
> (Alt+1)". Please set it to true by default.

Notes:
- The checkbox is built in `crates/dc-ui/src/operations.rs` (~line 875) with
  a hard-coded `false`; the plan is made by `ops::plan_extract_archives`
  (`crates/dc-ui/src/ops.rs` ~525/581).
- Decide: just flip the default, or keep the last choice / add an option.
  Upstream's extract dialog (`src/fextractdlg.pas`) remembers the value in
  its config — check, and an imported `doublecmd.xml` should win.

## B-002 Drive line above the tabs like Double Commander [done 2026-12-18]

Done: ADR-000098 (show/hide options and SFTP free space later).

Requested 2026-12-16.

> Above the tab bar there are now 2 buttons "/", "~". It should align with
> Double Commander: the left panel has "\*", "/", "..", "~", "<" buttons,
> the right panel "\*", "/", "..", "~", ">". These buttons should be on the
> right-hand side of the panel like in Double Commander, the free disk
> space in the middle, and the name of the disk / site shown.

Notes:
- Today: `Workspace::render_drive_bar` (`crates/dc-ui/src/workspace.rs`
  ~1482) draws one button per drive (on Linux `/` and `~`).
- Upstream layout (`src/fmain.lfm`, `pnlLeftTools` / `pnlRightTools`):
  drive button/combo (disk or site name), drive info label (free / total
  space), then `btnLeftDirectoryHotlist` `*`, `btnLeftRoot` `/`,
  `btnLeftUp` `..`, `btnLeftHome` `~`, `btnLeftEqualRight` `<`
  (right panel: `>`). Map them to the existing commands
  (`cm_DirHotList`, `cm_ChangeDirToRoot`, `cm_ChangeDirToParent`,
  `cm_ChangeDirToHome`, `cm_TargetEqualSource`/`cm_LeftEqualRight`…).
- Free space must be read off the UI thread (statvfs via dc-platform /
  the VFS), refreshed on directory change; remote sites may have none.
- Upstream has options to show/hide these (`gDriveBar*`,
  `gDrivesListButton`, `gDirectoryHotlist`…) — consider importing them.

## B-003 Folder tabs: double click and scrolling [done 2026-12-18]

Done: double click beside the tabs opens a new tab; `<` `>` arrows
when the tabs do not fit; the selected tab is kept in view.

Requested 2026-12-16.

> Double click on a tab closes the tab. Double click on the area of the
> tab bar that is not a tab creates a new tab with the current folder. If
> there are too many tabs, there should be left and right buttons to
> scroll the tab bar.

Notes:
- Double click on a tab → close: already done (ADR-000096,
  `[folder-tabs] double_click`, default `CloseTab`; tab row in
  `workspace.rs` ~1570). Check it works as expected; nothing to do
  otherwise.
- Double click on empty tab-row space → new tab (like `cm_NewTab` on the
  active panel's current folder). Upstream does this in
  `src/ufileviewnotebook.pas` (double click outside a tab).
- Overflow: the tab row (`workspace.rs` ~1534, plain flex row) just runs
  off the panel today; add scroll-left/right
  arrows (upstream: one-row tab control with arrows; it also has a
  "multiple lines" option, `tb_multiple_lines`). Keep the selected tab
  scrolled into view.

## B-004 Toolbar button to compare [done 2026-12-18]

Done: ADR-000099 (`cm_CompareContents`; the user meant compare by
contents). A bar the user changed keeps its buttons: add it there with
the toolbar editor.

Requested 2026-12-16.

> On the icon toolbar there should be an icon to run the comparison.

Notes:
- Compare by contents exists (`crates/dc-ui/src/compare.rs`); the default
  toolbar list (`crates/dc-config/src/toolbar.rs` ~55) already has
  `cm_SyncDirs` (synchronize directories) but no `cm_CompareContents`.
- Clarify with the user which comparison is meant (probably
  `cm_CompareContents`), add it to the default list and give it an icon.
- Users with an existing toolbar config won't see a new default button;
  decide whether to add it or just document it.

## B-005 Open .xlsx with Excel, not as an archive [done 2026-12-23]

Done: ADR-000129 (also `.docx`, `.odt`, `.ods`, `.odp`, `.epub`; Ctrl+PgDn
still goes into them).

Requested 2026-12-23.

> In Mac, when i double clicked on the xlsx file, it will open it like a zip
> file. I would like to open it with the installed Microsoft Excel program.

## B-006 Drive bar and drive button like Double Commander [done 2026-12-23]

Done: ADR-000130.

Requested 2026-12-23.

> In double commander, there is an extra driver bar for user to select the
> driver. And in the driver info bar, it show the current drive and click on
> that will show the info of the drive and allow user to select a different
> driver.

## B-007 Hotlist under the "\*" button [done 2026-12-23]

Done: ADR-000130. Ctrl+D still opens it at the top left of the file list.

Requested 2026-12-23.
