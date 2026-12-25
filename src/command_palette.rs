//! Spotlight / VS Code-style global command palette (`⌘K` / `Ctrl+K`).

use crate::git::{BranchKind, DiffLayoutMode, ThemePreference};
use rune::{
    Color, Cursor, El, Icon, Key, KeyEvent, ScrollSpec, Transition, Tx, col, icon, row, text,
    text_input,
};

use crate::icons;
use crate::state::{AppState, BgCommand, ContextMenuAction, Dialog, Foldout, SidebarTab};
use crate::theme::{
    self, FONT_SM, FONT_SM_NUM, FONT_UI, FONT_UI_MEDIUM, FONT_XS, GitTheme, HOVER_IN, HOVER_OUT,
    RADIUS, RADIUS_SM, SPRING_POPOVER,
};
use crate::toolbar;

const PALETTE_WIDTH: f32 = 560.0;
const PALETTE_TOP: f32 = 84.0;
const PALETTE_RADIUS: f32 = 10.0;
const ROW_HEIGHT: f32 = 36.0;
const LIST_PAD: f32 = 6.0;
const ROW_GAP: f32 = 1.0;
const LIST_MAX_HEIGHT: f32 = 380.0;
const MAX_RESULTS: usize = 50;

#[derive(Clone, Debug)]
enum PaletteAction {
    Fetch,
    Pull,
    PullRebase,
    Push,
    CommitChanges,
    GenerateCommitMessage,
    ToggleAmend,
    NewBranch,
    MergeOrRebase,
    CreatePullRequest,
    StashAll,
    DiscardAll,
    ShowChanges,
    ShowHistory,
    ToggleSplitDiff,
    ToggleFileTree,
    ToggleCommitGraph,
    ToggleAllBranches,
    ToggleHideWhitespace,
    FindInDiff,
    OpenReflog,
    OpenCommandLog,
    PruneWorktrees,
    NewWorktree,
    RepositorySettings,
    Preferences,
    AiCommitModelSettings,
    SetTheme(ThemePreference),
    NewRepository,
    AddLocalRepository,
    CloneRepository,
    OpenInEditor,
    OpenInTerminal,
    ViewOnGitHub,
    OriginSyncMirror,
    OriginPushLocal,
    OriginRepoDoctor,
    OriginStackAction(&'static str),
    LoginOriginBrowser,
    DiscoverOriginAccount,
    KeyboardShortcuts,
    SelectRepository(crate::git::RepoId),
    SwitchBranch {
        name: String,
        is_remote: bool,
    },
    SwitchWorktree(std::path::PathBuf),
    CheckoutPullRequest {
        number: u64,
        head_ref: String,
        head_sha: String,
        head_repo_clone_url: Option<String>,
    },
    ViewStash(usize),
}

struct PaletteEntry {
    icon: &'static Icon,
    category: &'static str,
    title: String,
    subtitle: String,
    shortcut: Option<&'static str>,
    action: PaletteAction,
}

fn mod_key(mac: &'static str, other: &'static str) -> &'static str {
    if theme::mac_keys() { mac } else { other }
}

fn is_word_boundary(prev: char) -> bool {
    matches!(prev, '/' | '-' | '_' | ' ' | ':')
}

/// Case-insensitive fuzzy subsequence scorer.
/// Returns `Some(0)` for an empty query; higher scores indicate tighter/earlier matches.
fn fuzzy_score(query: &str, haystack: &str) -> Option<i32> {
    if query.is_empty() {
        return Some(0);
    }
    let q_chars: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    let h_chars: Vec<char> = haystack.chars().flat_map(char::to_lowercase).collect();

    let mut qi = 0usize;
    let mut score = 0i32;
    let mut consecutive = 0i32;
    let mut last_match: Option<usize> = None;

    for (hi, &hc) in h_chars.iter().enumerate() {
        if qi == q_chars.len() {
            break;
        }
        if hc == q_chars[qi] {
            let mut bonus = 10;
            if hi == 0 {
                bonus += 18;
            } else if is_word_boundary(h_chars[hi - 1]) {
                bonus += 12;
            }
            if last_match == Some(hi.wrapping_sub(1)) {
                consecutive += 1;
                bonus += 8 + consecutive * 3;
            } else {
                consecutive = 0;
                if let Some(prev) = last_match {
                    let gap = (hi - prev - 1) as i32;
                    bonus -= gap.min(8);
                }
            }
            score += bonus;
            last_match = Some(hi);
            qi += 1;
        }
    }

    if qi == q_chars.len() {
        // Slightly prefer shorter haystacks on tie.
        Some(score - (h_chars.len() as i32 / 8))
    } else {
        None
    }
}

fn entry_score(query: &str, entry: &PaletteEntry) -> Option<i32> {
    if query.is_empty() {
        return Some(0);
    }
    let title_score = fuzzy_score(query, &entry.title);
    let sub_score = fuzzy_score(query, &entry.subtitle).map(|s| s / 2);
    let cat_score = fuzzy_score(query, entry.category).map(|s| s / 3);
    match (title_score, sub_score, cat_score) {
        (None, None, None) => None,
        (t, s, c) => Some(
            t.unwrap_or(i32::MIN / 4)
                .max(s.unwrap_or(i32::MIN / 4))
                .max(c.unwrap_or(i32::MIN / 4))
                + i32::from(t.is_some()) * 40,
        ),
    }
}

