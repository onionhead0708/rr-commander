# Git integration — analysis, design and plan

**How it looks, with pictures of the UI and all icons: [git.md](git.md).**

Status: **G1 to G6.8 are built**, and a git toolbar with new status signs
([173](adr/adr-000173.md)) (2026-12-26, [ADR-000172](adr/adr-000172.md),
[161](adr/adr-000161.md), [162](adr/adr-000162.md), [164](adr/adr-000164.md), [165](adr/adr-000165.md)). The choices marked *(user)* were made by the user on that day.

## 1. What was asked

1. A tiny icon in the bottom right corner of files and folders in a git
   repository, showing their status.
2. Simple operations: stage, unstage, pull, commit, push, discard.
3. Differences in the external diff tool: the working file, or the staged one,
   against the one in the repository.

All three are possible, on Linux, macOS and Windows, without changing the
GPUI fork.

## 2. What is there already

| Needed | Exists | Missing |
|---|---|---|
| Place for the icon | `icon_place` (`panel/views.rs`) for columns and brief view, the frame in `render_thumbnail` | a small mark over it |
| Status that comes in after the listing | `load_comments` (`panel.rs`) does just this for comments | the same for git |
| Starting `git` | `dc_core::host::command`: Flatpak, and no console window on Windows | keeping output, cancelling |
| Diff tool | `run_differ` (`compare.rs`), with the Options page and the search for known tools | files with the old contents |
| Menu, hotkeys, toolbar | `cm_*` commands, submenus (`open_menu_with`), Explorer's menu with our entries | new commands |
| Notice changes | `LocalWatch`, one folder, not below it | watching the git folder |
| Trash | `dc-vfs-trash` | — |

## 3. The `git` program or a library

**Decision: run the user's `git`.**

| | `git` program | `git2` (libgit2) | `gix` (pure Rust) |
|---|---|---|---|
| Sign-in for push and pull (SSH config, credential helpers) | as in the terminal | ours to rebuild | ours to rebuild |
| Hooks, signing, LFS | work | mostly not | partly |
| Commit, merge, rebase, push | complete | mostly | not complete |
| New dependencies | none | C library | many crates |
| Works without git installed | no | yes | yes |

Someone with a repository to work on nearly always has git. Without it the
feature stays off and nothing else changes. The parser is separate from what
runs git, so a library could take over the status later if speed asks for it.

Speed, measured with git 2.43 on the Linux build container: 100,000 files in
1,050 folders take 0.11 s for the whole status and 0.03 s for one folder; this
repository takes 0.006 s. A cold disk, Windows and network drives are slower
and not measured.

Oldest git to support: 2.26 (2020), for `--pathspec-from-file`.

## 4. Status icons

Only what needs attention gets a mark, and ignored files are dimmed *(user)*. Shape and colour both differ,
so that they can be told apart without seeing colours.

| Status | Mark | In a folder's mark |
|---|---|---|
| Conflict | <img src="images/git/sign-conflict.svg" width="16" alt=""> red tile with `!` | 1st, wins over all |
| Changed, not staged | <img src="images/git/sign-changed.svg" width="16" alt=""> amber tile with a dot | 2nd |
| Staged and changed again | <img src="images/git/sign-mixed.svg" width="16" alt=""> tick, half green, half amber | 2nd, as "changed" |
| Staged | <img src="images/git/sign-staged.svg" width="16" alt=""> green tile with a tick | 3rd |
| Deleted | <img src="images/git/sign-deleted.svg" width="16" alt=""> red tile with `-`, the row is dimmed | as "changed" or "staged" |
| Untracked | <img src="images/git/sign-untracked.svg" width="16" alt=""> violet tile with `+` (blue is lost on blue folders) | 4th |
| Ignored | none, the row is dimmed | none |
| Unchanged | none | none |

- 11 logical pixels over the 16-pixel icon, with a thin light or dark edge; in
  thumbnails 16 pixels in the corner of the frame.
- A folder shows the strongest status below it. A deleted file
  has a row of its own that only git's commands work on (ADR-000175).
