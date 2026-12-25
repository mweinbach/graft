# Graft

A native, GPU-rendered Git client.

There are two builds in this repository:

- **The macOS app**, written in [Blood](https://github.com/anomalyco/blood) with its `ui` package. It needs macOS 15 on Apple silicon.
- **The original Rust app**, built with [Rune](https://github.com/anomalyco/rune) (`4d2daae`). It still provides Windows, Linux and the in-memory browser demo (`web/`), which the Blood app doesn't have.

Both read and write the same settings file.

Mirrors GitHub Desktop's familiar 1:1 layout (50px toolbar, Changes/History sidebar, interactive partial-staging diff gutter, slide-down foldouts, 3-column History pane, worktrees, pull requests, and conflict resolution) using the OpenCode Rune theme (`Inter` + `IBM Plex Mono`, flat hairlines, and critically-damped springs), extended with faster keyboard-driven workflows and recovery tools.

## Highlights

- **Fast, native & concurrent:** Direct native GPU rendering, zero I/O on the UI thread at launch, separate local-git and network/GitHub worker lanes so fetches/clones never stall diffs, generation/sequence tagging to drop stale replies, and live OS dark/light theme sync.
- **Changes, file tree & partial staging:** `git status --porcelain=v2 -z`, collapsible compact **file tree view** with per-folder tri-state staging checkboxes, multi-select actions, interactive click/drag **line- and hunk-level partial staging** (`git apply --cached`) with index restore on commit failure, 50/72-char summary guideline, inline commit error banner, **multi-stash picker** with lazy file loading (`Apply` / `Restore` / `Discard` + untracked stash diffs), Co-Authors with collaborator suggestions, Amend, `#`/`@` autocomplete, read-only **AI commit message generation** via your local OpenCode service (sparkle button or `⌘⇧I`, model configurable in Preferences → AI, defaulting to `opencode/deepseek-v4.1-flash-ultra-fast#low`), and Undo Commit.
- **Virtualized diff viewer:** Unified and 50/50 Split modes, syntax highlighting, word-level intra-line diff highlights, selectable/copyable code, **in-diff search** (`/`) with match counter and jump-to-match, next/prev hunk navigation (`]` / `[`), per-hunk **Copy** and **Discard**, per-file expandable context, Copy Path, hide whitespace, inline conflict resolution banner, Image Diff (2-Up, Swipe, Onion Skin, Difference), and binary/submodule/large-file guards.
- **History, commit graph & rewriting:** Virtualized commit list with **multi-lane commit graph rail**, branch/HEAD/tag pills, **All branches** toggle (`⌘⇧B`), collapsible file tree in commit details, **File History** (`git log --follow`), full-history search, Compare to branch (Behind / Ahead), 3-column commit details, drag-to-squash / reorder / cherry-pick, **reword / fixup / drop**, revert, reset (soft/mixed/hard), detached checkout, and tags (with optional push to remote).
- **Power-user navigation & recovery:** Global **Command Palette** (`⌘K`) with fuzzy search across actions, repositories, branches, worktrees, PRs, and stashes; keyboard-navigable foldouts; **Reflog & Recovery** dialog (`⌘L`) with one-click Checkout / Branch / Reset; and **Git Command Log** (`⌘⇧L`) recording redacted commands, exit codes, durations, and copyable stderr.
- **Branches, Worktrees, Remotes, GitHub & Origin:** Safe-by-default branch delete with explicit force toggle, live merge & rebase conflict preview with branch filter, conflict resolver (inline preview, Open in Editor, Use Ours, Use Theirs, **Use Both**, **Mark Resolved**, Continue, Abort, plus stash conflicts), full Git Worktrees (list, create, switch, rename, lock/unlock, delete, prune), **multi-remote management** (list/add/remove), **Create Pull Request** dialog (`⌘R`, including drafts and Origin **stacked PRs**), Pull Requests & clickable CI Check Runs (with workflow re-run and Origin check-run re-request), `gh` CLI / PAT / GitHub Enterprise authentication, and first-class **Cursor Origin** support (`origin.cursor.com` + staging/test hosts via the `origin` CLI / `origin api`: auto-discovered or browser sign-in, Clone & Publish tabs, `cursor.com/codebase` links, inbound-mirror badges/sync, `origin push local`, `origin repo doctor`, and `origin stack` actions).
- **Cross-platform (Rust app):** macOS (native traffic lights + menu bar), Windows (custom caption buttons + Recycle Bin support), Linux (GNOME-style header controls + FreeDesktop Trash `.trashinfo` + cross-device fallback), and terminal-editor launching inside the configured shell.

## Layout

The Blood app is one package, `package.blood`:

- `src/main.blood`: the window, the menu bar and the main loop.
- `src/app/`: the state, the messages that change it, and the two worker lanes (local Git and network).
- `src/views/`: what each screen, foldout and dialog draws.
- `src/ui/`: colours, fonts, icons and shared controls.
- `src/git/*.blood`: the Git engine, which runs `git` as a subprocess and holds the GitHub, Origin, OpenCode and settings code. It doesn't depend on the UI.
- `native/`: the macOS parts written in Objective-C: menu bar, title bar, right clicks and file watching.
- `assets/`: fonts and icons. After changing `assets/icons`, run `python3 tools/icon_font.py --blood src/ui/icons.blood`.

Tests sit next to the code they check, in `*_tests.blood`.

The Rust app is the Cargo package in the same folders:

- `src/*.rs` and `src/git/*.rs`: the app and its Git engine.
- `src/demo.rs`, `src/web.rs`, `src/web_git.rs`, `web/index.html`: the browser demo.

## Building

`package.blood` pins the Blood version (0.0.23). [Install Blood](https://github.com/anomalyco/blood) and Xcode's command line tools, then:

```sh
blood run                        # open Graft
blood run -- /path/to/repo       # open a specific repository
blood test
blood check && blood lint
```

Render one of the demo scenes to a file:

```sh
blood run -- --scene changes-dark --headless-render out.png --frames 20
```

For the Rust app, `rust-toolchain.toml` pins the version Rune needs:

```sh
cargo run --release
cargo test
```

## Packaging

```sh
scripts/bundle-macos.sh   # dist/Graft.app and dist/Graft.dmg, from the Blood app
scripts/web.sh            # dist/web, the browser demo as static files, from the Rust app
```

The macOS bundle is signed ad hoc unless `SIGN_IDENTITY` is set, and notarized when `NOTARY_PROFILE` is too.

## License

MIT