fn build_entries(s: &AppState) -> Vec<PaletteEntry> {
    let repo = s.selected_repo();
    let has_repo = repo.is_some();
    let missing = repo.is_some_and(|r| r.missing);
    let has_present_repo = has_repo && !missing;
    let has_remote = repo.is_some_and(|r| r.remote_url.is_some());
    let has_github = repo.is_some_and(|r| r.github_owner_repo().is_some());
    let is_origin = repo.is_some_and(|r| r.is_origin());
    let is_inbound_mirror = repo.is_some_and(|r| r.is_origin_inbound_mirror());
    let forge_name = repo.map(|r| r.forge_name()).unwrap_or("GitHub");
    let has_changes = !s.status.files.is_empty();
    let idle = s.progress.is_none();
    let has_branch =
        s.status.current_branch.is_some() && !s.status.is_detached && !s.status.is_unborn;

    let mut entries = Vec::with_capacity(64);
    let mut push = |icon: &'static Icon,
                    category: &'static str,
                    title: &str,
                    subtitle: &str,
                    shortcut: Option<&'static str>,
                    action: PaletteAction| {
        entries.push(PaletteEntry {
            icon,
            category,
            title: title.to_string(),
            subtitle: subtitle.to_string(),
            shortcut,
            action,
        });
    };

    // Actions
    if has_remote && !missing && idle {
        push(
            &icons::SYNC,
            "Action",
            "Fetch",
            "Download objects and refs from origin",
            Some(mod_key("⌘⇧F", "Ctrl+Shift+F")),
            PaletteAction::Fetch,
        );
        push(
            &icons::ARROW_DOWN,
            "Action",
            "Pull",
            "Fetch and merge changes from origin",
            Some(mod_key("⌘⇧P", "Ctrl+Shift+P")),
            PaletteAction::Pull,
        );
        push(
            &icons::ARROW_DOWN,
            "Action",
            "Pull (Rebase)",
            "Fetch and rebase local commits onto origin",
            None,
            PaletteAction::PullRebase,
        );
    }
    if has_present_repo && idle && (!has_remote || has_branch) {
        push(
            &icons::ARROW_UP,
            "Action",
            "Push",
            "Push or publish current branch to origin",
            Some(mod_key("⌘P", "Ctrl+P")),
            PaletteAction::Push,
        );
    }
    if has_present_repo && s.can_commit() {
        push(
            &icons::GIT_COMMIT,
            "Action",
            "Commit Changes",
            "Create a commit with staged changes",
            Some(mod_key("⌘↵", "Ctrl+Enter")),
            PaletteAction::CommitChanges,
        );
    }
    if has_present_repo && s.selected_file_count() > 0 {
        push(
            &icons::SPARKLE,
            "Action",
            "Generate Commit Message",
            "Draft summary & description via OpenCode (read-only)",
            Some(mod_key("⌘⇧I", "Ctrl+Shift+I")),
            PaletteAction::GenerateCommitMessage,
        );
    }
    if has_present_repo && !s.status.is_unborn && s.status.head_sha.is_some() {
        push(
            &icons::PENCIL,
            "Action",
            "Toggle Amend Last Commit",
            if s.amend_mode {
                "Currently amending HEAD"
            } else {
                "Add changes to the previous commit"
            },
            None,
            PaletteAction::ToggleAmend,
        );
    }
    if has_present_repo {
        push(
            &icons::GIT_BRANCH,
            "Action",
            "New Branch",
            "Create a branch from HEAD or default branch",
            Some(mod_key("⌘⇧N", "Ctrl+Shift+N")),
            PaletteAction::NewBranch,
        );
        push(
            &icons::GIT_MERGE,
            "Action",
            "Merge or Rebase Branch",
            "Integrate another branch into the current branch",
            Some(mod_key("⌘⇧M", "Ctrl+Shift+M")),
            PaletteAction::MergeOrRebase,
        );
    }
    if toolbar::can_create_pr(s) {
        let pr_subtitle = format!("Open a new pull request on {forge_name}");
        push(
            &icons::GIT_PULL_REQUEST,
            "Action",
            "Create Pull Request",
            &pr_subtitle,
            Some(mod_key("⌘R", "Ctrl+R")),
            PaletteAction::CreatePullRequest,
        );
    }
    if has_present_repo && has_changes && idle && !s.stash_in_flight {
        push(
            &icons::ARCHIVE,
            "Action",
            "Stash All Changes",
            "Save working tree changes to a new stash",
            Some(mod_key("⌘⇧S", "Ctrl+Shift+S")),
            PaletteAction::StashAll,
        );
    }
    if has_present_repo && has_changes {
        push(
            &icons::TRASH,
            "Action",
            "Discard All Changes",
            "Revert all modified and untracked files",
            None,
            PaletteAction::DiscardAll,
        );
    }
    if has_repo {
        push(
            &icons::DIFF_MODIFIED,
            "View",
            "Show Changes",
            "Switch sidebar to working tree changes",
            Some(mod_key("⌘1", "Ctrl+1")),
            PaletteAction::ShowChanges,
        );
        push(
            &icons::HISTORY,
            "View",
            "Show History",
            "Switch sidebar to commit history",
            Some(mod_key("⌘2", "Ctrl+2")),
            PaletteAction::ShowHistory,
        );
    }
    push(
        &icons::UNFOLD,
        "View",
        "Toggle Unified / Split Diff",
        match s.store.prefs.diff_mode {
            DiffLayoutMode::Unified => "Switch to side-by-side split diff",
            DiffLayoutMode::Split => "Switch to unified inline diff",
        },
        Some(mod_key("⌘\\", "Ctrl+\\")),
        PaletteAction::ToggleSplitDiff,
    );
    let tree_view = match s.active_tab {
        SidebarTab::Changes => s.store.prefs.changes_tree_view,
        SidebarTab::History => s.store.prefs.history_tree_view,
    };
    push(
        if tree_view {
            &icons::LIST_UNORDERED
        } else {
            &icons::LIST_TREE
        },
        "View",
        "Toggle File Tree View",
        "Switch between flat list and directory tree",
        None,
        PaletteAction::ToggleFileTree,
    );
    push(
        &icons::GIT_BRANCH,
        "View",
        "Toggle Commit Graph",
        if s.store.prefs.show_commit_graph {
            "Hide lane graph in History"
        } else {
            "Show lane graph in History"
        },
        None,
        PaletteAction::ToggleCommitGraph,
    );
    push(
        &icons::GLOBE,
        "View",
        "Toggle All Branches",
        if s.store.prefs.history_all_branches {
            "Show current branch only in History"
        } else {
            "Show commits across all branches"
        },
        Some(mod_key("⌘⇧B", "Ctrl+Shift+B")),
        PaletteAction::ToggleAllBranches,
    );
    push(
        &icons::FILTER,
        "View",
        "Toggle Hide Whitespace",
        "Ignore whitespace-only changes in diffs",
        None,
        PaletteAction::ToggleHideWhitespace,
    );
    if has_repo {
        push(
            &icons::SEARCH,
            "View",
            "Find in Diff",
            "Search text inside the active file diff",
            Some("/"),
            PaletteAction::FindInDiff,
        );
    }
    if has_present_repo {
        push(
            &icons::HISTORY,
            "Repo",
            "Reflog / Recovery",
            "Inspect HEAD movement and recover lost commits",
            Some(mod_key("⌘L", "Ctrl+L")),
            PaletteAction::OpenReflog,
        );
    }
    push(
        &icons::LOG,
        "View",
        "Git Command Log",
        "Inspect recent git commands and durations",
        Some(mod_key("⌘⇧L", "Ctrl+Shift+L")),
        PaletteAction::OpenCommandLog,
    );
    if has_present_repo {
        push(
            &icons::WORKTREE,
            "Repo",
            "Prune Stale Worktrees",
            "Remove administrative entries for missing worktrees",
            None,
            PaletteAction::PruneWorktrees,
        );
        push(
            &icons::WORKTREE,
            "Repo",
            "New Worktree",
            "Create a linked Git worktree",
            None,
            PaletteAction::NewWorktree,
        );
        push(
            &icons::GEAR,
            "Repo",
            "Repository Settings",
            "Configure remotes, ignored files, and git identity",
            None,
            PaletteAction::RepositorySettings,
        );
    }
    push(
        &icons::GEAR,
        "App",
        "Preferences",
        "Accounts, editors, appearance, and prompts",
        Some(mod_key("⌘,", "Ctrl+,")),
        PaletteAction::Preferences,
    );
    push(
        &icons::SPARKLE,
        "Settings",
        "AI Commit Model Settings",
        "Choose read-only OpenCode model",
        None,
        PaletteAction::AiCommitModelSettings,
    );
    push(
        &icons::DOT_FILL,
        "Theme",
        "Theme: Dark",
        "Switch appearance to dark mode",
        None,
        PaletteAction::SetTheme(ThemePreference::Dark),
    );
    push(
        &icons::DOT_FILL,
        "Theme",
        "Theme: Light",
        "Switch appearance to light mode",
        None,
        PaletteAction::SetTheme(ThemePreference::Light),
    );
    push(
        &icons::DOT_FILL,
        "Theme",
        "Theme: System",
        "Match operating system appearance",
        None,
        PaletteAction::SetTheme(ThemePreference::System),
    );
    push(
        &icons::PLUS,
        "Repo",
        "New Repository",
        "Initialize a new local Git repository",
        Some(mod_key("⌘N", "Ctrl+N")),
        PaletteAction::NewRepository,
    );
    push(
        &icons::FOLDER,
        "Repo",
        "Add Local Repository",
        "Track an existing local Git folder",
        Some(mod_key("⌘O", "Ctrl+O")),
        PaletteAction::AddLocalRepository,
    );
    push(
        &icons::REPO,
        "Repo",
        "Clone Repository",
        "Clone from GitHub, Origin, or a remote URL",
        Some(mod_key("⌘⇧O", "Ctrl+Shift+O")),
        PaletteAction::CloneRepository,
    );
    if has_present_repo {
        push(
            &icons::CODE,
            "Repo",
            "Open in External Editor",
            "Launch the configured editor for this repository",
            Some(mod_key("⌘⇧A", "Ctrl+Shift+A")),
            PaletteAction::OpenInEditor,
        );
        push(
            &icons::TERMINAL,
            "Repo",
            "Open in Terminal",
            "Launch the configured shell in this repository",
            Some(mod_key("⌃`", "Ctrl+`")),
            PaletteAction::OpenInTerminal,
        );
    }
    if has_github {
        let view_title = format!("View on {forge_name}");
        push(
            &icons::LINK_EXTERNAL,
            "Repo",
            &view_title,
            "Open this repository in your browser (GitHub / Origin)",
            Some(mod_key("⌘⇧G", "Ctrl+Shift+G")),
            PaletteAction::ViewOnGitHub,
        );
    }
    if is_origin && !missing && idle {
        if is_inbound_mirror {
            push(
                &icons::ORIGIN,
                "Origin",
                "Origin: Sync Mirror from GitHub",
                "Pull upstream GitHub changes into the Origin mirror",
                None,
                PaletteAction::OriginSyncMirror,
            );
            push(
                &icons::ORIGIN,
                "Origin",
                "Origin: Push Local Branches (origin/*)",
                "Push local branches tracked on Origin",
                None,
                PaletteAction::OriginPushLocal,
            );
        }
        push(
            &icons::ORIGIN,
            "Origin",
            "Origin: Run Repo Doctor",
            "Run Origin diagnostics for this repository",
            None,
            PaletteAction::OriginRepoDoctor,
        );
        for (title, subtitle, subcmd) in [
            ("Origin Stack: Get", "Fetch stack state from Origin", "get"),
            (
                "Origin Stack: Restack",
                "Rebase stacked branches in place",
                "restack",
            ),
            (
                "Origin Stack: Push",
                "Push all branches in the current stack",
                "push",
            ),
            (
                "Origin Stack: Sync",
                "Sync stack branches with Origin",
                "sync",
            ),
            (
                "Origin Stack: Up",
                "Check out the child branch up the stack",
                "up",
            ),
            (
                "Origin Stack: Down",
                "Check out the parent branch down the stack",
                "down",
            ),
        ] {
            push(
                &icons::ORIGIN,
                "Origin",
                title,
                subtitle,
                None,
                PaletteAction::OriginStackAction(subcmd),
            );
        }
    }
    push(
        &icons::ORIGIN,
        "Account",
        "Sign in with Origin (Browser)",
        "Authenticate with Cursor Origin in your browser",
        None,
        PaletteAction::LoginOriginBrowser,
    );
    push(
        &icons::ORIGIN,
        "Account",
        "Import Origin CLI Account",
        "Import an existing Origin CLI login",
        None,
        PaletteAction::DiscoverOriginAccount,
    );
    push(
        &icons::COMMAND_PALETTE,
        "Help",
        "Keyboard Shortcuts",
        "View all keyboard bindings",
        Some(mod_key("⌘/", "Ctrl+/")),
        PaletteAction::KeyboardShortcuts,
    );

    // Repositories
    for r in &s.store.repositories {
        let subtitle = if r.cached_branch.is_empty() {
            r.path.to_string_lossy().to_string()
        } else {
            r.cached_branch.clone()
        };
        entries.push(PaletteEntry {
            icon: if r.is_origin() {
                &icons::ORIGIN
            } else {
                &icons::REPO
            },
            category: "Repo",
            title: r.display_name().to_string(),
            subtitle,
            shortcut: None,
            action: PaletteAction::SelectRepository(r.id.clone()),
        });
    }

    // Branches (excluding current head and remote branches already tracked locally)
    if has_present_repo {
        let tracked = crate::foldouts::tracked_remote_upstreams(&s.branches);
        for b in &s.branches {
            if b.is_head || (b.kind == BranchKind::Remote && tracked.contains(b.name.as_str())) {
                continue;
            }
            let kind = match b.kind {
                BranchKind::Local => "local",
                BranchKind::Remote => "remote",
            };
            entries.push(PaletteEntry {
                icon: &icons::GIT_BRANCH,
                category: "Branch",
                title: b.name.clone(),
                subtitle: kind.to_string(),
                shortcut: None,
                action: PaletteAction::SwitchBranch {
                    name: b.name.clone(),
                    is_remote: b.kind == BranchKind::Remote,
                },
            });
        }
    }

    // Worktrees (only when more than one exists, excluding the active worktree)
    if has_present_repo && s.worktrees.len() > 1 {
        let active_path = s.active_repo_path();
        for wt in &s.worktrees {
            if active_path.as_deref() == Some(wt.path.as_path()) {
                continue;
            }
            let subtitle = wt
                .branch
                .clone()
                .unwrap_or_else(|| wt.path.to_string_lossy().to_string());
            entries.push(PaletteEntry {
                icon: &icons::WORKTREE,
                category: "Worktree",
                title: wt.name.clone(),
                subtitle,
                shortcut: None,
                action: PaletteAction::SwitchWorktree(wt.path.clone()),
            });
        }
    }

    // Pull Requests
    if has_present_repo {
        for pr in &s.pull_requests {
            entries.push(PaletteEntry {
                icon: &icons::GIT_PULL_REQUEST,
                category: "PR",
                title: format!("#{} {}", pr.number, pr.title),
                subtitle: format!("{} · {}", pr.head_ref, pr.author_login),
                shortcut: None,
                action: PaletteAction::CheckoutPullRequest {
                    number: pr.number,
                    head_ref: pr.head_ref.clone(),
                    head_sha: pr.head_sha.clone(),
                    head_repo_clone_url: pr.head_repo_clone_url.clone(),
                },
            });
        }
    }

    // Stashes
    if has_present_repo {
        for stash in &s.status.stashes {
            entries.push(PaletteEntry {
                icon: &icons::ARCHIVE,
                category: "Stash",
                title: stash.ref_name.clone(),
                subtitle: stash.message.clone(),
                shortcut: None,
                action: PaletteAction::ViewStash(stash.index),
            });
        }
    }

    entries
}