- A folder that is itself a repository gets a small git mark (<img src="images/git/sign-repository.svg" width="16" alt="">). That needs only
  a look for `.git` in it. Its status is not read: a folder of 200 projects
  would start 200 processes.
- **Ignored** files and folders (`.gitignore`, `.git/info/exclude`, the user's
  global list) are drawn paler, icon and text, in all views. They keep the
  colour of their file type, only fainter. Selected rows and the cursor's row
  keep their full text colour, so that they stay readable. Inside an ignored
  folder (`target`, `node_modules`) everything is dimmed. A tracked file is
  never dimmed, even if a pattern matches it. An option turns it off.
- The tooltip says it in words ("Staged, changed again").
- The line under the panel gets the branch and its distance:
  `main ↑2 ↓1`, or `merging`, `rebasing`.

### Reading it

```
git --no-optional-locks -c core.fsmonitor=false status
    --porcelain=v2 -z --branch --ignored=matching
    --ignore-submodules=dirty --no-renames
```

- We look for `.git` upwards ourselves (a folder, or a file in worktrees and
  submodules). Outside a repository no process is ever started.
- One status for the whole repository, kept once per root and shared by all
  tabs. In a subfolder the known status is shown at once, and read again.
- `--no-optional-locks` matters: a plain `git status` rewrites the index,
  which would wake our own watcher again and again, and could get in the way of
  a git running in a terminal. Tested: with the option the index stays.
- `--ignored=matching` names an ignored folder once (`! target/`) and not every
  file in it. An ignored folder with 100,000 files makes no difference that can
  be measured (2 ms).
- The listing never waits. Marks appear when they are known; the old ones stay
  until then.
- One run at a time per repository; changes during it cause one more.
- Off by default on network mounts. Not in archives, on servers or in plugins.

### When it is read again

- the shown folder changes (existing watcher);
- the git folder changes (`index`, `HEAD`, `MERGE_HEAD`), which notices a
  commit or `git add` in a terminal;
- the window becomes active, for changes deep in subfolders, which nothing
  watches;
- after our own operations, and with Refresh.

At most about one a second, less often if a status takes long.

## 5. Operations

New commands, for the menu, hotkeys and toolbar like any other. The prefix is
`cm_Git…`: "Stash" is already the name of our file collection
(`cm_AddToStash`).

| Command | Does | Works on |
|---|---|---|
| `cm_GitStage` | `git add -A` | selection, folders too |
| `cm_GitUnstage` | `git reset -q` | selection |
| `cm_GitDiscard` | trash, then `git restore` | selection |
| `cm_GitCommit` | opens the commit window | repository |
| `cm_GitPull` | fetch, then fast-forward or a question | repository |
| `cm_GitPush` | `git push` | repository |
| `cm_GitDiffHead`, `cm_GitDiffIndex`, `cm_GitDiffStaged` | section 6 | cursor |

They are in a **Git** submenu of the right-click menu, only inside a
repository and only those that apply. No default hotkeys at first.
On Windows they join our entries in Explorer's menu, where TortoiseGit's own
entries should also appear, if installed.

Paths go through standard input (`--pathspec-from-file=- --pathspec-file-nul`)
with `GIT_LITERAL_PATHSPECS=1`: no limit on the number of files, and a file
called `*` means itself. Tested, as was `reset` in a repository without
commits, where `git restore --staged` fails. Unstaging a renamed file has to
name its old path as well.

### Discard *(user: ask, keep a copy in the trash)*

1. A question with the number and names of the files.
2. Changed files are moved to the system's trash, then
   `git restore` brings back the staged version. Untracked files only go to
   the trash.
3. Before anything moves, check that git can bring each file back. If the
   trash does not take a file (some network drives), stop and ask before
   deleting for good.

Only what is **not staged** is discarded; what is staged stays. A file with
only staged changes gets the hint to unstage first. Files in conflict are left
out.

### Commit window *(user)*

A window of its own, like Synchronize directories:

- all changed files with status, also deleted and renamed ones; the tick stages
  and unstages at once, a half tick is "staged and changed again";
- Enter or double click compares, `Del` discards;
- message of several lines, **Amend** (fills in the last message, warns if it
  is already pushed), **Commit**, **Commit & Push**;
