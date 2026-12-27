# Git in RR Commander

What the git integration looks like and what its icons mean. Why it is built
this way is in [git-integration.md](git-integration.md) and the
[decision records](adr/index.md) 161 to 176.

It uses the `git` installed on your computer, with your own settings, keys and
saved logins.

![A folder in a git repository](images/git/panel.png)

In a git repository you see:

1. the **git toolbar** under the toolbar;
2. a **sign** on the icon of each file that needs attention;
3. the **State** column, which says the same in words;
4. **paler** names for what `.gitignore` leaves out;
5. at the bottom right the **branch**. `↑1` is one commit to push, `↓2` are two
   to pull (after *Fetch*). Click on it to switch branches.

## Signs on files and folders

| Sign | State | Meaning |
|:-:|---|---|
| <img src="images/git/sign-changed.svg" width="20" alt="dot"> | changed | Changed, and not staged |
| <img src="images/git/sign-staged.svg" width="20" alt="check"> | staged | Goes into the next commit |
| <img src="images/git/sign-mixed.svg" width="20" alt="check, half amber"> | staged + changed | Staged, then changed again |
| <img src="images/git/sign-deleted.svg" width="20" alt="minus"> | deleted | Not there any more, but still in the last commit; *deleted, staged* goes into the next one |
| <img src="images/git/sign-untracked.svg" width="20" alt="plus"> | untracked | New, git does not know it yet |
| <img src="images/git/sign-conflict.svg" width="20" alt="exclamation mark"> | conflict | Both sides of a merge changed it; to be solved by you |
| <img src="images/git/sign-repository.svg" width="20" alt="branch"> | repository | The folder is a git repository of its own |
| *(none, paler)* | ignored | Left out by `.gitignore` |
| *(none)* | *(empty)* | Not changed since the last commit |

A folder shows what matters most of what is in it: a conflict first, then
changed, staged, untracked.

A deleted file or folder is shown paler, and only git's commands work on it:
*Discard* brings it back, *Stage* puts the deletion into the next commit. It goes
away when the deletion is committed.

The signs are the same in a dark theme; the toolbar is light grey there:

<img src="images/git/dark.png" width="600" alt="The same folder in a dark theme">

## Double click and Enter

| On a file that is | they open |
|---|---|
| changed, or deleted | your diff tool: what is staged, or else the last commit, and your file |
| staged, or deleted and staged | your diff tool: the last commit and what is staged |
| new, staged or not | the editor, as F4 does |
| in conflict | your merge tool |

All other files, folders and archives open as always. *Open* in the right-click
menu opens a changed file in its application.

## The git toolbar

It works on the active panel. A button is grey when it has nothing to do; its
tooltip then says why.

| Button | Does | Grey when |
|:-:|---|---|
| <img src="images/git/button-fetch.svg" width="20" alt=""> | **Fetch**: look for news on the server | |
| <img src="images/git/button-pull.svg" width="20" alt=""> | **Pull** | |
| <img src="images/git/button-push.svg" width="20" alt=""> | **Push** | there is no commit to push |
| <img src="images/git/button-stage.svg" width="20" alt=""> | **Stage** the selected files | all their changes are staged, or there are none |
| <img src="images/git/button-unstage.svg" width="20" alt=""> | **Unstage** them | nothing of them is staged |
| <img src="images/git/button-discard.svg" width="20" alt=""> | **Discard** their changes that are not staged; asks, and keeps a copy in the trash | there are none |
| <img src="images/git/button-commit.svg" width="20" alt=""> | **Commit...** | |
| <img src="images/git/button-switch.svg" width="20" alt=""> | **Switch branch...**, or make a new one | |
| <img src="images/git/button-stashsave.svg" width="20" alt=""> | **Save git stash...**: put all changes aside | nothing is changed, or a merge or rebase is not finished |
| <img src="images/git/button-stashlist.svg" width="20" alt=""> | **Apply git stash...**: bring them back, or delete them | |
| <img src="images/git/button-diffhead.svg" width="20" alt=""> | **Compare with last commit** in your diff tool | the cursor is not on a changed file |
| <img src="images/git/button-history.svg" width="20" alt=""> | **File history...** | the cursor is not on a file git knows |
| <img src="images/git/button-showchanged.svg" width="20" alt=""> | **Show changed files** of the repository in the panel; once more, or `[..]`: back to the folder | nothing is changed |
| <img src="images/git/button-openversion.svg" width="20" alt=""> | **Open a version...**: a commit, branch or tag as a folder | |
| <img src="images/git/button-clone.svg" width="20" alt=""> | **Clone a repository...** | |

While a merge or rebase is not finished there are three more:

| Button | Does | Grey when |
|:-:|---|---|
| <img src="images/git/button-resolve.svg" width="20" alt=""> | **Solve conflict...** in your merge tool | the cursor is not on a file in conflict |
| <img src="images/git/button-continue.svg" width="20" alt=""> | **Continue** | conflicts are left |
| <img src="images/git/button-abort.svg" width="20" alt=""> | **Abort**: back to before | |

<img src="images/git/merge.png" width="600" alt="A merge with a conflict">

Outside of a repository all buttons but *Clone* are grey.

## The menu

The same commands, and some more, are in the right-click menu and in
*Commands ▸ Git*. The right-click menu only has what applies to the file.

<img src="images/git/menu.png" width="665" alt="The Git menu of a changed file">

## Committing

A tick stages the file at once; a half tick means staged and changed again.

<img src="images/git/commit.png" width="660" alt="The commit window">

## The history of a file

<img src="images/git/history.png" width="700" alt="The history of a file">

## Settings

*Options ▸ Git*:

- **Git integration** switches all of it on or off. It is on at first.
- The toolbar, the signs, the paler names and the State column can be switched
  off one by one.

Your diff and merge programs are in *Options ▸ Tools*. There are no hotkeys at
first; assign them in *Options ▸ Hot keys* to the commands that begin with
`cm_Git`.

---

The icons on this page are written by the program itself:
`cargo test -p dc-ui pictures_for_the_docs -- --ignored`. The toolbar's are
from [Lucide](https://lucide.dev) (ISC).