fn filtered_entries(s: &AppState) -> Vec<PaletteEntry> {
    let query = s.palette_query.text.trim();
    let entries = build_entries(s);
    if query.is_empty() {
        return entries.into_iter().take(MAX_RESULTS).collect();
    }
    let mut scored: Vec<(i32, usize, PaletteEntry)> = entries
        .into_iter()
        .enumerate()
        .filter_map(|(idx, entry)| entry_score(query, &entry).map(|score| (score, idx, entry)))
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored
        .into_iter()
        .take(MAX_RESULTS)
        .map(|(_, _, entry)| entry)
        .collect()
}

fn execute_action(s: &mut AppState, action: PaletteAction) {
    // Close palette before executing so actions that open dialogs replace it cleanly.
    s.dialog = Dialog::None;
    s.context_menu = None;
    s.diff_options_open = false;
    s.foldout = Foldout::None;
    match action {
        PaletteAction::Fetch => s.execute_context_action(ContextMenuAction::FetchOrigin),
        PaletteAction::Pull => s.execute_context_action(ContextMenuAction::PullOrigin),
        PaletteAction::PullRebase => s.execute_context_action(ContextMenuAction::PullRebaseOrigin),
        PaletteAction::Push => toolbar::push_or_publish(s),
        PaletteAction::CommitChanges => s.trigger_commit(),
        PaletteAction::GenerateCommitMessage => {
            s.set_tab(SidebarTab::Changes);
            s.trigger_generate_commit_message();
        }
        PaletteAction::ToggleAmend => {
            s.set_tab(SidebarTab::Changes);
            crate::changes::toggle_amend(s);
        }
        PaletteAction::NewBranch => {
            s.clear_modal_fields();
            s.dialog = Dialog::CreateBranch {
                from_commit: None,
                use_default_branch: false,
            };
        }
        PaletteAction::MergeOrRebase => crate::open_merge_dialog(s),
        PaletteAction::CreatePullRequest => {
            s.execute_context_action(ContextMenuAction::OpenCreatePrDialog)
        }
        PaletteAction::StashAll => s.execute_context_action(ContextMenuAction::StashAllChanges),
        PaletteAction::DiscardAll => s.execute_context_action(ContextMenuAction::DiscardAllChanges),
        PaletteAction::ShowChanges => s.set_tab(SidebarTab::Changes),
        PaletteAction::ShowHistory => s.set_tab(SidebarTab::History),
        PaletteAction::ToggleSplitDiff => {
            s.store.prefs.diff_mode = match s.store.prefs.diff_mode {
                DiffLayoutMode::Unified => DiffLayoutMode::Split,
                DiffLayoutMode::Split => DiffLayoutMode::Unified,
            };
            s.save_prefs();
        }
        PaletteAction::ToggleFileTree => {
            match s.active_tab {
                SidebarTab::Changes => {
                    s.store.prefs.changes_tree_view = !s.store.prefs.changes_tree_view;
                }
                SidebarTab::History => {
                    s.store.prefs.history_tree_view = !s.store.prefs.history_tree_view;
                }
            }
            s.save_prefs();
        }
        PaletteAction::ToggleCommitGraph => {
            s.store.prefs.show_commit_graph = !s.store.prefs.show_commit_graph;
            s.save_prefs();
        }
        PaletteAction::ToggleAllBranches => {
            s.store.prefs.history_all_branches = !s.store.prefs.history_all_branches;
            s.save_prefs();
            s.request_refresh();
        }
        PaletteAction::ToggleHideWhitespace => {
            match s.active_tab {
                SidebarTab::Changes => {
                    s.store.prefs.hide_whitespace_changes = !s.store.prefs.hide_whitespace_changes;
                    if s.viewing_stash {
                        if !s.fixture_mode
                            && let (Some(repo_path), Some(path)) =
                                (s.active_repo_path(), s.active_stash_file.clone())
                            && let Some((stash_ref, file)) = crate::diff_view::viewed_stash(s)
                                .and_then(|st| {
                                    st.files
                                        .iter()
                                        .find(|f| f.path == path)
                                        .map(|f| (st.ref_name.clone(), f.clone()))
                                })
                        {
                            let seq = s.send_bg_tracked(BgCommand::LoadStashFileDiff {
                                repo_path,
                                stash_ref,
                                file,
                                hide_whitespace: s.store.prefs.hide_whitespace_changes,
                            });
                            s.pending_stash_diff_seq.set(seq);
                        }
                    } else if !s.fixture_mode
                        && let (Some(repo_path), Some(path)) =
                            (s.active_repo_path(), s.active_change_path.clone())
                        && let Some(file) = s.status.files.iter().find(|f| f.path == path).cloned()
                    {
                        let context_lines = s.context_lines_for(&path);
                        let seq = s.send_bg_tracked(BgCommand::LoadWorkingDiff {
                            repo_path,
                            file,
                            hide_whitespace: s.store.prefs.hide_whitespace_changes,
                            context_lines,
                            force_large: s.force_large_paths.contains(&path),
                        });
                        s.pending_working_diff_seq.set(seq);
                    }
                }
                SidebarTab::History => {
                    s.store.prefs.hide_whitespace_history = !s.store.prefs.hide_whitespace_history;
                    if let (Some(repo_path), Some(path)) =
                        (s.active_repo_path(), s.active_commit_file.clone())
                        && let Some(file) = s
                            .commit_details
                            .as_ref()
                            .and_then(|d| d.files.iter().find(|f| f.path == path).cloned())
                    {
                        let context_lines = s.context_lines_for(&path);
                        let seq = s.send_bg_tracked(BgCommand::LoadCommitFileDiff {
                            repo_path,
                            commit_shas: s.selected_commit_shas.clone(),
                            file,
                            hide_whitespace: s.store.prefs.hide_whitespace_history,
                            context_lines,
                            force_large: s.force_large_paths.contains(&path),
                        });
                        s.pending_commit_diff_seq.set(seq);
                    }
                }
            }
            s.save_prefs();
        }
        PaletteAction::FindInDiff => {
            s.diff_search_open = true;
        }
        PaletteAction::OpenReflog => s.execute_context_action(ContextMenuAction::OpenReflog),
        PaletteAction::OpenCommandLog => {
            s.execute_context_action(ContextMenuAction::OpenCommandLog)
        }
        PaletteAction::PruneWorktrees => {
            s.execute_context_action(ContextMenuAction::PruneWorktrees)
        }
        PaletteAction::NewWorktree => {
            if let Some(id) = s.selected_repo().map(|r| r.id.clone()) {
                s.execute_context_action(ContextMenuAction::NewWorktreeForRepo(id));
            }
        }
        PaletteAction::RepositorySettings => {
            if let Some(id) = s.selected_repo().map(|r| r.id.clone()) {
                s.execute_context_action(ContextMenuAction::OpenRepositorySettings(id));
            }
        }
        PaletteAction::Preferences => {
            s.open_preferences(crate::state::SettingsTab::Accounts);
        }
        PaletteAction::AiCommitModelSettings => {
            s.open_preferences(crate::state::SettingsTab::Ai);
            s.request_opencode_models();
        }
        PaletteAction::SetTheme(pref) => {
            s.store.prefs.theme = pref;
            s.save_prefs();
        }
        PaletteAction::NewRepository => {
            s.execute_context_action(ContextMenuAction::OpenCreateRepoDialog)
        }
        PaletteAction::AddLocalRepository => {
            s.execute_context_action(ContextMenuAction::OpenAddLocalDialog)
        }
        PaletteAction::CloneRepository => {
            s.execute_context_action(ContextMenuAction::OpenCloneDialog)
        }
        PaletteAction::OpenInEditor => {
            if let Some(path) = s.active_repo_path() {
                s.open_path_in_editor(&path);
            }
        }
        PaletteAction::OpenInTerminal => toolbar::open_in_terminal(s),
        PaletteAction::ViewOnGitHub => {
            s.execute_context_action(ContextMenuAction::ViewRepoOnGitHub)
        }
        PaletteAction::OriginSyncMirror => {
            s.execute_context_action(ContextMenuAction::OriginSyncMirror)
        }
        PaletteAction::OriginPushLocal => {
            s.execute_context_action(ContextMenuAction::OriginPushLocal)
        }
        PaletteAction::OriginRepoDoctor => {
            s.execute_context_action(ContextMenuAction::OriginRepoDoctor)
        }
        PaletteAction::OriginStackAction(subcmd) => {
            s.execute_context_action(ContextMenuAction::OriginStackAction(subcmd))
        }
        PaletteAction::LoginOriginBrowser => {
            s.send_bg(BgCommand::LoginOriginBrowser { hostname: None });
            s.push_toast("Opening Origin sign-in in your browser…", false);
        }
        PaletteAction::DiscoverOriginAccount => {
            s.send_bg(BgCommand::DiscoverOriginAccount);
            s.push_toast("Looking for an Origin CLI login…", false);
        }
        PaletteAction::KeyboardShortcuts => {
            s.dialog = Dialog::KeyboardShortcuts;
        }
        PaletteAction::SelectRepository(id) => {
            s.select_repository(id);
        }
        PaletteAction::SwitchBranch { name, is_remote } => {
            s.execute_context_action(ContextMenuAction::SwitchBranch(name, is_remote));
        }
        PaletteAction::SwitchWorktree(path) => {
            s.switch_worktree(path);
        }
        PaletteAction::CheckoutPullRequest {
            number,
            head_ref,
            head_sha,
            head_repo_clone_url,
        } => {
            s.execute_context_action(ContextMenuAction::CheckoutPullRequest {
                number,
                head_ref,
                head_sha,
                head_repo_clone_url,
            });
        }
        PaletteAction::ViewStash(index) => {
            let Some((pos, stash)) = s
                .status
                .stashes
                .iter()
                .enumerate()
                .find(|(_, st)| st.index == index)
                .map(|(i, st)| (i, st.clone()))
            else {
                return;
            };
            s.set_tab(SidebarTab::Changes);
            s.viewing_stash = true;
            s.active_stash_index = pos;
            s.active_stash_file = None;
            s.active_diff = None;
            s.diff_revision = s.diff_revision.wrapping_add(1);
            if !stash.files_loaded {
                if !s.fixture_mode
                    && let Some(repo_path) = s.active_repo_path()
                {
                    s.send_bg(BgCommand::LoadStashFiles {
                        repo_path,
                        stash_ref: stash.ref_name,
                    });
                }
            } else if let Some(first) = stash.files.first().cloned() {
                s.active_stash_file = Some(first.path.clone());
                if !s.fixture_mode
                    && let Some(repo_path) = s.active_repo_path()
                {
                    let seq = s.send_bg_tracked(BgCommand::LoadStashFileDiff {
                        repo_path,
                        stash_ref: stash.ref_name,
                        file: first,
                        hide_whitespace: s.store.prefs.hide_whitespace_changes,
                    });
                    s.pending_stash_diff_seq.set(seq);
                }
            }
        }
    }
    if s.dialog != Dialog::None {
        s.diff_search_open = false;
    }
}