- it commits exactly what is staged, so it agrees with the terminal;
- what hooks print is shown if the commit fails, and the message is kept.

The message goes in through standard input (`git commit -F -`).

### Pull *(user: stop and ask)*

`git fetch`, then `git merge --ff-only`. If both sides have commits: **Merge**,
**Rebase** or **Cancel**, with the number of commits on each side. Without an
upstream branch it says so. A conflict leaves the files marked, and the menu
gets "Abort merge" or "Abort rebase".

### Push

`git push`. For a branch without upstream it offers to create it
(`-u origin <branch>`, a choice if there are several remotes). If the remote
is ahead, it offers Pull. **There is no force push.**

### Signing in

The user's SSH agent and credential helpers do the work. We set
`GIT_TERMINAL_PROMPT=0` and give git no terminal, so it fails instead of
waiting for an answer nobody can type. The error then comes with **Run in
terminal**, which does the same command there. Asking for passwords ourselves
(`GIT_ASKPASS`) can come later.

Fetch, pull and push show that they run and can be stopped. A commit or merge
is not killed halfway.

## 6. Differences

| Menu | Left | Right |
|---|---|---|
| Compare with last commit | `HEAD` | working file |
| Compare with staged | staged | working file |
| Compare staged with last commit | `HEAD` | staged |

- The old version is written to a private temporary folder, read-only, as
  `…/HEAD/panel.rs` or `…/staged/panel.rs`, so the tool's title tells
  which is which. Then the existing `run_differ`.
- It is read with `git cat-file --filters`, not `git show`: only then are line
  ends converted as in the working file. Tested: with `git show`, a file with
  `eol=crlf` differs in every line.
- The working file is the real one, so it can be edited in the tool.
- New files are compared with an empty one, renamed ones with their old path.
- Folders, or several files: the changed files only, as two folders in the
  tool's folder mode. These are copies, so read-only on both sides.
- Submodules are left out.

## 7. Safety: repositories from others

`git status` can **run programs named in the repository's own `.git/config`**.
Tried here, all three work with a plain status:

- `core.fsmonitor`: switched off by our `-c core.fsmonitor=false`.
- In a partial clone, a missing object is fetched with a program or address the
  repository names: no protocol is allowed (`GIT_ALLOW_PROTOCOL=`).
- `filter.<name>.clean` with a line in `.git/info/attributes`: still runs.

With automatic icons, *looking into* an unpacked zip would be enough. git's
own check (`safe.directory`) is about folders of other users, so it does not
help here.

**Decision:** before the first status, read the repository's own configuration
(reading runs nothing). If it names filter programs, there are no marks until
the user says once that they trust this repository; it is remembered by path.
Filters from the user's own configuration (a usual `git lfs install`) are not
affected. The same question comes before comparing and before the first
commit, since hooks run then. Staging, unstaging and discarding switch hooks
off instead.

git's refusal of folders of other users is shown as it is. We never change
`safe.directory`.

## 8. Differences between systems

- **macOS:** `/usr/bin/git` may only be a stub that opens the installer of
  Xcode's tools, so ask `xcode-select -p` first. Apps started from the Finder
  do not have Homebrew on the `PATH`: add `/opt/homebrew/bin` and
  `/usr/local/bin`, or git-lfs and credential helpers are not found.
- **Windows:** no console window (`host::command` sees to it); git's paths have
  `/`; Git for Windows brings its credential manager.
- **Flatpak:** git runs on the system through `host::command`, which has to
  carry our variables. Temporary files must be where the system sees them.
- **File names that are not UTF-8** (Linux): paths stay bytes. `run_differ`
  turns paths into text today, so such names cannot be compared.

## 9. Structure

```
crates/dc-git         no UI, like the other crates
  repo.rs             find the root and git folder, trust
  run.rs              start git: variables, output, cancel
  status.rs           parse porcelain v2, sum up folders
  actions.rs          stage, unstage, discard, commit, pull, push
  blob.rs             old versions into temporary files
crates/dc-ui/src/git.rs          shared state per repository, commands, menu
crates/dc-ui/src/git_commit.rs   the commit window
crates/dc-config                 [git] settings
```