fn scroll_selection_into_view(tx: &mut Tx, selected: usize) {
    let row_top = LIST_PAD + selected as f32 * (ROW_HEIGHT + ROW_GAP);
    let target = (row_top - LIST_MAX_HEIGHT * 0.5 + ROW_HEIGHT * 0.5).max(0.0);
    tx.scroll_to_y("palette-results", target);
}

fn handle_palette_key(s: &mut AppState, key: &KeyEvent, tx: &mut Tx) -> bool {
    if s.context_menu.as_ref().is_some_and(|m| !m.items.is_empty()) {
        return false;
    }
    let current = match &s.dialog {
        Dialog::CommandPalette { selected_index } => *selected_index,
        _ => return false,
    };
    match &key.key {
        Key::Down => {
            let count = filtered_entries(s).len();
            if count > 0 {
                let next = if current >= count {
                    0
                } else {
                    (current + 1) % count
                };
                s.dialog = Dialog::CommandPalette {
                    selected_index: next,
                };
                scroll_selection_into_view(tx, next);
            }
            true
        }
        Key::Up => {
            let count = filtered_entries(s).len();
            if count > 0 {
                let prev = if current == 0 || current >= count {
                    count - 1
                } else {
                    current - 1
                };
                s.dialog = Dialog::CommandPalette {
                    selected_index: prev,
                };
                scroll_selection_into_view(tx, prev);
            }
            true
        }
        Key::Enter => {
            let entries = filtered_entries(s);
            if !entries.is_empty() {
                let idx = current.min(entries.len() - 1);
                execute_action(s, entries[idx].action.clone());
            } else {
                s.dialog = Dialog::None;
            }
            true
        }
        Key::Escape => {
            s.dialog = Dialog::None;
            true
        }
        Key::Text(_) if !key.mods.cmd && !key.mods.ctrl && !key.mods.alt => {
            s.dialog = Dialog::CommandPalette { selected_index: 0 };
            tx.scroll_to_y("palette-results", 0.0);
            false
        }
        Key::Backspace | Key::Delete => {
            s.dialog = Dialog::CommandPalette { selected_index: 0 };
            tx.scroll_to_y("palette-results", 0.0);
            false
        }
        Key::Command(c)
            if !key.mods.alt
                && (matches!(*c, 'x' | 'v' | 'z') || (!cfg!(target_os = "macos") && *c == 'y')) =>
        {
            s.dialog = Dialog::CommandPalette { selected_index: 0 };
            tx.scroll_to_y("palette-results", 0.0);
            false
        }
        _ => false,
    }
}

fn render_row(t: &GitTheme, idx: usize, entry: PaletteEntry, selected: bool) -> El {
    let fg = if selected { t.text_on_accent } else { t.text };
    let icon_fg = if selected {
        t.text_on_accent
    } else {
        t.text_secondary
    };
    let sub_fg = if selected {
        t.text_on_accent.alpha(0.78)
    } else {
        t.text_muted
    };
    let cat_bg = if selected {
        t.text_on_accent.alpha(0.18)
    } else {
        t.box_alt_bg
    };
    let cat_fg = if selected {
        t.text_on_accent
    } else {
        t.text_secondary
    };

    let mut content = row()
        .key(format!("palette-row-{idx}"))
        .w_full()
        .h(ROW_HEIGHT)
        .shrink_by(0.0)
        .px(10.0)
        .gap(8.0)
        .center_y()
        .radius(RADIUS)
        .cursor(Cursor::Pointer)
        .fill(if selected {
            t.accent
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(if selected { t.accent } else { t.hover_overlay })
        .hover_motion(HOVER_IN, HOVER_OUT)
        .on_press(move |s: &mut AppState| execute_action(s, entry.action.clone()))
        .child(icon(entry.icon, 14.0).color(icon_fg))
        .child(
            row()
                .grow(1.0)
                .min_w(0.0)
                .gap(8.0)
                .center_y()
                .child(
                    text(entry.title)
                        .font(if selected { FONT_UI_MEDIUM } else { FONT_UI })
                        .color(fg)
                        .truncate(),
                )
                .child(
                    text(entry.subtitle)
                        .font(FONT_SM)
                        .color(sub_fg)
                        .min_w(0.0)
                        .truncate()
                        .shrink(),
                ),
        )
        .child(
            row()
                .h(18.0)
                .px(6.0)
                .center()
                .shrink_by(0.0)
                .radius(RADIUS_SM)
                .fill(cat_bg)
                .child(text(entry.category).font(FONT_XS).color(cat_fg)),
        );

    if let Some(shortcut) = entry.shortcut {
        let chip = if selected {
            row()
                .h(18.0)
                .px(5.0)
                .center()
                .shrink_by(0.0)
                .radius(RADIUS_SM)
                .fill(t.text_on_accent.alpha(0.16))
                .border(1.0, t.text_on_accent.alpha(0.28))
                .child(text(shortcut).font(FONT_SM_NUM).color(t.text_on_accent))
        } else {
            theme::kbd(t, shortcut).shrink_by(0.0)
        };
        content = content.child(chip);
    }

    content
}

pub fn view(s: &AppState, t: &GitTheme, selected_index: usize) -> El {
    let entries = filtered_entries(s);
    let selected = if entries.is_empty() {
        0
    } else {
        selected_index.min(entries.len() - 1)
    };

    let search_bar = row()
        .key("palette-search-bar")
        .w_full()
        .h(46.0)
        .shrink_by(0.0)
        .px(14.0)
        .gap(10.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border)
        .child(icon(&icons::SEARCH, 15.0).color(t.text_muted))
        .child(
            row()
                .grow(1.0)
                .min_w(0.0)
                .h_full()
                .center_y()
                .clip_rounded(0.0)
                .child(
                    text_input(&s.palette_query, FONT_UI)
                        .key("palette-search-input")
                        .label("Command palette")
                        .grow(1.0)
                        .min_w(0.0)
                        .single_line()
                        .no_focus_ring()
                        .autofocus()
                        .color(t.text)
                        .placeholder("Type a command, branch, repository, or PR…", t.text_muted)
                        .caret(t.text, t.accent.alpha(0.35))
                        .on_edit(|s: &mut AppState| &mut s.palette_query),
                ),
        )
        .child(theme::kbd(t, "Esc").shrink_by(0.0));

    let results = if entries.is_empty() {
        col().key("palette-empty").w_full().h(120.0).center().child(
            text("No matching commands")
                .font(FONT_UI)
                .color(t.text_muted),
        )
    } else {
        let mut list = col()
            .key("palette-results")
            .w_full()
            .max_h(LIST_MAX_HEIGHT)
            .min_h(0.0)
            .shrink()
            .padding(LIST_PAD)
            .gap(ROW_GAP)
            .scroll(ScrollSpec {
                stick_bottom: false,
            });
        for (idx, entry) in entries.into_iter().enumerate() {
            list = list.child(render_row(t, idx, entry, idx == selected));
        }
        list
    };

    let mut card = col()
        .key("command-palette")
        .role("dialog")
        .label("Command palette")
        .on_key_preview(handle_palette_key)
        .on_press(|_: &mut AppState| {})
        .w(PALETTE_WIDTH)
        .max_w_full()
        .min_w(0.0)
        .fill(t.raised_bg)
        .radius(PALETTE_RADIUS)
        .transition(crate::theme::crisp_transition(
            Transition::scale(0.985).combined(Transition::opacity()),
        ))
        .transition_motion(SPRING_POPOVER, SPRING_POPOVER)
        .child(search_bar)
        .child(results);
    if s.context_menu.as_ref().is_none_or(|m| m.items.is_empty()) {
        card = card.modal(true, |s: &mut AppState| s.dialog = Dialog::None);
    }

    let elevated = theme::overlay(t, card);

    col()
        .key("command-palette-scrim")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .pt(PALETTE_TOP)
        .px(24.0)
        .items_center()
        .fill(t.overlay_scrim)
        .key_layer(handle_palette_key)
        .on_press(|s: &mut AppState| s.dialog = Dialog::None)
        .child(elevated)
}