Settings, on an Options page "Git": use git (on), marks (on), dim ignored files (on),
on network drives
(off), path of git (empty: search), trusted repositories.

Tests: the parser on fixed bytes; everything else on real repositories in
temporary folders with a local bare one as remote, on all three systems, with
no user configuration (`GIT_CONFIG_GLOBAL`, `GIT_CONFIG_NOSYSTEM`). One test
per case of section 7 that the program did *not* run.

## 10. Phases

Each can be used and released by itself.

| | Content | Size |
|---|---|---|
| **G1** Icons *(done)* | `dc-git` with status and trust, marks in all views, ignored files dimmed, branch in the status line, settings | large |
| **G2** Compare *(done)* | the three comparisons for single files, Git submenu | small |
| **G3** Local operations *(done)* | stage, unstage, discard | medium |
| **G4** Commit *(done)* | commit window, amend | large |
| **G5** Remote *(done)* | fetch, pull, push, Commit & Push, abort merge/rebase, run in terminal | medium |
| **G6** More | in steps G6.1 to G6.8, section 13 *(user)* | large |

G2 comes before G3 because one wants to see a change before staging or
discarding it.

## 11. Further ideas

Good value for little work:
- **Show changed files** (once more, or `[..]`: back to the folder): all of them in the panel as a flat list, as search
  results are shown today. Copy, view, pack only what changed.
- **State column** *(user; done, [ADR-000163](adr/adr-000163.md))*.
- **Switch branch** by a click on the branch name.
- **Add to .gitignore**.
- **Mark changed files** in the panel, for use with every other command.
- **Copy the web address** of a file (GitHub, GitLab).
- **Clone** into the current folder.

Bigger:
- **A commit, branch or tag as a folder** (`git://` as a file source, like an
  archive): browse old versions, copy files out with F5, compare a branch with
  the working folder in Synchronize directories. This fits a twin-panel manager
  better than anything a git client offers.
- History of a file, with comparing and restoring old versions.
- git's stash, worktrees, submodules.
- Conflicts in a three-way merge tool.

Not planned: staging parts of a file, a commit graph, interactive rebase, force
push. Git clients do these better; a command to open the user's own is enough.

## 12. Risks

| Risk | Answer |
|---|---|
| Very large repositories, slow disks | never blocks; slower refresh; can be switched off |
| Work lost by Discard | trash, question, check beforehand |
| Programs run by foreign repositories | section 7 |
| Changes deep in subfolders seen late | read again when the window becomes active |
| git's messages change or are translated | decide by exit code and porcelain output with `LC_ALL=C`, not by text |

## 13. Phase G6 *(user)*

The user chose all of the below, the small ones first, folders compared in
Synchronize directories, and an external program for conflicts. Each step can
be released by itself.

| | Content | Size |
|---|---|---|
| **G6.1** *(done)* | Switch branch | small |
| **G6.2** *(done)* | Show changed files, mark changed files | small |
| **G6.3** *(done)* | Add to `.gitignore` | small |
| **G6.4** *(done)* | Clone, copy web address | small |
| **G6.5** *(done)* | External merge tool for conflicts | medium |
| **G6.6** *(done)* | git's stash | medium |
| **G6.7** *(done)* | Commit, branch or tag as a folder; compare folders with it | large |
| **G6.8** *(done)* | History of a file | medium |

G6.5 comes early because pulls (G5) bring conflicts now. G6.8 comes last
because it opens old versions, which G6.7 makes possible.

### G6.1 Switch branch

`cm_GitSwitch`, or a click on the branch under the panel (which still asks for
trust in a repository not trusted). A list with the last used branches first,
then those that only a server has, and "New branch...". `git switch`, never
with `--force` or `--discard-changes`: if changes are in the way git refuses,
and its message is shown, with G6.6 also an offer to stash. A branch of a server
gets one here that follows it. Refused during a merge or rebase. Runs filters
and `post-checkout`, so it asks for trust as pull does.

### G6.2 Show and mark changed files

`cm_GitShowChanged` puts them all in the panel through
`FilePanel::show_results`, as Find Files does; `cm_GitMarkChanged` selects those
of the current folder. Deleted files are rows only git's commands work on.

### G6.3 Add to .gitignore

For untracked files: this file, all with this extension, or this folder.
Written to the `.gitignore` at the root, with a question that shows the lines.
Special characters (`*?[\!#`, spaces at the end) are escaped, the line ends of
the file are kept. For tracked files it says that ignoring has no effect.

### G6.4 Clone and web address

- `cm_GitClone` asks for the address (filled in from the clipboard if that has
  one) and the folder, and runs as an operation like fetch. A clone that was
  stopped is removed only if the folder is ours. `--no-recurse-submodules`.
- `cm_GitCopyWebAddress`: from the server's address, for GitHub, GitLab,
  Bitbucket and Codeberg, with the current commit so that the link stays valid.
  Not possible if that commit is not pushed, which it says. No connection is
  made.

### G6.5 External merge tool

git keeps three versions of a file in conflict (base, ours, theirs). We write
them to temporary files, as for comparing (`dc_git::blob`), and start the
program with them and the user's file as the place for the result. What is
needed:

- **Its arguments.** Every program wants them differently, so each known one
  gets its own, as in git's `mergetools`: Meld `--output=RESULT OURS BASE
  THEIRS`, KDiff3 `-o RESULT BASE OURS THEIRS`, WinMerge `-u -e OURS THEIRS
  RESULT`. OxideMerge `OURS BASE
  THEIRS -o RESULT`. For others, a setting **Options ▸ Tools
  ▸ Merge** with `{base} {ours} {theirs} {result}`; empty means the differ, if
  that is one we know. `[merge]` of the user's git configuration is not run.
- **Waiting.** `run_differ` starts a program and forgets it. Here we wait for
  its end, off the UI thread. Some hand over to a running window and end at
  once, so the end alone proves nothing: if the file was changed and has no
  conflict marks left, we ask "Mark as resolved?", else nothing happens.
- **Safety.** The file as it was goes to the temporary folder first.
- **No three versions.** If one side deleted the file, there is nothing to
  merge: we ask "Keep the file" or "Delete it".
- During a rebase "ours" and "theirs" are the other way round. We name the
  branch or commit in the titles, where the program can show them.

In the menu of a file in conflict, and as Enter in the commit window.

### G6.6 git's stash

- `cm_GitStashSave`: a message, and "with new files" (on). `git stash push`.
- `cm_GitStashList`: the entries with date and message; Apply, Apply and
  remove, Delete (asks; it cannot be brought back).
- A conflict while applying leaves the entry there, as git does.
- Switching a branch offers it when changes are in the way.
- "Stash" is already our file collection. These are always called **git stash**.

### G6.7 A commit as a folder *(done)*

- `cm_GitOpenVersion`: choose a branch, tag, one of the last commits, or type a
  name. The panel shows `git://REPOSITORY@VERSION/folder`, read-only.
- A new crate-internal file source over `git ls-tree` and one running
  `git cat-file --batch`, and a new `Location::Git`. The version is resolved to
  its commit when it is opened, so it does not change below the user.
- Works as with archives: F3, F5 out, Find Files, comparing a file, Synchronize
  directories. Not F4, F6, F7, F8.
- **Not through an archive** (`git archive`, then our zip): tried; it leaves out
  what has `export-ignore`, changes files with `export-subst`, and packs
  everything first (141 MB and 1 s for 50,000 files, against 8 ms for one
  folder with `ls-tree`).
- git has no times for files. All get the time of the commit, so Synchronize
  directories has to compare by content here.
- Line ends: files come out as git would check them out (`--filters`), or every
  file differs on Windows. That can run filter programs: trust, as in section 7.
- **Compare a folder:** "Compare folder with last commit" opens Synchronize
  directories with both sides filled in, by content. Copying goes only from the
  commit to the folder.

### G6.8 History of a file *(done)*

A window with the commits that changed the file (`git log --follow`, read in
parts): date, author, title. Enter compares that version with the user's file,
another key with the version before it. "Bring back" writes the old version
over the file; the user's goes to the trash first, as with Discard. "Open that
version as a folder" uses G6.7.
