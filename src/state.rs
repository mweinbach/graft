//! Complete application state, UI modal/foldout/banner state machines,
//! background worker command/event channels, and built-in demo fixtures for headless verification.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};

#[cfg(not(target_arch = "wasm32"))]
#[allow(dead_code)]
pub fn copy_to_clipboard(text: &str) {
    // Non-blocking fallback for call sites without `AppState` or `Tx`; prefer `AppState::copy_text`.
    let payload = text.to_string();
    drop(std::thread::spawn(move || {
        #[cfg(target_os = "macos")]
        let cmd = ("pbcopy", &[][..]);
        #[cfg(target_os = "windows")]
        let cmd = ("clip.exe", &[][..]);
        #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
        let cmd = ("wl-copy", &[][..]);

        let spawn_copy = |prog: &str, args: &[&str]| -> bool {
            let Ok(mut child) = std::process::Command::new(prog)
                .args(args)
                .stdin(std::process::Stdio::piped())
                .spawn()
            else {
                return false;
            };
            if let Some(mut stdin) = child.stdin.take()
                && let Err(err) = std::io::Write::write_all(&mut stdin, payload.as_bytes())
            {
                tracing::warn!(%err, "clipboard write failed");
            }
            child.wait().is_ok_and(|st| st.success())
        };

        if !spawn_copy(cmd.0, cmd.1) {
            #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
            {
                if !spawn_copy("xclip", &["-selection", "clipboard"]) {
                    _ = spawn_copy("xsel", &["--clipboard", "--input"]);
                }
            }
        }
    }));
}

#[cfg(not(target_arch = "wasm32"))]
pub fn open_external_url(url: &str) {
    let url = url.trim();
    let has_http_scheme = url
        .get(..8)
        .is_some_and(|s| s.eq_ignore_ascii_case("https://"))
        || url
            .get(..7)
            .is_some_and(|s| s.eq_ignore_ascii_case("http://"));
    if url.is_empty() || url.chars().any(char::is_control) || !has_http_scheme {
        return;
    }
    #[cfg(target_os = "windows")]
    if url.contains('"') || url.chars().any(char::is_whitespace) {
        return;
    }

    #[cfg(target_os = "macos")]
    let res = std::process::Command::new("open")
        .arg("--")
        .arg(url)
        .spawn();
    #[cfg(target_os = "windows")]
    let res = std::process::Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", url])
        .spawn();
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    let res = std::process::Command::new("xdg-open").arg(url).spawn();

    if let Err(err) = res {
        tracing::warn!(%err, "failed to open url");
    }
}

// In the browser: the page's clipboard, and links the demo repository can't honour said so.
#[cfg(target_arch = "wasm32")]
pub use crate::web::{copy_to_clipboard, open_external_url};

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};

use crate::git::*;
use rune::TextEdit;

use crate::theme::GitTheme;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SidebarTab {
    #[default]
    Changes,
    History,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Foldout {
    #[default]
    None,
    Repositories,
    Worktrees,
    Branches,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BranchFoldoutTab {
    #[default]
    Branches,
    PullRequests,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CompareTab {
    #[default]
    Behind,
    Ahead,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SettingsTab {
    #[default]
    Accounts,
    Integrations,
    Git,
    Ai,
    Appearance,
    Prompts,
    Advanced,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RepoSettingsTab {
    #[default]
    Remote,
    IgnoredFiles,
    GitConfig,
    ForkBehavior,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CloneTab {
    #[default]
    GitHubCom,
    Origin,
    Enterprise,
    Url,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MergeDialogMode {
    #[default]
    Merge,
    SquashAndMerge,
    Rebase,
}

/// Active modal dialog (mirrors GitHub Desktop popup stack).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Dialog {
    None,
    CloneRepository {
        tab: CloneTab,
        selected_url: Option<String>,
    },
    CreateRepository {
        init_readme: bool,
        gitignore_idx: usize,
        license_idx: usize,
    },
    AddLocalRepository,
    PublishRepository {
        private: bool,
        account_idx: usize,
    },
    CreateBranch {
        from_commit: Option<String>,
        use_default_branch: bool,
    },
    RenameBranch {
        old_name: String,
    },
    DeleteBranch {
        branch_name: String,
        delete_remote: bool,
        force: bool,
    },
    MergeOrRebase {
        mode: MergeDialogMode,
        selected_branch: Option<String>,
    },
    MergeConflicts,
    SwitchBranchDirty {
        target_branch: String,
        is_remote: bool,
        leave_on_current: bool,
    },
    SquashCommits {
        target_sha: String,
        source_shas: Vec<String>,
    },
    CherryPick {
        shas: Vec<String>,
        target_branch: Option<String>,
    },
    CreateWorktree {
        repo_id: Option<RepoId>,
        create_new_branch: bool,
    },
    RenameWorktree {
        old_path: PathBuf,
        old_name: String,
    },
    DeleteWorktree {
        path: PathBuf,
        name: String,
        force: bool,
    },
    CreateTag {
        target_sha: String,
        push_to_remote: bool,
    },
    DiscardChanges {
        paths: Vec<String>,
        discard_all: bool,
    },
    DiscardSelectedLines {
        path: String,
        line_count: usize,
    },
    ConfirmRemoveRepo {
        repo_id: RepoId,
        name: String,
    },
    ConfirmDiscardStash {
        index: usize,
        branch: String,
    },
    ForcePushConfirm {
        branch: String,
    },
    ResetConfirm {
        sha: String,
        short_sha: String,
        summary: String,
        mode: ResetMode,
    },
    RepoAlias {
        repo_id: RepoId,
    },
    RepositorySettings {
        tab: RepoSettingsTab,
        draft_fork_behavior: ForkBehavior,
    },
    Preferences {
        tab: SettingsTab,
    },
    PrChecks {
        pr_number: u64,
    },
    CommandPalette {
        selected_index: usize,
    },
    CreatePullRequest {
        draft: bool,
        base_branch: String,
        account_idx: usize,
        stack_on: Option<u64>,
    },
    RewordCommit {
        sha: String,
        short_sha: String,
    },
    DropCommitConfirm {
        sha: String,
        short_sha: String,
        summary: String,
    },
    Reflog,
    FileHistory {
        path: String,
    },
    CommandLog,
    KeyboardShortcuts,
    About,
}

/// Top-level banner shown below the toolbar (conflict in progress, push rejected, error).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Banner {
    None,
    OperationInProgress {
        title: String,
        subtitle: String,
        conflict_count: usize,
    },
    PushRejected {
        branch: String,
    },
    #[allow(dead_code)]
    Success {
        message: String,
    },
    #[allow(dead_code)]
    Error {
        message: String,
    },
}

/// Right-click context menu state (rendered via native popup or in-window Rune menu).
#[derive(Clone, Debug, PartialEq)]
pub struct ContextMenuState {
    pub x: f32,
    pub y: f32,
    pub items: Vec<ContextMenuItem>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContextMenuAction {
    // Changes file actions
    DiscardFile(String),
    DiscardAllChanges,
    StashAllChanges,
    IgnoreFile(String),
    IgnoreExtension(String),
    OpenFileInEditor(String),
    RevealFile(String),
    CopyFilePath(String),
    CopyRelativePath(String),
    IncludeAllFiles,
    ExcludeAllFiles,
    // Commit actions
    AmendCommit,
    UndoCommit,
    RevertCommit(String),
    ResetCommit(String, ResetMode),
    CheckoutCommit(String),
    CherryPickCommits(Vec<String>),
    SquashSelectedCommits,
    CreateBranchFromCommit(String),
    CreateTagOnCommit(String),
    CopyCommitSha(String),
    ViewCommitOnGitHub(String),
    // Branch actions
    SwitchBranch(String, bool),
    RenameBranch(String),
    DeleteBranch(String),
    MergeBranchIntoCurrent(String),
    RebaseCurrentOnto(String),
    CreateWorktreeForBranch(String),
    // Repo actions
    OpenRepoInEditor(RepoId),
    OpenRepoInShell(RepoId),
    RevealRepo(RepoId),
    RenameRepoAlias(RepoId),
    OpenRepositorySettings(RepoId),
    NewWorktreeForRepo(RepoId),
    RemoveRepo(RepoId),
    DiscardSelectedLines,
    CheckoutPullRequest {
        number: u64,
        head_ref: String,
        head_sha: String,
        head_repo_clone_url: Option<String>,
    },
    // Worktree actions
    OpenWorktreeInEditor(PathBuf),
    OpenWorktreeInShell(PathBuf),
    RevealWorktree(PathBuf),
    RenameWorktree(PathBuf, String),
    ToggleLockWorktree(PathBuf, bool),
    DeleteWorktree(PathBuf, String),
    // Toolbar push/pull dropdown
    FetchOrigin,
    PullOrigin,
    PullRebaseOrigin,
    ForcePushOrigin,
    ViewRepoOnGitHub,
    CreateIssueOnGitHub,
    // Repo foldout Add dropdown
    OpenCloneDialog,
    OpenCreateRepoDialog,
    OpenAddLocalDialog,
    // Extended actions
    DiscardFiles(Vec<String>),
    ViewFileHistory(String),
    RewordCommit(String),
    DropCommit(String),
    FixupCommit {
        source_sha: String,
        target_sha: String,
    },
    PruneWorktrees,
    OpenCreatePrDialog,
    OpenReflog,
    OpenCommandLog,
    CopyText(String, String),
    ResolveConflictWith {
        path: String,
        mode: ConflictResolution,
    },
    // Origin (Cursor) workflows
    OriginSyncMirror,
    OriginPushLocal,
    OriginRepoDoctor,
    OriginStackAction(&'static str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContextMenuItem {
    Action {
        label: String,
        shortcut: Option<String>,
        danger: bool,
        enabled: bool,
        action: ContextMenuAction,
    },
    Separator,
}

/// Active drag gesture in History (squash/reorder/cherry-pick) or Diff gutter.
#[derive(Clone, Debug, PartialEq)]
pub enum DragState {
    None,
    HistoryCommits {
        shas: Vec<String>,
        anchor_index: usize,
        pointer_x: f32,
        pointer_y: f32,
        /// Target row index if hovering a commit to squash onto.
        hover_squash_index: Option<usize>,
        /// Insertion index between rows if reordering.
        hover_reorder_before: Option<usize>,
        /// True when dragged over the Current Branch toolbar button to cherry-pick.
        hover_branch_target: bool,
    },
    DiffGutterSelect {
        anchor_flat: usize,
        select_value: bool,
    },
}

/// Toast notification in the bottom-right corner.
#[derive(Clone, Debug, PartialEq)]
pub struct ToastNotice {
    pub id: u64,
    pub message: String,
    pub is_error: bool,
    pub expires_at: f64,
}

/// Envelope tagging every command sent to the background worker with the active repo generation
/// and a monotonic sequence number so stale responses can be dropped safely on the UI thread.
#[derive(Clone, Debug)]
pub struct BgRequest {
    pub generation: u64,
    pub seq: u64,
    pub cmd: BgCommand,
}

/// Envelope tagging every worker reply with the originating request's generation and sequence.
#[derive(Clone, Debug)]
pub struct BgReply {
    pub generation: u64,
    pub seq: u64,
    pub event: BgEvent,
}

/// Commands dispatched from UI thread to the background git/GitHub worker thread.
// In the browser the demo repository's worker (`web_git.rs`) answers without every detail a
// command carries (no disk, no network), and nothing there bootstraps from disk.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Debug)]
pub enum BgCommand {
    BootstrapApp {
        initial_path: Option<PathBuf>,
        explicit: bool,
    },
    RefreshRepo {
        repo_path: PathBuf,
        default_branch: String,
        all_branches: bool,
    },
    LoadWorkingDiff {
        repo_path: PathBuf,
        file: FileChange,
        hide_whitespace: bool,
        context_lines: u32,
        force_large: bool,
    },
    LoadCommitDetails {
        repo_path: PathBuf,
        commits: Vec<Commit>,
    },
    LoadCommitFileDiff {
        repo_path: PathBuf,
        commit_shas: Vec<String>,
        file: FileChange,
        hide_whitespace: bool,
        context_lines: u32,
        force_large: bool,
    },
    LoadStashFileDiff {
        repo_path: PathBuf,
        stash_ref: String,
        file: FileChange,
        hide_whitespace: bool,
    },
    LoadMoreCommits {
        repo_path: PathBuf,
        skip: usize,
        search_query: Option<String>,
        all_branches: bool,
    },
    SearchCommits {
        repo_path: PathBuf,
        query: String,
    },
    CompareBranch {
        repo_path: PathBuf,
        base_branch: String,
    },
    CreateCommit {
        repo_path: PathBuf,
        req: CommitRequest,
    },
    UndoLastCommit {
        repo_path: PathBuf,
    },
    RevertCommit {
        repo_path: PathBuf,
        sha: String,
    },
    ResetToCommit {
        repo_path: PathBuf,
        sha: String,
        mode: ResetMode,
    },
    CheckoutCommit {
        repo_path: PathBuf,
        sha: String,
    },
    CherryPick {
        repo_path: PathBuf,
        target_branch: String,
        shas: Vec<String>,
    },
    SquashCommits {
        repo_path: PathBuf,
        target_sha: String,
        source_shas: Vec<String>,
        summary: String,
        description: String,
    },
    ReorderCommits {
        repo_path: PathBuf,
        moved_shas: Vec<String>,
        before_sha: Option<String>,
    },
    CreateBranch {
        repo_path: PathBuf,
        name: String,
        start_point: Option<String>,
    },
    SwitchBranch {
        repo_path: PathBuf,
        name: String,
        is_remote: bool,
        stash_first: bool,
    },
    RenameBranch {
        repo_path: PathBuf,
        old_name: String,
        new_name: String,
    },
    DeleteBranch {
        repo_path: PathBuf,
        name: String,
        force: bool,
        delete_remote: bool,
    },
    PreviewMerge {
        repo_path: PathBuf,
        source_branch: String,
    },
    MergeBranch {
        repo_path: PathBuf,
        source_branch: String,
        squash: bool,
    },
    RebaseBranch {
        repo_path: PathBuf,
        base_branch: String,
    },
    ContinueOp {
        repo_path: PathBuf,
        op: RepoOperationState,
    },
    AbortOp {
        repo_path: PathBuf,
        op: RepoOperationState,
    },
    #[allow(dead_code)]
    ResolveConflict {
        repo_path: PathBuf,
        path: String,
        use_theirs: bool,
    },
    DiscardFiles {
        repo_path: PathBuf,
        files: Vec<FileChange>,
        permanently: bool,
    },
    DiscardSelectedLines {
        repo_path: PathBuf,
        file: FileChange,
        selection: LineSelection,
    },
    DiscardAll {
        repo_path: PathBuf,
    },
    CheckoutPullRequest {
        repo_path: PathBuf,
        number: u64,
        head_ref: String,
        head_sha: String,
        head_repo_clone_url: Option<String>,
    },
    IgnorePattern {
        repo_path: PathBuf,
        pattern: String,
    },
    StashAll {
        repo_path: PathBuf,
        branch_name: String,
    },
    RestoreStash {
        repo_path: PathBuf,
        index: usize,
        drop_after: bool,
    },
    DropStash {
        repo_path: PathBuf,
        index: usize,
    },
    CreateTag {
        repo_path: PathBuf,
        name: String,
        target_sha: String,
        message: Option<String>,
    },
    #[allow(dead_code)]
    DeleteTag {
        repo_path: PathBuf,
        name: String,
        delete_remote: bool,
    },
    CreateWorktree {
        repo_path: PathBuf,
        target_path: PathBuf,
        branch_name: String,
        create_new_branch: bool,
        start_point: Option<String>,
    },
    RenameWorktree {
        repo_path: PathBuf,
        old_path: PathBuf,
        new_name: String,
    },
    DeleteWorktree {
        repo_path: PathBuf,
        path: PathBuf,
        force: bool,
    },
    ToggleLockWorktree {
        repo_path: PathBuf,
        path: PathBuf,
        lock: bool,
    },
    Fetch {
        repo_path: PathBuf,
    },
    Pull {
        repo_path: PathBuf,
        rebase: bool,
    },
    Push {
        repo_path: PathBuf,
        branch: String,
        set_upstream: bool,
        force_with_lease: bool,
    },
    CloneRepo {
        url: String,
        destination: PathBuf,
        token: Option<String>,
    },
    InitRepo {
        opts: InitRepoOptions,
    },
    AddLocalRepo {
        path: PathBuf,
    },
    PublishRepo {
        account: GitAccount,
        repo_path: PathBuf,
        opts: PublishRepoOptions,
    },
    SaveRepoSettings {
        repo_path: PathBuf,
        remote_url: String,
        gitignore: String,
        user_name: String,
        user_email: String,
    },
    DiscoverGitHubAccount,
    AuthenticateAccount {
        endpoint: String,
        token: String,
        is_enterprise: bool,
    },
    FetchRemoteRepos {
        account: GitAccount,
    },
    FetchPullRequests {
        account: GitAccount,
        owner: String,
        repo: String,
    },
    FetchCheckRuns {
        account: GitAccount,
        owner: String,
        repo: String,
        sha: String,
    },
    RerunWorkflow {
        account: GitAccount,
        owner: String,
        repo: String,
        run_id: u64,
        failed_only: bool,
    },
    FetchAutocomplete {
        account: GitAccount,
        owner: String,
        repo: String,
    },
    WatchRepo {
        repo_path: PathBuf,
    },
    LoadStashFiles {
        repo_path: PathBuf,
        stash_ref: String,
    },
    PreviewRebase {
        repo_path: PathBuf,
        base_branch: String,
    },
    ResolveConflictWith {
        repo_path: PathBuf,
        path: String,
        mode: ConflictResolution,
    },
    PruneWorktrees {
        repo_path: PathBuf,
    },
    RewordCommit {
        repo_path: PathBuf,
        sha: String,
        summary: String,
        description: String,
    },
    DropCommit {
        repo_path: PathBuf,
        sha: String,
    },
    FixupCommit {
        repo_path: PathBuf,
        source_sha: String,
        target_sha: String,
    },
    LoadReflog {
        repo_path: PathBuf,
    },
    LoadFileHistory {
        repo_path: PathBuf,
        path: String,
    },
    LoadConflictPreview {
        repo_path: PathBuf,
        path: String,
    },
    ListRemotes {
        repo_path: PathBuf,
    },
    AddRemote {
        repo_path: PathBuf,
        name: String,
        url: String,
    },
    #[allow(dead_code)]
    SetRemoteUrl {
        repo_path: PathBuf,
        name: String,
        url: String,
    },
    RemoveRemote {
        repo_path: PathBuf,
        name: String,
    },
    PushTag {
        repo_path: PathBuf,
        remote: String,
        tag: String,
    },
    CreatePullRequest {
        account: GitAccount,
        owner: String,
        repo: String,
        opts: CreatePrOptions,
    },
    LoadCommandLogs,
    ClearCommandLogs,
    DiscoverOriginAccount,
    LoginOriginBrowser {
        hostname: Option<String>,
    },
    RerunCheckRun {
        account: GitAccount,
        owner: String,
        repo: String,
        check_run_id: String,
    },
    FetchOriginRepoMeta {
        account: GitAccount,
        repo_id: RepoId,
        owner: String,
        repo: String,
    },
    OriginSyncMirror {
        account: Option<GitAccount>,
        repo_path: PathBuf,
    },
    OriginPushLocal {
        account: Option<GitAccount>,
        repo_path: PathBuf,
    },
    OriginRepoDoctor {
        account: Option<GitAccount>,
        repo_path: PathBuf,
    },
    OriginStackAction {
        account: Option<GitAccount>,
        repo_path: PathBuf,
        subcmd: String,
    },
    FetchOpenCodeModels {
        repo_path: Option<PathBuf>,
    },
    GenerateCommitMessage {
        repo_path: PathBuf,
        files: Vec<FileChange>,
        branch: String,
        model: String,
    },
}

/// Events sent back from background worker thread to the Rune UI thread.
// The browser's demo worker never bootstraps from disk, reports network progress, discovers a
// `gh` account or watches files.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Debug)]
pub enum BgEvent {
    AppBootstrapped {
        store: PersistedStore,
        editors: Vec<ExternalEditor>,
        shells: Vec<ExternalShell>,
        warning: Option<String>,
    },
    RepoRefreshed {
        repo_path: PathBuf,
        status: WorkingTreeStatus,
        branches: Vec<Branch>,
        worktrees: Vec<WorktreeInfo>,
        commits: Vec<Commit>,
        tags: Vec<TagInfo>,
        remotes: Vec<RemoteInfo>,
        gitignore: String,
        repo_user_name: String,
        repo_user_email: String,
        last_fetched_epoch: Option<i64>,
    },
    WorkingDiffLoaded {
        path: String,
        diff: FileDiffData,
    },
    CommitDetailsLoaded {
        details: CommitDetails,
    },
    CommitFileDiffLoaded {
        path: String,
        diff: FileDiffData,
    },
    StashFileDiffLoaded {
        path: String,
        diff: FileDiffData,
    },
    MoreCommitsLoaded {
        commits: Vec<Commit>,
        has_more: bool,
    },
    SearchCommitsLoaded {
        commits: Vec<Commit>,
    },
    BranchCompareLoaded {
        compare: BranchCompare,
    },
    MergePreviewLoaded {
        preview: MergeTreePreview,
    },
    CommitCreated {
        undo: UndoCommitInfo,
    },
    Progress(Option<GitProgress>),
    RepoAdded(Repository),
    AccountDiscovered(GitAccount),
    RemoteReposLoaded(Vec<RemoteRepoInfo>),
    PullRequestsLoaded(Vec<PullRequest>),
    CheckRunsLoaded {
        sha: String,
        runs: Vec<CheckRun>,
    },
    AutocompleteLoaded(Vec<AutocompleteItem>),
    ActionSucceeded {
        message: String,
        refresh: bool,
    },
    ActionFailed {
        message: String,
        push_rejected: bool,
    },
    FsChanged {
        repo_path: PathBuf,
    },
    StashFilesLoaded {
        stash_ref: String,
        files: Vec<FileChange>,
    },
    ReflogLoaded(Vec<ReflogEntry>),
    FileHistoryLoaded {
        path: String,
        commits: Vec<Commit>,
    },
    ConflictPreviewLoaded {
        path: String,
        preview: String,
    },
    RemotesLoaded(Vec<RemoteInfo>),
    PullRequestCreated(PullRequest),
    CommandLogsLoaded(Vec<GitCommandLog>),
    OriginRepoMetaLoaded {
        repo_id: RepoId,
        mirror_status: Option<String>,
    },
    OpenCodeModelsLoaded(Vec<OpenCodeModelInfo>),
    OpenCodeModelsFailed(String),
    CommitMessageGenerated(GeneratedCommitMessage),
    CommitMessageFailed(String),
}

/// Complete mutable application state owned by Rune.
pub struct AppState {
    // Persisted store & detected tools
    pub store: PersistedStore,
    pub editors: Vec<ExternalEditor>,
    pub shells: Vec<ExternalShell>,
    pub system_dark: bool,

    // Active repository live data
    pub active_worktree_path: Option<PathBuf>,
    pub status: WorkingTreeStatus,
    pub branches: Vec<Branch>,
    pub worktrees: Vec<WorktreeInfo>,
    pub commits: Vec<Commit>,
    pub tags: Vec<TagInfo>,
    pub pull_requests: Vec<PullRequest>,
    pub remote_repos: Vec<RemoteRepoInfo>,
    pub autocomplete_items: Vec<AutocompleteItem>,

    // Selection & Diff state
    pub active_tab: SidebarTab,
    pub tab_direction: i8,
    pub selected_change_paths: BTreeSet<String>,
    pub active_change_path: Option<String>,
    pub viewing_stash: bool,
    pub active_stash_file: Option<String>,
    pub active_diff: Option<FileDiffData>,
    pub diff_context_lines: u32,
    pub diff_revision: u64,
    pub force_large_paths: BTreeSet<String>,
    pub diff_options_open: bool,
    pub commit_in_flight: bool,
    pub undo_in_flight: bool,
    pub stash_in_flight: bool,
    pub history_search_active: Option<String>,
    pub repo_generation: u64,
    pub image_diff_mode: ImageDiffMode,
    pub image_swipe_fraction: f32,
    pub image_onion_opacity: f32,

    // History state
    pub selected_commit_shas: Vec<String>,
    pub commit_details: Option<CommitDetails>,
    pub active_commit_file: Option<String>,
    pub commit_file_diff: Option<FileDiffData>,
    pub compare_mode: bool,
    pub compare_tab: CompareTab,
    pub compare_data: Option<BranchCompare>,
    pub commit_summary_expanded: bool,

    // Commit composer state
    pub commit_summary: TextEdit,
    pub commit_description: TextEdit,
    pub amend_mode: bool,
    pub show_co_authors: bool,
    pub co_authors_input: TextEdit,
    pub co_authors: Vec<CoAuthor>,
    pub undo_commit: Option<UndoCommitInfo>,

    // Filters & modal form TextEdits
    pub show_changes_filter: bool,
    pub changes_filter: TextEdit,
    pub history_filter: TextEdit,
    pub repo_filter: TextEdit,
    pub branch_filter: TextEdit,
    pub worktree_filter: TextEdit,
    pub clone_filter: TextEdit,
    pub modal_field_1: TextEdit,
    pub modal_field_2: TextEdit,
    pub modal_field_3: TextEdit,
    pub modal_textarea: TextEdit,
    pub merge_preview: Option<MergeTreePreview>,

    // UI overlays, chrome & layout widths
    pub foldout: Foldout,
    pub branch_foldout_tab: BranchFoldoutTab,
    pub dialog: Dialog,
    pub banner: Banner,
    pub context_menu: Option<ContextMenuState>,
    pub drag: DragState,
    pub progress: Option<GitProgress>,
    pub toasts: Vec<ToastNotice>,
    pub next_toast_id: u64,
    pub clock_secs: f64,
    pub last_auto_fetch_secs: f64,
    pub sidebar_width: f32,
    pub commit_files_width: f32,
    pub dragging_sidebar_resize: bool,
    pub dragging_commit_files_resize: bool,
    pub repo_gitignore_cache: String,
    pub repo_user_name_cache: String,
    pub repo_user_email_cache: String,
    pub repo_settings_loaded: bool,

    // Background worker channels
    pub bg_tx: Option<Sender<BgRequest>>,
    pub bg_rx: Option<Receiver<BgReply>>,
    pub fixture_mode: bool,

    // Race protection, native clipboard & revisions
    pub bootstrapped: bool,
    pub pending_clipboard: Option<String>,
    pub next_request_seq: Cell<u64>,
    pub pending_working_diff_seq: Cell<u64>,
    pub pending_commit_diff_seq: Cell<u64>,
    pub pending_stash_diff_seq: Cell<u64>,
    pub pending_conflict_preview_seq: Cell<u64>,
    pub pending_search_seq: Cell<u64>,
    pub pending_more_commits_seq: Cell<u64>,
    pub pending_compare_seq: Cell<u64>,
    pub pending_merge_preview_seq: Cell<u64>,
    pub pending_commit_details_seq: Cell<u64>,
    pub pending_undo_seq: Cell<u64>,
    pub pending_stash_seq: Cell<u64>,
    pub pending_commit_msg_seq: Cell<u64>,
    pub pending_commit_seq: Cell<u64>,
    pub pending_stash_files_seq: Cell<u64>,
    pub pending_reflog_seq: Cell<u64>,
    pub pending_file_history_seq: Cell<u64>,
    pub pending_remotes_seq: Cell<u64>,
    pub pending_refresh_seq: Cell<u64>,
    pub status_revision: u64,
    pub history_revision: u64,

    // Extended repo, diff, history & overlay state
    pub remotes: Vec<RemoteInfo>,
    pub commit_graph: Vec<CommitGraphRow>,
    pub has_more_commits: bool,
    pub loading_more_commits: bool,
    pub history_loading: bool,
    pub reflog_entries: Vec<ReflogEntry>,
    pub file_history_commits: Vec<Commit>,
    pub conflict_preview_path: Option<String>,
    pub conflict_preview_text: String,
    pub conflict_preview_loading: bool,
    pub command_logs: Vec<GitCommandLog>,
    pub commit_error: Option<String>,
    pub active_stash_index: usize,
    pub diff_context_by_file: BTreeMap<String, u32>,
    pub diff_search_open: bool,
    pub diff_search: TextEdit,
    pub diff_search_match_index: usize,
    pub pr_filter: TextEdit,
    pub merge_filter: TextEdit,
    pub palette_query: TextEdit,
    pub remote_name_input: TextEdit,
    pub remote_url_input: TextEdit,
    pub foldout_selected_index: usize,
    pub autocomplete_in_description: bool,
    pub collapsed_changes_dirs: BTreeSet<String>,
    pub collapsed_history_dirs: BTreeSet<String>,
    pub pending_discard_selection: Option<(FileChange, LineSelection)>,

    // OpenCode read-only commit message generation
    pub opencode_models: Vec<OpenCodeModelInfo>,
    pub loading_opencode_models: bool,
    pub opencode_models_error: Option<String>,
    pub model_filter: TextEdit,
    pub generating_commit_message: bool,
    pub commit_msg_snapshot: Option<(String, String)>,
}

impl Default for AppState {
    fn default() -> Self {
        Self::new_empty()
    }
}

impl AppState {
    pub fn new_empty() -> Self {
        // Zero disk/process I/O in init() so first frame paints in <15ms; real store,
        // editors, shells, and initial repo load asynchronously via BgCommand::BootstrapApp.
        let store = PersistedStore::default();
        let editors = Vec::new();
        let shells = Vec::new();
        let sidebar_width = (store.prefs.sidebar_width as f32).clamp(200.0, 520.0);
        let commit_files_width = (store.prefs.commit_files_width as f32).clamp(180.0, 460.0);
        Self {
            store,
            editors,
            shells,
            system_dark: true,
            active_worktree_path: None,
            status: WorkingTreeStatus::default(),
            branches: Vec::new(),
            worktrees: Vec::new(),
            commits: Vec::new(),
            tags: Vec::new(),
            pull_requests: Vec::new(),
            remote_repos: Vec::new(),
            autocomplete_items: Vec::new(),
            active_tab: SidebarTab::Changes,
            tab_direction: 0,
            selected_change_paths: BTreeSet::new(),
            active_change_path: None,
            viewing_stash: false,
            active_stash_file: None,
            active_diff: None,
            diff_context_lines: 3,
            diff_revision: 1,
            force_large_paths: BTreeSet::new(),
            diff_options_open: false,
            commit_in_flight: false,
            undo_in_flight: false,
            stash_in_flight: false,
            history_search_active: None,
            repo_generation: 1,
            image_diff_mode: ImageDiffMode::TwoUp,
            image_swipe_fraction: 0.5,
            image_onion_opacity: 0.5,
            selected_commit_shas: Vec::new(),
            commit_details: None,
            active_commit_file: None,
            commit_file_diff: None,
            compare_mode: false,
            compare_tab: CompareTab::Behind,
            compare_data: None,
            commit_summary_expanded: false,
            commit_summary: TextEdit::new(""),
            commit_description: TextEdit::new(""),
            amend_mode: false,
            show_co_authors: false,
            co_authors_input: TextEdit::new(""),
            co_authors: Vec::new(),
            undo_commit: None,
            show_changes_filter: false,
            changes_filter: TextEdit::new(""),
            history_filter: TextEdit::new(""),
            repo_filter: TextEdit::new(""),
            branch_filter: TextEdit::new(""),
            worktree_filter: TextEdit::new(""),
            clone_filter: TextEdit::new(""),
            modal_field_1: TextEdit::new(""),
            modal_field_2: TextEdit::new(""),
            modal_field_3: TextEdit::new(""),
            modal_textarea: TextEdit::new(""),
            merge_preview: None,
            foldout: Foldout::None,
            branch_foldout_tab: BranchFoldoutTab::Branches,
            dialog: Dialog::None,
            banner: Banner::None,
            context_menu: None,
            drag: DragState::None,
            progress: None,
            toasts: Vec::new(),
            next_toast_id: 1,
            clock_secs: 0.0,
            last_auto_fetch_secs: 0.0,
            sidebar_width,
            commit_files_width,
            dragging_sidebar_resize: false,
            dragging_commit_files_resize: false,
            repo_gitignore_cache: String::new(),
            repo_user_name_cache: String::new(),
            repo_user_email_cache: String::new(),
            repo_settings_loaded: false,
            bg_tx: None,
            bg_rx: None,
            fixture_mode: false,
            bootstrapped: false,
            pending_clipboard: None,
            next_request_seq: Cell::new(1),
            pending_working_diff_seq: Cell::new(0),
            pending_commit_diff_seq: Cell::new(0),
            pending_stash_diff_seq: Cell::new(0),
            pending_conflict_preview_seq: Cell::new(0),
            pending_search_seq: Cell::new(0),
            pending_more_commits_seq: Cell::new(0),
            pending_compare_seq: Cell::new(0),
            pending_merge_preview_seq: Cell::new(0),
            pending_commit_details_seq: Cell::new(0),
            pending_undo_seq: Cell::new(0),
            pending_stash_seq: Cell::new(0),
            pending_commit_msg_seq: Cell::new(0),
            pending_commit_seq: Cell::new(0),
            pending_stash_files_seq: Cell::new(0),
            pending_reflog_seq: Cell::new(0),
            pending_file_history_seq: Cell::new(0),
            pending_remotes_seq: Cell::new(0),
            pending_refresh_seq: Cell::new(0),
            status_revision: 1,
            history_revision: 1,
            remotes: Vec::new(),
            commit_graph: Vec::new(),
            has_more_commits: false,
            loading_more_commits: false,
            history_loading: false,
            reflog_entries: Vec::new(),
            file_history_commits: Vec::new(),
            conflict_preview_path: None,
            conflict_preview_text: String::new(),
            conflict_preview_loading: false,
            command_logs: Vec::new(),
            commit_error: None,
            active_stash_index: 0,
            diff_context_by_file: BTreeMap::new(),
            diff_search_open: false,
            diff_search: TextEdit::new(""),
            diff_search_match_index: 0,
            pr_filter: TextEdit::new(""),
            merge_filter: TextEdit::new(""),
            palette_query: TextEdit::new(""),
            remote_name_input: TextEdit::new(""),
            remote_url_input: TextEdit::new(""),
            foldout_selected_index: 0,
            autocomplete_in_description: false,
            collapsed_changes_dirs: BTreeSet::new(),
            collapsed_history_dirs: BTreeSet::new(),
            pending_discard_selection: None,
            opencode_models: Vec::new(),
            loading_opencode_models: false,
            opencode_models_error: None,
            model_filter: TextEdit::new(""),
            generating_commit_message: false,
            commit_msg_snapshot: None,
        }
    }

    #[allow(dead_code)]
    pub fn is_dark(&self) -> bool {
        match self.store.prefs.theme {
            ThemePreference::Dark => true,
            ThemePreference::Light => false,
            ThemePreference::System => self.system_dark,
        }
    }

    #[allow(dead_code)]
    pub fn theme(&self) -> GitTheme {
        GitTheme::for_mode(self.is_dark())
    }

    /// Resolve the active theme taking the live OS `system_dark` appearance into account.
    pub fn theme_for(&self, system_dark: bool) -> GitTheme {
        let dark = match self.store.prefs.theme {
            ThemePreference::Dark => true,
            ThemePreference::Light => false,
            ThemePreference::System => system_dark,
        };
        GitTheme::for_mode(dark)
    }

    pub fn selected_repo(&self) -> Option<&Repository> {
        let id = self.store.selected_repo_id.as_ref()?;
        self.store.repositories.iter().find(|r| &r.id == id)
    }

    pub fn active_repo_path(&self) -> Option<PathBuf> {
        if let Some(wt) = &self.active_worktree_path {
            return Some(wt.clone());
        }
        self.selected_repo().map(|r| r.path.clone())
    }

    fn present_repo_path(&self) -> Option<PathBuf> {
        self.selected_repo()
            .is_some_and(|r| !r.missing)
            .then(|| self.active_repo_path())
            .flatten()
    }

    pub fn current_branch_name(&self) -> &str {
        self.status
            .current_branch
            .as_deref()
            .unwrap_or(if self.status.is_detached {
                "detached HEAD"
            } else {
                "main"
            })
    }

    pub fn active_pr(&self) -> Option<&PullRequest> {
        let branch = self.status.current_branch.as_deref()?;
        self.pull_requests.iter().find(|pr| pr.head_ref == branch)
    }

    pub fn active_account(&self) -> Option<&GitAccount> {
        self.store.accounts.first()
    }

    pub fn selected_editor(&self) -> Option<&ExternalEditor> {
        self.editors
            .iter()
            .find(|e| e.id == self.store.prefs.selected_editor_id)
            .or_else(|| self.editors.first())
    }

    pub fn selected_shell(&self) -> Option<&ExternalShell> {
        self.shells
            .iter()
            .find(|s| s.id == self.store.prefs.selected_shell_id)
            .or_else(|| self.shells.first())
    }

    pub fn send_bg(&self, cmd: BgCommand) {
        let _ = self.try_send_bg(cmd);
    }

    /// Send a command tagged with the current `repo_generation` and a fresh monotonic sequence id.
    /// Returns `0` when the worker channel is absent or closed (preserving the `u64` return type
    /// for existing callers that assign directly into `pending_*_diff_seq`).
    pub fn send_bg_tracked(&self, cmd: BgCommand) -> u64 {
        self.try_send_bg(cmd).unwrap_or(0)
    }

    /// Send a command tagged with the current `repo_generation` and a fresh monotonic sequence id,
    /// returning `Some(seq)` only when queued successfully and storing `seq` for commands whose
    /// replies are checked for staleness.
    pub fn try_send_bg(&self, cmd: BgCommand) -> Option<u64> {
        let tx = self.bg_tx.as_ref()?;
        let seq = self.next_request_seq.get();
        self.next_request_seq.set(seq.wrapping_add(1).max(1));
        let tracked_slot = match &cmd {
            BgCommand::LoadWorkingDiff { .. } => Some(&self.pending_working_diff_seq),
            BgCommand::LoadCommitFileDiff { .. } => Some(&self.pending_commit_diff_seq),
            BgCommand::LoadStashFileDiff { .. } => Some(&self.pending_stash_diff_seq),
            BgCommand::LoadConflictPreview { .. } => Some(&self.pending_conflict_preview_seq),
            BgCommand::SearchCommits { .. } => Some(&self.pending_search_seq),
            BgCommand::LoadMoreCommits { .. } => Some(&self.pending_more_commits_seq),
            BgCommand::CompareBranch { .. } => Some(&self.pending_compare_seq),
            BgCommand::PreviewMerge { .. } | BgCommand::PreviewRebase { .. } => {
                Some(&self.pending_merge_preview_seq)
            }
            BgCommand::LoadCommitDetails { .. } => Some(&self.pending_commit_details_seq),
            BgCommand::UndoLastCommit { .. } => Some(&self.pending_undo_seq),
            BgCommand::StashAll { .. }
            | BgCommand::RestoreStash { .. }
            | BgCommand::DropStash { .. } => Some(&self.pending_stash_seq),
            BgCommand::GenerateCommitMessage { .. } => Some(&self.pending_commit_msg_seq),
            BgCommand::CreateCommit { .. } => Some(&self.pending_commit_seq),
            BgCommand::LoadStashFiles { .. } => Some(&self.pending_stash_files_seq),
            BgCommand::LoadReflog { .. } => Some(&self.pending_reflog_seq),
            BgCommand::LoadFileHistory { .. } => Some(&self.pending_file_history_seq),
            BgCommand::ListRemotes { .. } => Some(&self.pending_remotes_seq),
            BgCommand::RefreshRepo { .. } => Some(&self.pending_refresh_seq),
            _ => None,
        };
        let req = BgRequest {
            generation: self.repo_generation,
            seq,
            cmd,
        };
        if let Err(err) = tx.send(req) {
            tracing::warn!(%err, "worker channel closed");
            return None;
        }
        if let Some(slot) = tracked_slot {
            slot.set(seq);
        }
        Some(seq)
    }

    /// Queue `text` for Rune's native non-blocking clipboard (`tx.copy`) on the next poll
    /// and optionally show a confirmation toast.
    pub fn copy_text(&mut self, text: impl Into<String>, toast: impl Into<String>) {
        self.pending_clipboard = Some(text.into());
        let msg = toast.into();
        if !msg.is_empty() {
            self.push_toast(msg, false);
        }
    }

    /// Open a target file or repository using the selected editor (and shell for TUI editors).
    pub fn open_path_in_editor(&mut self, target: &std::path::Path) {
        let Some(editor) = self.selected_editor().cloned() else {
            self.push_toast(
                "No external editor configured. Choose one in Preferences → Integrations.",
                true,
            );
            return;
        };
        let shell = self.selected_shell().cloned();
        if let Err(err) = persist::open_in_editor_with_shell(&editor, shell.as_ref(), target) {
            self.push_toast(format!("Couldn't open {}: {err}", editor.name), true);
        }
    }

    fn open_path_in_shell(&mut self, target: &std::path::Path) {
        let Some(shell) = self.selected_shell().cloned() else {
            self.push_toast(
                "No shell configured. Choose one in Preferences → Integrations.",
                true,
            );
            return;
        };
        if let Err(err) = persist::open_in_shell(&shell, target) {
            self.push_toast(format!("Couldn't open {}: {err}", shell.name), true);
        }
    }

    /// Recompute the History commit graph layout from `self.commits`.
    pub fn rebuild_commit_graph(&mut self) {
        self.commit_graph = history::compute_commit_graph(&self.commits);
        self.history_revision = self.history_revision.wrapping_add(1);
    }

    /// Resolve the hosting account matching the currently selected repository's host.
    pub fn account_for_selected_repo(&self) -> Option<&GitAccount> {
        match &self.selected_repo()?.host {
            RepoHost::Origin { host, .. } => self.account_for_origin(host),
            RepoHost::GitHub {
                enterprise_host, ..
            } => self.account_for_host(enterprise_host.as_deref()),
            RepoHost::Other => None,
        }
    }

    /// Preferred context line count for `path` (falls back to `self.diff_context_lines`).
    pub fn context_lines_for(&self, path: &str) -> u32 {
        self.diff_context_by_file
            .get(path)
            .copied()
            .unwrap_or(self.diff_context_lines)
    }

    pub fn push_toast(&mut self, message: impl Into<String>, is_error: bool) {
        let id = self.next_toast_id;
        self.next_toast_id += 1;
        self.toasts.push(ToastNotice {
            id,
            message: message.into(),
            is_error,
            expires_at: self.clock_secs + 4.0,
        });
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
    }

    pub fn save_prefs(&self) {
        if !self.fixture_mode
            && self.bootstrapped
            && let Err(err) = persist::save_store(&self.store)
        {
            tracing::warn!(%err, "failed to save store");
        }
    }

    pub fn set_tab(&mut self, tab: SidebarTab) {
        if self.active_tab != tab {
            self.tab_direction = if tab == SidebarTab::History { 1 } else { -1 };
            self.active_tab = tab;
            self.diff_options_open = false;
            self.diff_search_match_index = 0;
        }
    }

    pub fn toggle_foldout(&mut self, target: Foldout) {
        self.context_menu = None;
        self.diff_options_open = false;
        if self.foldout == target {
            self.foldout = Foldout::None;
        } else {
            self.foldout = target;
            self.foldout_selected_index = 0;
            match target {
                Foldout::Repositories => self.repo_filter.clear(),
                Foldout::Branches => {
                    self.branch_filter.clear();
                    self.pr_filter.clear();
                }
                Foldout::Worktrees => self.worktree_filter.clear(),
                Foldout::None => {}
            }
        }
    }

    pub fn close_overlays(&mut self) -> bool {
        if self.context_menu.is_some() {
            self.context_menu = None;
            return true;
        }
        if self.dialog != Dialog::None {
            let prev = std::mem::replace(&mut self.dialog, Dialog::None);
            self.merge_preview = None;
            self.pending_discard_selection = None;
            self.conflict_preview_path = None;
            self.conflict_preview_text.clear();
            self.conflict_preview_loading = false;
            if matches!(prev, Dialog::Preferences { .. }) {
                self.modal_field_1.clear();
                self.modal_field_2.clear();
                self.modal_field_3.clear();
                self.modal_textarea.clear();
                self.remote_url_input.clear();
            }
            return true;
        }
        if self.foldout != Foldout::None {
            self.foldout = Foldout::None;
            return true;
        }
        if self.diff_options_open {
            self.diff_options_open = false;
            return true;
        }
        if self.diff_search_open {
            self.diff_search_open = false;
            return true;
        }
        false
    }

    pub fn open_preferences(&mut self, tab: SettingsTab) {
        self.foldout = Foldout::None;
        self.diff_options_open = false;
        self.modal_textarea.clear();
        self.modal_field_3.clear();
        if tab == SettingsTab::Git {
            self.modal_field_1
                .replace_text(self.store.prefs.git_user_name.clone());
            self.modal_field_2
                .replace_text(self.store.prefs.git_user_email.clone());
            self.modal_field_3
                .replace_text(self.store.prefs.default_branch_name.clone());
            self.remote_url_input.replace_text(
                self.store
                    .prefs
                    .clone_base_dir
                    .to_string_lossy()
                    .to_string(),
            );
        } else if tab == SettingsTab::Ai {
            self.model_filter.clear();
            if self.opencode_models.is_empty() && !self.loading_opencode_models {
                self.request_opencode_models();
            }
        }
        self.dialog = Dialog::Preferences { tab };
    }

    pub fn select_repository(&mut self, repo_id: RepoId) {
        self.store.selected_repo_id = Some(repo_id);
        self.active_worktree_path = None;
        self.reset_repo_scoped_state();
        self.save_prefs();
        self.request_refresh();
        self.request_github_metadata();
    }

    pub fn switch_worktree(&mut self, path: PathBuf) {
        self.active_worktree_path = Some(path);
        self.reset_repo_scoped_state();
        self.request_refresh();
        self.request_github_metadata();
    }

    pub fn reset_repo_scoped_state(&mut self) {
        self.repo_generation = self.repo_generation.wrapping_add(1);
        self.foldout = Foldout::None;
        if matches!(self.dialog, Dialog::Preferences { .. }) {
            self.modal_field_1.clear();
            self.modal_field_2.clear();
            self.modal_field_3.clear();
            self.modal_textarea.clear();
            self.remote_url_input.clear();
        }
        self.dialog = Dialog::None;
        self.context_menu = None;
        self.drag = DragState::None;
        self.progress = None;
        self.status = WorkingTreeStatus::default();
        self.branches.clear();
        self.worktrees.clear();
        self.commits.clear();
        self.tags.clear();
        self.selected_change_paths.clear();
        self.active_change_path = None;
        self.active_diff = None;
        self.diff_context_lines = 3;
        self.diff_options_open = false;
        self.diff_revision = self.diff_revision.wrapping_add(1);
        self.force_large_paths.clear();
        self.selected_commit_shas.clear();
        self.commit_details = None;
        self.active_commit_file = None;
        self.commit_file_diff = None;
        self.viewing_stash = false;
        self.active_stash_file = None;
        self.commit_summary.clear();
        self.commit_description.clear();
        self.co_authors.clear();
        self.co_authors_input.clear();
        self.show_co_authors = false;
        self.changes_filter.clear();
        self.show_changes_filter = false;
        self.history_filter.clear();
        self.undo_commit = None;
        self.commit_in_flight = false;
        self.undo_in_flight = false;
        self.stash_in_flight = false;
        self.amend_mode = false;
        self.pull_requests.clear();
        self.autocomplete_items.clear();
        self.compare_mode = false;
        self.compare_data = None;
        self.merge_preview = None;
        self.history_search_active = None;
        self.banner = Banner::None;
        self.last_auto_fetch_secs = self.clock_secs;
        self.repo_gitignore_cache.clear();
        self.repo_user_name_cache.clear();
        self.repo_user_email_cache.clear();
        self.repo_settings_loaded = false;
        self.pending_conflict_preview_seq.set(0);
        self.pending_search_seq.set(0);
        self.pending_more_commits_seq.set(0);
        self.pending_compare_seq.set(0);
        self.pending_merge_preview_seq.set(0);
        self.pending_commit_details_seq.set(0);
        self.pending_undo_seq.set(0);
        self.pending_stash_seq.set(0);
        self.pending_commit_msg_seq.set(0);
        self.pending_commit_seq.set(0);
        self.pending_stash_files_seq.set(0);
        self.pending_reflog_seq.set(0);
        self.pending_file_history_seq.set(0);
        self.pending_remotes_seq.set(0);
        self.pending_refresh_seq.set(0);
        self.remotes.clear();
        self.commit_graph.clear();
        self.has_more_commits = false;
        self.loading_more_commits = false;
        self.history_loading = !self.fixture_mode;
        self.reflog_entries.clear();
        self.file_history_commits.clear();
        self.conflict_preview_path = None;
        self.conflict_preview_text.clear();
        self.conflict_preview_loading = false;
        self.commit_error = None;
        self.generating_commit_message = false;
        self.commit_msg_snapshot = None;
        self.active_stash_index = 0;
        self.diff_context_by_file.clear();
        self.diff_search_open = false;
        self.diff_search.clear();
        self.diff_search_match_index = 0;
        self.collapsed_changes_dirs.clear();
        self.collapsed_history_dirs.clear();
        self.pending_discard_selection = None;
        self.status_revision = self.status_revision.wrapping_add(1);
        self.history_revision = self.history_revision.wrapping_add(1);
    }

    /// Trigger a fast local-only git refresh + fs watcher update (never hits GitHub network).
    pub fn request_refresh(&self) {
        if self.fixture_mode {
            return;
        }
        if let Some(repo_path) = self.active_repo_path() {
            let default_branch = self
                .selected_repo()
                .map(|r| r.default_branch.clone())
                .unwrap_or_else(|| "main".to_string());
            self.send_bg(BgCommand::RefreshRepo {
                repo_path: repo_path.clone(),
                default_branch,
                all_branches: self.store.prefs.history_all_branches,
            });
            self.send_bg(BgCommand::WatchRepo { repo_path });
        }
    }

    /// Fetch GitHub/Origin PRs, autocomplete, and Origin repo metadata on explicit triggers.
    pub fn request_github_metadata(&self) {
        if self.fixture_mode {
            return;
        }
        if let (Some(acc), Some(repo)) = (self.account_for_selected_repo(), self.selected_repo())
            && let Some((owner, name)) = repo.github_owner_repo()
        {
            self.send_bg(BgCommand::FetchPullRequests {
                account: acc.clone(),
                owner: owner.to_string(),
                repo: name.to_string(),
            });
            self.send_bg(BgCommand::FetchAutocomplete {
                account: acc.clone(),
                owner: owner.to_string(),
                repo: name.to_string(),
            });
            if repo.is_origin() {
                self.send_bg(BgCommand::FetchOriginRepoMeta {
                    account: acc.clone(),
                    repo_id: repo.id.clone(),
                    owner: owner.to_string(),
                    repo: name.to_string(),
                });
            }
        }
    }

    /// Find an authenticated Origin account whose endpoint matches `host` (never returns GitHub).
    pub fn account_for_origin(&self, host: &str) -> Option<&GitAccount> {
        let target = extract_host(host)?;
        self.store.accounts.iter().find(|a| {
            a.is_origin() && extract_host(&a.endpoint).as_deref() == Some(target.as_str())
        })
    }

    /// Find an authenticated GitHub account whose endpoint matches `enterprise_host` (or GitHub.com).
    pub fn account_for_host(&self, enterprise_host: Option<&str>) -> Option<&GitAccount> {
        if let Some(h) = enterprise_host {
            let target = extract_host(h)?;
            self.store.accounts.iter().find(|a| {
                !a.is_origin()
                    && a.is_enterprise
                    && extract_host(&a.endpoint).as_deref() == Some(target.as_str())
            })
        } else {
            self.store
                .accounts
                .iter()
                .find(|a| !a.is_origin() && !a.is_enterprise)
        }
    }

    pub fn clear_modal_fields(&mut self) {
        self.modal_field_1.clear();
        self.modal_field_2.clear();
        self.modal_field_3.clear();
        self.modal_textarea.clear();
    }

    pub fn select_change_file(&mut self, path: String) {
        let switched =
            self.viewing_stash || self.active_change_path.as_deref() != Some(path.as_str());
        self.viewing_stash = false;
        self.active_change_path = Some(path.clone());
        self.selected_change_paths.clear();
        self.selected_change_paths.insert(path.clone());
        self.diff_search_match_index = 0;
        if self.fixture_mode {
            return;
        }
        if switched {
            self.diff_context_lines = 3;
            self.active_stash_file = None;
            self.active_diff = None;
            self.diff_revision = self.diff_revision.wrapping_add(1);
        }
        if let (Some(repo_path), Some(file)) = (
            self.active_repo_path(),
            self.status.files.iter().find(|f| f.path == path).cloned(),
        ) {
            let context_lines = self.context_lines_for(&path);
            self.send_bg(BgCommand::LoadWorkingDiff {
                repo_path,
                file,
                hide_whitespace: self.store.prefs.hide_whitespace_changes,
                context_lines,
                force_large: self.force_large_paths.contains(&path),
            });
        }
    }

    pub fn select_commit(&mut self, sha: String, additive: bool, range_extend: bool) {
        let prev = self.selected_commit_shas.clone();
        if range_extend && !self.selected_commit_shas.is_empty() {
            if let (Some(first), Some(target)) = (
                self.commits
                    .iter()
                    .position(|c| c.sha == self.selected_commit_shas[0]),
                self.commits.iter().position(|c| c.sha == sha),
            ) {
                let (lo, hi) = if first <= target {
                    (first, target)
                } else {
                    (target, first)
                };
                self.selected_commit_shas = self.commits[lo..=hi]
                    .iter()
                    .map(|c| c.sha.clone())
                    .collect();
            }
        } else if additive {
            if let Some(pos) = self.selected_commit_shas.iter().position(|s| s == &sha) {
                if self.selected_commit_shas.len() > 1 {
                    self.selected_commit_shas.remove(pos);
                }
            } else {
                self.selected_commit_shas.push(sha);
            }
        } else {
            self.selected_commit_shas = vec![sha];
        }
        if self.fixture_mode {
            return;
        }
        if self.selected_commit_shas != prev {
            self.commit_details = None;
            self.active_commit_file = None;
            self.commit_file_diff = None;
            self.commit_summary_expanded = false;
        }
        if let Some(repo_path) = self.active_repo_path() {
            let selected: Vec<Commit> = self
                .commits
                .iter()
                .filter(|c| self.selected_commit_shas.contains(&c.sha))
                .cloned()
                .collect();
            if !selected.is_empty() {
                self.send_bg(BgCommand::LoadCommitDetails {
                    repo_path,
                    commits: selected,
                });
            }
        }
    }

    pub fn selected_file_count(&self) -> usize {
        self.status
            .files
            .iter()
            .filter(|f| !f.selection.is_none())
            .count()
    }

    pub fn can_commit(&self) -> bool {
        let has_files = self.selected_file_count() > 0 || self.amend_mode;
        let has_summary = !self.commit_summary.text.trim().is_empty();
        has_files
            && has_summary
            && !self.commit_in_flight
            && self.selected_repo().is_some_and(|r| !r.missing)
    }

    pub fn trigger_commit(&mut self) {
        if self.commit_in_flight || !self.can_commit() {
            return;
        }
        let Some(repo_path) = self.active_repo_path() else {
            return;
        };
        let req = CommitRequest {
            summary: self.commit_summary.text.clone(),
            description: self.commit_description.text.clone(),
            co_authors: self.co_authors.clone(),
            amend: self.amend_mode,
            files: self.status.files.clone(),
        };
        if self.fixture_mode {
            self.undo_commit = Some(UndoCommitInfo {
                sha: "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678".into(),
                short_sha: "a1b2c3d".into(),
                summary: req.summary.clone(),
                body: req.description.clone(),
                co_authors: req.co_authors.clone(),
                timestamp: 1796140800,
            });
            self.commit_summary.clear();
            self.commit_description.clear();
            self.co_authors.clear();
            self.amend_mode = false;
            self.push_toast("Committed changes", false);
            return;
        }
        self.commit_error = None;
        if self
            .try_send_bg(BgCommand::CreateCommit { repo_path, req })
            .is_some()
        {
            self.commit_in_flight = true;
        }
    }

    pub fn execute_context_action(&mut self, action: ContextMenuAction) {
        self.context_menu = None;
        let repo_path = self.present_repo_path();
        match action {
            ContextMenuAction::DiscardFile(path) => {
                self.dialog = Dialog::DiscardChanges {
                    paths: vec![path],
                    discard_all: false,
                };
            }
            ContextMenuAction::DiscardAllChanges => {
                self.dialog = Dialog::DiscardChanges {
                    paths: Vec::new(),
                    discard_all: true,
                };
            }
            ContextMenuAction::StashAllChanges => {
                if self.stash_in_flight || self.progress.is_some() {
                    return;
                }
                if let Some(p) = repo_path {
                    let b = self.current_branch_name().to_string();
                    if self
                        .try_send_bg(BgCommand::StashAll {
                            repo_path: p,
                            branch_name: b,
                        })
                        .is_some()
                    {
                        self.stash_in_flight = true;
                    }
                }
            }
            ContextMenuAction::IgnoreFile(path) => {
                if let Some(p) = repo_path {
                    self.send_bg(BgCommand::IgnorePattern {
                        repo_path: p,
                        pattern: path,
                    });
                }
            }
            ContextMenuAction::IgnoreExtension(ext) => {
                if let Some(p) = repo_path {
                    self.send_bg(BgCommand::IgnorePattern {
                        repo_path: p,
                        pattern: format!("*.{ext}"),
                    });
                }
            }
            ContextMenuAction::OpenFileInEditor(path) => {
                if let Some(p) = repo_path {
                    self.open_path_in_editor(&p.join(path));
                }
            }
            ContextMenuAction::RevealFile(path) => {
                if let Some(p) = repo_path
                    && let Err(err) = persist::reveal_in_file_manager(&p.join(path))
                {
                    self.push_toast(format!("Reveal failed: {err}"), true);
                }
            }
            ContextMenuAction::CopyFilePath(path) => {
                if let Some(p) = repo_path {
                    let full = p.join(path).to_string_lossy().to_string();
                    self.copy_text(full, "Copied full path");
                }
            }
            ContextMenuAction::CopyRelativePath(path) => {
                self.copy_text(path, "Copied relative path");
            }
            ContextMenuAction::IncludeAllFiles => {
                for f in &mut self.status.files {
                    f.selection = LineSelection::All;
                }
                self.status_revision = self.status_revision.wrapping_add(1);
            }
            ContextMenuAction::ExcludeAllFiles => {
                for f in &mut self.status.files {
                    f.selection = LineSelection::None;
                }
                self.status_revision = self.status_revision.wrapping_add(1);
            }
            ContextMenuAction::AmendCommit => {
                if self.commit_in_flight || self.progress.is_some() {
                    return;
                }
                let head_msg = self.status.head_sha.as_deref().and_then(|head| {
                    self.commits
                        .iter()
                        .find(|c| c.sha == head)
                        .map(|c| (c.summary.clone(), c.body.clone()))
                        .or_else(|| {
                            self.undo_commit
                                .as_ref()
                                .filter(|u| u.sha == head)
                                .map(|u| (u.summary.clone(), u.body.clone()))
                        })
                });
                if let Some((summary, body)) = head_msg {
                    self.viewing_stash = false;
                    self.active_stash_file = None;
                    self.set_tab(SidebarTab::Changes);
                    self.amend_mode = true;
                    self.commit_error = None;
                    self.commit_summary.replace_text(summary);
                    self.commit_description.replace_text(body);
                }
            }
            ContextMenuAction::UndoCommit => {
                if self.undo_in_flight || self.progress.is_some() {
                    return;
                }
                if let Some(p) = repo_path
                    && self
                        .try_send_bg(BgCommand::UndoLastCommit { repo_path: p })
                        .is_some()
                {
                    self.undo_in_flight = true;
                }
            }
            ContextMenuAction::RevertCommit(sha) => {
                if self.progress.is_some() {
                    return;
                }
                if let Some(p) = repo_path {
                    self.send_bg(BgCommand::RevertCommit { repo_path: p, sha });
                }
            }
            ContextMenuAction::ResetCommit(sha, mode) => {
                if let Some(c) = self.commits.iter().find(|c| c.sha == sha).cloned() {
                    self.dialog = Dialog::ResetConfirm {
                        sha: c.sha,
                        short_sha: c.short_sha,
                        summary: c.summary,
                        mode,
                    };
                }
            }
            ContextMenuAction::CheckoutCommit(sha) => {
                if self.progress.is_some() {
                    return;
                }
                if !self.status.files.is_empty() {
                    self.push_toast("Commit or stash your changes before checking out.", true);
                    return;
                }
                if let Some(p) = repo_path {
                    self.send_bg(BgCommand::CheckoutCommit { repo_path: p, sha });
                }
            }
            ContextMenuAction::CherryPickCommits(shas) => {
                self.dialog = Dialog::CherryPick {
                    shas,
                    target_branch: None,
                };
            }
            ContextMenuAction::SquashSelectedCommits => {
                let mut ordered = self.selected_commit_shas.clone();
                ordered.retain(|sha| self.commits.iter().any(|c| &c.sha == sha));
                if ordered.len() < 2 {
                    return;
                }
                ordered.sort_by_key(|sha| {
                    self.commits
                        .iter()
                        .position(|c| &c.sha == sha)
                        .unwrap_or(usize::MAX)
                });
                let target = ordered.last().cloned().unwrap_or_default();
                let sources = ordered[..ordered.len() - 1].to_vec();
                let combined = self
                    .commits
                    .iter()
                    .find(|c| c.sha == target)
                    .map(|c| c.summary.clone())
                    .unwrap_or_default();
                self.modal_field_1.replace_text(combined);
                self.modal_textarea.clear();
                self.dialog = Dialog::SquashCommits {
                    target_sha: target,
                    source_shas: sources,
                };
            }
            ContextMenuAction::CreateBranchFromCommit(sha) => {
                self.modal_field_1.clear();
                self.dialog = Dialog::CreateBranch {
                    from_commit: Some(sha),
                    use_default_branch: false,
                };
            }
            ContextMenuAction::CreateTagOnCommit(sha) => {
                self.modal_field_1.clear();
                self.modal_field_2.clear();
                self.dialog = Dialog::CreateTag {
                    target_sha: sha,
                    push_to_remote: false,
                };
            }
            ContextMenuAction::CopyCommitSha(sha) => {
                self.copy_text(sha, "Copied commit SHA");
            }
            ContextMenuAction::ViewCommitOnGitHub(sha) => {
                if let Some(repo) = self.selected_repo()
                    && let Some(url) = github::web_commit_url_for_host(&repo.host, &sha)
                {
                    open_external_url(&url);
                }
            }
            ContextMenuAction::SwitchBranch(name, is_remote) => {
                if !self.status.files.is_empty() {
                    self.dialog = Dialog::SwitchBranchDirty {
                        target_branch: name,
                        is_remote,
                        leave_on_current: true,
                    };
                } else {
                    if self.progress.is_some() {
                        return;
                    }
                    if let Some(p) = repo_path {
                        self.foldout = Foldout::None;
                        self.send_bg(BgCommand::SwitchBranch {
                            repo_path: p,
                            name,
                            is_remote,
                            stash_first: false,
                        });
                    }
                }
            }
            ContextMenuAction::RenameBranch(old_name) => {
                self.modal_field_1.replace_text(old_name.clone());
                self.dialog = Dialog::RenameBranch { old_name };
            }
            ContextMenuAction::DeleteBranch(branch_name) => {
                self.dialog = Dialog::DeleteBranch {
                    branch_name,
                    delete_remote: false,
                    force: false,
                };
            }
            ContextMenuAction::MergeBranchIntoCurrent(branch) => {
                self.merge_preview = None;
                self.merge_filter.clear();
                self.dialog = Dialog::MergeOrRebase {
                    mode: MergeDialogMode::Merge,
                    selected_branch: Some(branch.clone()),
                };
                if let Some(p) = repo_path {
                    self.send_bg(BgCommand::PreviewMerge {
                        repo_path: p,
                        source_branch: branch,
                    });
                }
            }
            ContextMenuAction::RebaseCurrentOnto(branch) => {
                self.merge_preview = None;
                self.merge_filter.clear();
                self.dialog = Dialog::MergeOrRebase {
                    mode: MergeDialogMode::Rebase,
                    selected_branch: Some(branch.clone()),
                };
                if let Some(p) = repo_path {
                    self.send_bg(BgCommand::PreviewRebase {
                        repo_path: p,
                        base_branch: branch,
                    });
                }
            }
            ContextMenuAction::CreateWorktreeForBranch(branch) => {
                self.clear_modal_fields();
                self.modal_field_2.replace_text(branch.clone());
                self.modal_field_3.replace_text(branch.replace('/', "-"));
                self.dialog = Dialog::CreateWorktree {
                    repo_id: self.store.selected_repo_id.clone(),
                    create_new_branch: false,
                };
            }
            ContextMenuAction::OpenRepoInEditor(id) => {
                if let Some(path) = self
                    .store
                    .repositories
                    .iter()
                    .find(|r| r.id == id && !r.missing)
                    .map(|r| r.path.clone())
                {
                    self.open_path_in_editor(&path);
                }
            }
            ContextMenuAction::OpenRepoInShell(id) => {
                if let Some(path) = self
                    .store
                    .repositories
                    .iter()
                    .find(|r| r.id == id && !r.missing)
                    .map(|r| r.path.clone())
                {
                    self.open_path_in_shell(&path);
                }
            }
            ContextMenuAction::RevealRepo(id) => {
                if let Some(r) = self
                    .store
                    .repositories
                    .iter()
                    .find(|r| r.id == id && !r.missing)
                    && let Err(err) = persist::reveal_in_file_manager(&r.path)
                {
                    self.push_toast(format!("Reveal failed: {err}"), true);
                }
            }
            ContextMenuAction::RenameRepoAlias(id) => {
                let current = self
                    .store
                    .repositories
                    .iter()
                    .find(|r| r.id == id)
                    .map(|r| r.display_name().to_string())
                    .unwrap_or_default();
                self.modal_field_1.replace_text(current);
                self.dialog = Dialog::RepoAlias { repo_id: id };
            }
            ContextMenuAction::OpenRepositorySettings(id) => {
                if !self.store.repositories.iter().any(|r| r.id == id) {
                    return;
                }
                if self.store.selected_repo_id.as_ref() != Some(&id) {
                    self.select_repository(id);
                }
                let remote_url = self
                    .selected_repo()
                    .and_then(|r| r.remote_url.clone())
                    .unwrap_or_default();
                let fork_behavior = self
                    .selected_repo()
                    .map(|r| r.fork_behavior)
                    .unwrap_or_default();
                self.modal_field_1.replace_text(remote_url);
                self.modal_field_2
                    .replace_text(self.repo_user_name_cache.clone());
                self.modal_field_3
                    .replace_text(self.repo_user_email_cache.clone());
                self.modal_textarea
                    .replace_text(self.repo_gitignore_cache.clone());
                self.remote_name_input.clear();
                self.remote_url_input.clear();
                self.foldout = Foldout::None;
                if let Some(p) = self.present_repo_path() {
                    self.send_bg(BgCommand::ListRemotes { repo_path: p });
                }
                self.dialog = Dialog::RepositorySettings {
                    tab: RepoSettingsTab::Remote,
                    draft_fork_behavior: fork_behavior,
                };
            }
            ContextMenuAction::NewWorktreeForRepo(id) => {
                self.clear_modal_fields();
                self.dialog = Dialog::CreateWorktree {
                    repo_id: Some(id),
                    create_new_branch: true,
                };
            }
            ContextMenuAction::RemoveRepo(id) => {
                let target = self.store.repositories.iter().find(|r| r.id == id).cloned();
                if let Some(repo) = target {
                    if self.store.prefs.confirm_repo_removal && !repo.missing {
                        self.dialog = Dialog::ConfirmRemoveRepo {
                            repo_id: repo.id.clone(),
                            name: repo.display_name().to_string(),
                        };
                        return;
                    }
                    self.store.repositories.retain(|r| r.id != id);
                    let removed_selected = self.store.selected_repo_id.as_ref() == Some(&id);
                    if removed_selected {
                        self.store.selected_repo_id =
                            self.store.repositories.first().map(|r| r.id.clone());
                        self.active_worktree_path = None;
                        self.reset_repo_scoped_state();
                    }
                    self.save_prefs();
                    if removed_selected {
                        self.request_refresh();
                        self.request_github_metadata();
                    }
                }
            }
            ContextMenuAction::DiscardSelectedLines => {
                if self.viewing_stash {
                    return;
                }
                if let (Some(p), Some(path)) = (repo_path, self.active_change_path.clone())
                    && let Some(file) = self.status.files.iter().find(|f| f.path == path).cloned()
                {
                    let selection = file.selection.clone();
                    if selection.is_none() {
                        return;
                    }
                    let line_count = match &selection {
                        LineSelection::Partial(set) => set.len(),
                        LineSelection::All => self
                            .active_diff
                            .as_ref()
                            .filter(|d| d.path == path)
                            .map(|d| d.diffable_line_indices().len())
                            .unwrap_or(1),
                        LineSelection::None => 0,
                    };
                    if self.store.prefs.confirm_discard_changes {
                        self.pending_discard_selection = Some((file, selection));
                        self.dialog = Dialog::DiscardSelectedLines { path, line_count };
                    } else {
                        self.send_bg(BgCommand::DiscardSelectedLines {
                            repo_path: p,
                            file,
                            selection,
                        });
                    }
                }
            }
            ContextMenuAction::CheckoutPullRequest {
                number,
                head_ref,
                head_sha,
                head_repo_clone_url,
            } => {
                if self.progress.is_some() {
                    return;
                }
                if !self.status.files.is_empty() {
                    self.push_toast("Commit or stash your changes before checking out.", true);
                    return;
                }
                if let Some(p) = repo_path {
                    self.foldout = Foldout::None;
                    self.send_bg(BgCommand::CheckoutPullRequest {
                        repo_path: p,
                        number,
                        head_ref,
                        head_sha,
                        head_repo_clone_url,
                    });
                }
            }
            ContextMenuAction::OpenWorktreeInEditor(path) => {
                self.open_path_in_editor(&path);
            }
            ContextMenuAction::OpenWorktreeInShell(path) => {
                self.open_path_in_shell(&path);
            }
            ContextMenuAction::RevealWorktree(path) => {
                if let Err(err) = persist::reveal_in_file_manager(&path) {
                    self.push_toast(format!("Reveal failed: {err}"), true);
                }
            }
            ContextMenuAction::RenameWorktree(old_path, old_name) => {
                self.modal_field_1.replace_text(old_name.clone());
                self.dialog = Dialog::RenameWorktree { old_path, old_name };
            }
            ContextMenuAction::ToggleLockWorktree(path, lock) => {
                if let Some(p) = repo_path {
                    self.send_bg(BgCommand::ToggleLockWorktree {
                        repo_path: p,
                        path,
                        lock,
                    });
                }
            }
            ContextMenuAction::DeleteWorktree(path, name) => {
                self.dialog = Dialog::DeleteWorktree {
                    path,
                    name,
                    force: false,
                };
            }
            ContextMenuAction::FetchOrigin => {
                if self.progress.is_some() {
                    return;
                }
                if let Some(p) = repo_path
                    && self
                        .try_send_bg(BgCommand::Fetch { repo_path: p })
                        .is_some()
                {
                    self.progress = Some(GitProgress {
                        title: "Fetching origin…".into(),
                        description: String::new(),
                        fraction: None,
                    });
                }
            }
            ContextMenuAction::PullOrigin => {
                if self.progress.is_some() {
                    return;
                }
                if let Some(p) = repo_path
                    && self
                        .try_send_bg(BgCommand::Pull {
                            repo_path: p,
                            rebase: false,
                        })
                        .is_some()
                {
                    self.progress = Some(GitProgress {
                        title: "Pulling origin…".into(),
                        description: String::new(),
                        fraction: None,
                    });
                }
            }
            ContextMenuAction::PullRebaseOrigin => {
                if self.progress.is_some() {
                    return;
                }
                if let Some(p) = repo_path
                    && self
                        .try_send_bg(BgCommand::Pull {
                            repo_path: p,
                            rebase: true,
                        })
                        .is_some()
                {
                    self.progress = Some(GitProgress {
                        title: "Pulling (rebase)…".into(),
                        description: String::new(),
                        fraction: None,
                    });
                }
            }
            ContextMenuAction::ForcePushOrigin => {
                if self.progress.is_some() {
                    return;
                }
                if self.status.is_unborn {
                    self.push_toast("Cannot force push an unborn branch.", true);
                    return;
                }
                let Some(b) = (!self.status.is_detached)
                    .then(|| self.status.current_branch.clone())
                    .flatten()
                else {
                    self.push_toast("Cannot force push from a detached HEAD.", true);
                    return;
                };
                self.dialog = Dialog::ForcePushConfirm { branch: b };
            }
            ContextMenuAction::ViewRepoOnGitHub => {
                if let Some(repo) = self.selected_repo()
                    && let Some(url) = github::web_repo_url_for_host(&repo.host)
                {
                    open_external_url(&url);
                }
            }
            ContextMenuAction::CreateIssueOnGitHub => {
                if let Some(repo) = self.selected_repo() {
                    let is_origin = repo.is_origin();
                    let url = github::web_new_issue_url_for_host(&repo.host);
                    match url {
                        Some(url) => open_external_url(&url),
                        None if is_origin => {
                            self.push_toast(
                                "Origin repositories do not have an issue tracker.",
                                false,
                            );
                        }
                        None => {}
                    }
                }
            }
            ContextMenuAction::OpenCloneDialog => {
                self.foldout = Foldout::None;
                self.modal_field_1.clear();
                self.modal_field_2.replace_text(
                    self.store
                        .prefs
                        .clone_base_dir
                        .to_string_lossy()
                        .to_string(),
                );
                self.clone_filter.clear();
                self.remote_repos.clear();
                self.dialog = Dialog::CloneRepository {
                    tab: CloneTab::GitHubCom,
                    selected_url: None,
                };
                for acc in self.store.accounts.clone() {
                    self.send_bg(BgCommand::FetchRemoteRepos { account: acc });
                }
            }
            ContextMenuAction::OpenCreateRepoDialog => {
                self.foldout = Foldout::None;
                self.modal_field_1.clear();
                self.modal_field_2.clear();
                self.modal_field_3.replace_text(
                    self.store
                        .prefs
                        .clone_base_dir
                        .to_string_lossy()
                        .to_string(),
                );
                self.dialog = Dialog::CreateRepository {
                    init_readme: true,
                    gitignore_idx: 0,
                    license_idx: 0,
                };
            }
            ContextMenuAction::OpenAddLocalDialog => {
                self.foldout = Foldout::None;
                self.modal_field_1.clear();
                self.dialog = Dialog::AddLocalRepository;
            }
            ContextMenuAction::DiscardFiles(paths) => {
                if !paths.is_empty() {
                    self.dialog = Dialog::DiscardChanges {
                        paths,
                        discard_all: false,
                    };
                }
            }
            ContextMenuAction::ViewFileHistory(path) => {
                self.file_history_commits.clear();
                if let Some(p) = repo_path {
                    self.send_bg(BgCommand::LoadFileHistory {
                        repo_path: p,
                        path: path.clone(),
                    });
                }
                self.dialog = Dialog::FileHistory { path };
            }
            ContextMenuAction::RewordCommit(sha) => {
                if let Some(c) = self.commits.iter().find(|c| c.sha == sha).cloned() {
                    self.modal_field_1.replace_text(c.summary);
                    self.modal_textarea.replace_text(c.body);
                    self.dialog = Dialog::RewordCommit {
                        sha: c.sha,
                        short_sha: c.short_sha,
                    };
                }
            }
            ContextMenuAction::DropCommit(sha) => {
                if let Some(c) = self.commits.iter().find(|c| c.sha == sha).cloned() {
                    self.dialog = Dialog::DropCommitConfirm {
                        sha: c.sha,
                        short_sha: c.short_sha,
                        summary: c.summary,
                    };
                }
            }
            ContextMenuAction::FixupCommit {
                source_sha,
                target_sha,
            } => {
                if self.progress.is_some() {
                    return;
                }
                if let Some(p) = repo_path {
                    self.send_bg(BgCommand::FixupCommit {
                        repo_path: p,
                        source_sha,
                        target_sha,
                    });
                }
            }
            ContextMenuAction::PruneWorktrees => {
                if self.progress.is_some() {
                    return;
                }
                if let Some(p) = repo_path {
                    self.send_bg(BgCommand::PruneWorktrees { repo_path: p });
                }
            }
            ContextMenuAction::OpenCreatePrDialog => {
                self.foldout = Foldout::None;
                let base_branch = self
                    .selected_repo()
                    .map(|r| r.default_branch.clone())
                    .unwrap_or_else(|| "main".into());
                let title = self
                    .commits
                    .iter()
                    .find(|c| c.is_unpushed)
                    .or_else(|| self.commits.first())
                    .map(|c| c.summary.clone())
                    .unwrap_or_else(|| self.current_branch_name().replace(['/', '-', '_'], " "));
                let body: String = self
                    .commits
                    .iter()
                    .filter(|c| c.is_unpushed)
                    .take(10)
                    .map(|c| format!("- {}", c.summary))
                    .collect::<Vec<_>>()
                    .join("\n");
                let account_idx = self
                    .account_for_selected_repo()
                    .and_then(|acc| self.store.accounts.iter().position(|a| a.id == acc.id))
                    .unwrap_or(0);
                self.modal_field_1.replace_text(title);
                self.modal_textarea.replace_text(body);
                self.dialog = Dialog::CreatePullRequest {
                    draft: false,
                    base_branch,
                    account_idx,
                    stack_on: None,
                };
            }
            ContextMenuAction::OpenReflog => {
                self.foldout = Foldout::None;
                self.reflog_entries.clear();
                if let Some(p) = repo_path {
                    self.send_bg(BgCommand::LoadReflog { repo_path: p });
                }
                self.dialog = Dialog::Reflog;
            }
            ContextMenuAction::OpenCommandLog => {
                self.foldout = Foldout::None;
                self.diff_options_open = false;
                self.send_bg(BgCommand::LoadCommandLogs);
                self.dialog = Dialog::CommandLog;
            }
            ContextMenuAction::CopyText(text, toast) => {
                self.copy_text(text, toast);
            }
            ContextMenuAction::ResolveConflictWith { path, mode } => {
                if self.progress.is_some() {
                    return;
                }
                if let Some(p) = repo_path {
                    self.send_bg(BgCommand::ResolveConflictWith {
                        repo_path: p,
                        path,
                        mode,
                    });
                }
            }
            ContextMenuAction::OriginSyncMirror => {
                if self.progress.is_some() {
                    return;
                }
                if let Some(p) = repo_path {
                    self.send_bg(BgCommand::OriginSyncMirror {
                        account: self.account_for_selected_repo().cloned(),
                        repo_path: p,
                    });
                }
            }
            ContextMenuAction::OriginPushLocal => {
                if self.progress.is_some() {
                    return;
                }
                if let Some(p) = repo_path {
                    self.send_bg(BgCommand::OriginPushLocal {
                        account: self.account_for_selected_repo().cloned(),
                        repo_path: p,
                    });
                }
            }
            ContextMenuAction::OriginRepoDoctor => {
                if self.progress.is_some() {
                    return;
                }
                if let Some(p) = repo_path {
                    self.send_bg(BgCommand::OriginRepoDoctor {
                        account: self.account_for_selected_repo().cloned(),
                        repo_path: p,
                    });
                }
            }
            ContextMenuAction::OriginStackAction(subcmd) => {
                if self.progress.is_some() {
                    return;
                }
                if let Some(p) = repo_path {
                    self.send_bg(BgCommand::OriginStackAction {
                        account: self.account_for_selected_repo().cloned(),
                        repo_path: p,
                        subcmd: subcmd.to_string(),
                    });
                }
            }
        }
    }

    /// Fetch the available read-only chat models from the local OpenCode service.
    pub fn request_opencode_models(&mut self) {
        if self.fixture_mode || self.loading_opencode_models {
            return;
        }
        self.opencode_models_error = None;
        if self
            .try_send_bg(BgCommand::FetchOpenCodeModels {
                repo_path: self.active_repo_path(),
            })
            .is_some()
        {
            self.loading_opencode_models = true;
        } else {
            self.push_toast("Background worker is unavailable.", true);
        }
    }

    /// Request a stateless, read-only commit message from OpenCode for the currently selected files/lines.
    pub fn trigger_generate_commit_message(&mut self) {
        if self.generating_commit_message || self.selected_file_count() == 0 {
            return;
        }
        self.commit_error = None;
        if self.fixture_mode {
            self.commit_summary
                .replace_text("Highlight inline word diffs in virtual rows".to_string());
            self.commit_description.replace_text(
                "Compute UTF-8 safe word ranges in diff_view and tint added/removed tokens."
                    .to_string(),
            );
            return;
        }
        let Some(repo_path) = self.active_repo_path() else {
            return;
        };
        let model = if self.store.prefs.opencode_model.trim().is_empty() {
            DEFAULT_OPENCODE_MODEL.to_string()
        } else {
            self.store.prefs.opencode_model.clone()
        };
        let snapshot = (
            self.commit_summary.text.clone(),
            self.commit_description.text.clone(),
        );
        if self
            .try_send_bg(BgCommand::GenerateCommitMessage {
                repo_path,
                files: self.status.files.clone(),
                branch: self.current_branch_name().to_string(),
                model,
            })
            .is_some()
        {
            self.commit_msg_snapshot = Some(snapshot);
            self.generating_commit_message = true;
        } else {
            self.push_toast("Background worker is unavailable.", true);
        }
    }

    /// Open the global `⌘K` Command Palette (or toggle it closed if already open).
    pub fn toggle_command_palette(&mut self) {
        self.context_menu = None;
        self.diff_options_open = false;
        self.foldout = Foldout::None;
        if matches!(self.dialog, Dialog::CommandPalette { .. }) {
            self.dialog = Dialog::None;
        } else {
            self.palette_query.clear();
            self.dialog = Dialog::CommandPalette { selected_index: 0 };
        }
    }

    /// Populate rich realistic demo state for headless snapshots and automated visual checks.
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(clippy::single_range_in_vec_init)]
    pub fn load_demo_fixture(&mut self, dark: bool) {
        self.fixture_mode = true;
        self.store.prefs.theme = if dark {
            ThemePreference::Dark
        } else {
            ThemePreference::Light
        };
        self.store.prefs.git_user_name = "Alex Chen".into();
        self.store.prefs.git_user_email = "alex@example.com".into();
        self.repo_user_name_cache = "Alex Chen".into();
        self.repo_user_email_cache = "alex@example.com".into();
        self.repo_settings_loaded = true;
        self.store.accounts = vec![
            GitAccount {
                id: "1".into(),
                login: "alexchen".into(),
                name: "Alex Chen".into(),
                email: "alex@example.com".into(),
                endpoint: "https://api.github.com".into(),
                avatar_url: None,
                token: String::new(),
                is_enterprise: false,
                forge: ForgeKind::GitHub,
            },
            GitAccount {
                id: "origin:user_demo".into(),
                login: "alexchen".into(),
                name: "Alex Chen".into(),
                email: "alex@example.com".into(),
                endpoint: "https://origin.cursor.com".into(),
                avatar_url: None,
                token: String::new(),
                is_enterprise: false,
                forge: ForgeKind::Origin,
            },
        ];
        self.remote_repos = vec![
            RemoteRepoInfo {
                full_name: "R44VC0RP/graft".into(),
                owner: "R44VC0RP".into(),
                name: "graft".into(),
                description: Some("A Git client in the shape of GitHub Desktop.".into()),
                clone_url: "https://github.com/R44VC0RP/graft.git".into(),
                ssh_url: "git@github.com:R44VC0RP/graft.git".into(),
                html_url: "https://github.com/R44VC0RP/graft".into(),
                is_private: false,
                is_fork: false,
                default_branch: "main".into(),
                updated_at: "2026-12-01T09:00:00Z".into(),
                is_enterprise: false,
                account_id: "1".into(),
                forge: ForgeKind::GitHub,
                mirror_status: None,
            },
            RemoteRepoInfo {
                full_name: "alexchen/weekend-project".into(),
                owner: "alexchen".into(),
                name: "weekend-project".into(),
                description: Some("Renames screenshots after what is in them.".into()),
                clone_url: "https://github.com/alexchen/weekend-project.git".into(),
                ssh_url: "git@github.com:alexchen/weekend-project.git".into(),
                html_url: "https://github.com/alexchen/weekend-project".into(),
                is_private: false,
                is_fork: false,
                default_branch: "main".into(),
                updated_at: "2026-12-02T14:00:00Z".into(),
                is_enterprise: false,
                account_id: "1".into(),
                forge: ForgeKind::GitHub,
                mirror_status: None,
            },
            RemoteRepoInfo {
                full_name: "acme/checkout".into(),
                owner: "acme".into(),
                name: "checkout".into(),
                description: Some("Payments and checkout service hosted on Origin.".into()),
                clone_url: "https://origin.cursor.com/acme/checkout.git".into(),
                ssh_url: "git@origin.cursor.com:acme/checkout.git".into(),
                html_url: "https://cursor.com/codebase/acme/checkout".into(),
                is_private: true,
                is_fork: false,
                default_branch: "main".into(),
                updated_at: "2026-12-10T11:30:00Z".into(),
                is_enterprise: false,
                account_id: "origin:user_demo".into(),
                forge: ForgeKind::Origin,
                mirror_status: Some("no-mirror".into()),
            },
            RemoteRepoInfo {
                full_name: "acme/web-mirror".into(),
                owner: "acme".into(),
                name: "web-mirror".into(),
                description: Some("Inbound GitHub mirror tracked on Origin.".into()),
                clone_url: "https://origin.cursor.com/acme/web-mirror.git".into(),
                ssh_url: "git@origin.cursor.com:acme/web-mirror.git".into(),
                html_url: "https://cursor.com/codebase/acme/web-mirror".into(),
                is_private: true,
                is_fork: false,
                default_branch: "main".into(),
                updated_at: "2026-12-12T08:15:00Z".into(),
                is_enterprise: false,
                account_id: "origin:user_demo".into(),
                forge: ForgeKind::Origin,
                mirror_status: Some("inbound".into()),
            },
        ];
        let repo_id = RepoId("R44VC0RP/graft".into());
        self.store.repositories = vec![
            Repository {
                id: repo_id.clone(),
                path: PathBuf::from("/workspace/graft"),
                name: "graft".into(),
                alias: None,
                host: RepoHost::GitHub {
                    owner: "R44VC0RP".into(),
                    name: "graft".into(),
                    enterprise_host: None,
                },
                remote_url: Some("https://github.com/R44VC0RP/graft.git".into()),
                is_private: false,
                is_fork: false,
                parent_full_name: None,
                fork_behavior: ForkBehavior::ContributeToParent,
                default_branch: "main".into(),
                missing: false,
                last_opened_epoch: 1796140800,
                last_fetched_epoch: Some(1796140500),
                cached_dirty: true,
                cached_branch: "feat/virtual-diff-gutter".into(),
                cached_ahead: 2,
                cached_behind: 0,
                origin_mirror_status: None,
            },
            Repository {
                id: RepoId("anomalyco/rune".into()),
                path: PathBuf::from("/workspace/rune"),
                name: "rune".into(),
                alias: None,
                host: RepoHost::GitHub {
                    owner: "R44VC0RP".into(),
                    name: "rune".into(),
                    enterprise_host: None,
                },
                remote_url: Some("https://github.com/anomalyco/rune.git".into()),
                is_private: false,
                is_fork: false,
                parent_full_name: None,
                fork_behavior: ForkBehavior::ContributeToParent,
                default_branch: "dev".into(),
                missing: false,
                last_opened_epoch: 1796130000,
                last_fetched_epoch: Some(1796130000),
                cached_dirty: false,
                cached_branch: "dev".into(),
                cached_ahead: 0,
                cached_behind: 3,
                origin_mirror_status: None,
            },
            Repository {
                id: RepoId("origin:origin.cursor.com/acme/checkout".into()),
                path: PathBuf::from("/workspace/checkout"),
                name: "checkout".into(),
                alias: None,
                host: RepoHost::Origin {
                    owner: "acme".into(),
                    name: "checkout".into(),
                    host: "origin.cursor.com".into(),
                },
                remote_url: Some("https://origin.cursor.com/acme/checkout.git".into()),
                is_private: true,
                is_fork: false,
                parent_full_name: None,
                fork_behavior: ForkBehavior::ContributeToParent,
                default_branch: "main".into(),
                missing: false,
                last_opened_epoch: 1796120000,
                last_fetched_epoch: Some(1796119000),
                cached_dirty: false,
                cached_branch: "main".into(),
                cached_ahead: 1,
                cached_behind: 0,
                origin_mirror_status: Some("no-mirror".into()),
            },
            Repository {
                id: RepoId("local/sandbox".into()),
                path: PathBuf::from("/workspace/sandbox"),
                name: "sandbox".into(),
                alias: None,
                host: RepoHost::Other,
                remote_url: None,
                is_private: true,
                is_fork: false,
                parent_full_name: None,
                fork_behavior: ForkBehavior::ForMyOwnPurposes,
                default_branch: "main".into(),
                missing: false,
                last_opened_epoch: 1796100000,
                last_fetched_epoch: None,
                cached_dirty: true,
                cached_branch: "main".into(),
                cached_ahead: 0,
                cached_behind: 0,
                origin_mirror_status: None,
            },
        ];
        self.store.selected_repo_id = Some(repo_id);

        let mut partial = BTreeSet::new();
        partial.insert(2);
        partial.insert(3);
        partial.insert(4);

        self.status = WorkingTreeStatus {
            current_branch: Some("feat/virtual-diff-gutter".into()),
            head_sha: Some("8f3a12c94b0e12d4567890abcdef1234567890ab".into()),
            is_detached: false,
            is_unborn: false,
            upstream: Some("origin/feat/virtual-diff-gutter".into()),
            ahead_behind: AheadBehind {
                ahead: 2,
                behind: 0,
            },
            repo_path: PathBuf::from("/workspace/graft"),
            operation: RepoOperationState::None,
            has_stash_for_branch: true,
            stashes: vec![
                StashEntry {
                    index: 0,
                    ref_name: "stash@{0}".into(),
                    branch_name: "feat/virtual-diff-gutter".into(),
                    message: "WIP on feat/virtual-diff-gutter: experimental gutter drag".into(),
                    timestamp: 1796138000,
                    files: vec![FileChange {
                        path: "apps/desktop/src/theme.rs".into(),
                        old_path: None,
                        status: FileStatusKind::Modified,
                        staged_status: None,
                        unstaged_status: Some('M'),
                        is_submodule: false,
                        conflict_markers: 0,
                        additions: 14,
                        deletions: 3,
                        selection: LineSelection::All,
                    }],
                    files_loaded: true,
                },
                StashEntry {
                    index: 1,
                    ref_name: "stash@{1}".into(),
                    branch_name: "main".into(),
                    message: "WIP on main: tweak split diff divider contrast".into(),
                    timestamp: 1796115000,
                    files: vec![FileChange {
                        path: "apps/desktop/src/diff_view.rs".into(),
                        old_path: None,
                        status: FileStatusKind::Modified,
                        staged_status: None,
                        unstaged_status: Some('M'),
                        is_submodule: false,
                        conflict_markers: 0,
                        additions: 4,
                        deletions: 2,
                        selection: LineSelection::All,
                    }],
                    files_loaded: true,
                },
            ],
            files: vec![
                FileChange {
                    path: "apps/desktop/src/diff_view.rs".into(),
                    old_path: None,
                    status: FileStatusKind::Modified,
                    staged_status: None,
                    unstaged_status: Some('M'),
                    is_submodule: false,
                    conflict_markers: 0,
                    additions: 24,
                    deletions: 7,
                    selection: LineSelection::Partial(partial),
                },
                FileChange {
                    path: "crates/git-core/src/diff.rs".into(),
                    old_path: None,
                    status: FileStatusKind::Modified,
                    staged_status: Some('M'),
                    unstaged_status: None,
                    is_submodule: false,
                    conflict_markers: 0,
                    additions: 48,
                    deletions: 12,
                    selection: LineSelection::All,
                },
                FileChange {
                    path: "crates/git-core/src/worktree.rs".into(),
                    old_path: None,
                    status: FileStatusKind::Untracked,
                    staged_status: None,
                    unstaged_status: Some('?'),
                    is_submodule: false,
                    conflict_markers: 0,
                    additions: 112,
                    deletions: 0,
                    selection: LineSelection::All,
                },
                FileChange {
                    path: "apps/desktop/src/old_toolbar.rs".into(),
                    old_path: None,
                    status: FileStatusKind::Deleted,
                    staged_status: None,
                    unstaged_status: Some('D'),
                    is_submodule: false,
                    conflict_markers: 0,
                    additions: 0,
                    deletions: 85,
                    selection: LineSelection::All,
                },
                FileChange {
                    path: "apps/desktop/src/foldouts.rs".into(),
                    old_path: Some("apps/desktop/src/popovers.rs".into()),
                    status: FileStatusKind::Renamed,
                    staged_status: Some('R'),
                    unstaged_status: None,
                    is_submodule: false,
                    conflict_markers: 0,
                    additions: 9,
                    deletions: 4,
                    selection: LineSelection::None,
                },
            ],
        };

        self.worktrees = vec![
            WorktreeInfo {
                path: PathBuf::from("/workspace/graft"),
                name: "graft".into(),
                branch: Some("feat/virtual-diff-gutter".into()),
                head_sha: "8f3a12c".into(),
                is_main: true,
                is_bare: false,
                is_detached: false,
                is_locked: false,
                lock_reason: None,
                is_prunable: false,
                missing: false,
            },
            WorktreeInfo {
                path: PathBuf::from("/workspace/graft-hotfix"),
                name: "graft-hotfix".into(),
                branch: Some("fix/windows-crlf".into()),
                head_sha: "4c901de".into(),
                is_main: false,
                is_bare: false,
                is_detached: false,
                is_locked: true,
                lock_reason: Some("release verification".into()),
                is_prunable: false,
                missing: false,
            },
        ];

        self.branches = vec![
            Branch {
                name: "main".into(),
                short_name: "main".into(),
                kind: BranchKind::Local,
                upstream: Some("origin/main".into()),
                tip_sha: "1a2b3c4".into(),
                tip_timestamp: 1796120000,
                tip_author: "Alex Chen".into(),
                is_head: false,
                is_default: true,
                ahead_behind: Some(AheadBehind {
                    ahead: 0,
                    behind: 0,
                }),
            },
            Branch {
                name: "feat/virtual-diff-gutter".into(),
                short_name: "feat/virtual-diff-gutter".into(),
                kind: BranchKind::Local,
                upstream: Some("origin/feat/virtual-diff-gutter".into()),
                tip_sha: "8f3a12c".into(),
                tip_timestamp: 1796140400,
                tip_author: "Alex Chen".into(),
                is_head: true,
                is_default: false,
                ahead_behind: Some(AheadBehind {
                    ahead: 2,
                    behind: 0,
                }),
            },
            Branch {
                name: "fix/windows-crlf".into(),
                short_name: "fix/windows-crlf".into(),
                kind: BranchKind::Local,
                upstream: None,
                tip_sha: "4c901de".into(),
                tip_timestamp: 1796090000,
                tip_author: "Alex Chen".into(),
                is_head: false,
                is_default: false,
                ahead_behind: None,
            },
            Branch {
                name: "origin/feat/image-swipe".into(),
                short_name: "origin/feat/image-swipe".into(),
                kind: BranchKind::Remote,
                upstream: None,
                tip_sha: "9e771aa".into(),
                tip_timestamp: 1796050000,
                tip_author: "Sam Rivera".into(),
                is_head: false,
                is_default: false,
                ahead_behind: None,
            },
        ];

        self.pull_requests = vec![
            PullRequest {
                number: 42,
                title: "Add interactive line- and hunk-level partial staging in virtual diff"
                    .into(),
                body: "Implements click/drag gutter selection and partial patch staging.".into(),
                author_login: "alexchen".into(),
                head_ref: "feat/virtual-diff-gutter".into(),
                head_sha: "8f3a12c94b0e12d4567890abcdef1234567890ab".into(),
                head_repo_clone_url: None,
                base_ref: "main".into(),
                draft: false,
                html_url: "https://github.com/R44VC0RP/graft/pull/42".into(),
                updated_at: "10 minutes ago".into(),
                ci_status: Some(CheckStatus::Success),
                checks: vec![
                    CheckRun {
                        id: 1,
                        name: "cargo clippy & test (macos-arm64)".into(),
                        app_name: "GitHub Actions".into(),
                        status: CheckStatus::Success,
                        conclusion: Some("success".into()),
                        details_url: None,
                        duration_secs: Some(48),
                        workflow_run_id: Some(901),
                        external_id: None,
                        is_rerequestable: false,
                    },
                    CheckRun {
                        id: 2,
                        name: "headless visual diff gate".into(),
                        app_name: "GitHub Actions".into(),
                        status: CheckStatus::Success,
                        conclusion: Some("success".into()),
                        details_url: None,
                        duration_secs: Some(19),
                        workflow_run_id: Some(901),
                        external_id: None,
                        is_rerequestable: false,
                    },
                ],
                stack_parent_number: None,
            },
            PullRequest {
                number: 41,
                title: "Image diff swipe & onion-skin overlay shaders".into(),
                body: "Adds GPU-accelerated image comparison modes.".into(),
                author_login: "samrivera".into(),
                head_ref: "feat/image-swipe".into(),
                head_sha: "9e771aa000000000000000000000000000000001".into(),
                head_repo_clone_url: None,
                base_ref: "main".into(),
                draft: true,
                html_url: "https://github.com/R44VC0RP/graft/pull/41".into(),
                updated_at: "2 hours ago".into(),
                ci_status: Some(CheckStatus::Pending),
                checks: Vec::new(),
                stack_parent_number: None,
            },
        ];

        self.commits = vec![
            Commit {
                sha: "8f3a12c94b0e12d4567890abcdef1234567890ab".into(),
                short_sha: "8f3a12c".into(),
                parent_shas: vec!["7e21bb0011223344556677889900aabbccddeeff".into()],
                summary: "Add word-level intra-line diff highlights in virtual rows".into(),
                body: "Computes exact UTF-8 byte ranges with similar::TextDiff::from_words
so modified tokens highlight smoothly inside syntax-colored lines."
                    .into(),
                author_name: "Alex Chen".into(),
                author_email: "alex@example.com".into(),
                author_timestamp: 1796140400,
                committer_name: "Alex Chen".into(),
                committer_email: "alex@example.com".into(),
                committer_timestamp: 1796140400,
                co_authors: vec![CoAuthor {
                    name: "Sam Rivera".into(),
                    email: "sam@example.com".into(),
                    username: Some("samrivera".into()),
                }],
                tags: vec!["v0.2.0-beta".into()],
                refs: vec!["HEAD -> feat/virtual-diff-gutter".into()],
                is_unpushed: true,
            },
            Commit {
                sha: "7e21bb0011223344556677889900aabbccddeeff".into(),
                short_sha: "7e21bb0".into(),
                parent_shas: vec![
                    "5d10aa0011223344556677889900aabbccddeeff".into(),
                    "9e771aa000000000000000000000000000000001".into(),
                ],
                summary: "Merge branch 'feat/image-swipe' into feat/virtual-diff-gutter".into(),
                body: String::new(),
                author_name: "Alex Chen".into(),
                author_email: "alex@example.com".into(),
                author_timestamp: 1796137000,
                committer_name: "Alex Chen".into(),
                committer_email: "alex@example.com".into(),
                committer_timestamp: 1796137000,
                co_authors: Vec::new(),
                tags: Vec::new(),
                refs: Vec::new(),
                is_unpushed: true,
            },
            Commit {
                sha: "9e771aa000000000000000000000000000000001".into(),
                short_sha: "9e771aa".into(),
                parent_shas: vec!["1a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d".into()],
                summary: "Image diff swipe & onion-skin overlay shaders".into(),
                body: String::new(),
                author_name: "Sam Rivera".into(),
                author_email: "sam@example.com".into(),
                author_timestamp: 1796132000,
                committer_name: "Sam Rivera".into(),
                committer_email: "sam@example.com".into(),
                committer_timestamp: 1796132000,
                co_authors: Vec::new(),
                tags: Vec::new(),
                refs: vec!["origin/feat/image-swipe".into()],
                is_unpushed: false,
            },
            Commit {
                sha: "5d10aa0011223344556677889900aabbccddeeff".into(),
                short_sha: "5d10aa0".into(),
                parent_shas: vec!["1a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d".into()],
                summary: "Wire git worktree list, create, rename and lock in toolbar".into(),
                body: String::new(),
                author_name: "Alex Chen".into(),
                author_email: "alex@example.com".into(),
                author_timestamp: 1796130000,
                committer_name: "Alex Chen".into(),
                committer_email: "alex@example.com".into(),
                committer_timestamp: 1796130000,
                co_authors: Vec::new(),
                tags: Vec::new(),
                refs: vec!["main".into(), "origin/main".into()],
                is_unpushed: false,
            },
            Commit {
                sha: "1a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d".into(),
                short_sha: "1a2b3c4".into(),
                parent_shas: Vec::new(),
                summary: "Initial Rune shell mirroring GitHub Desktop 3.6.3 layout".into(),
                body:
                    "Sets up 50px toolbar, 29px Changes/History tabs, and Primer dark/light themes."
                        .into(),
                author_name: "Alex Chen".into(),
                author_email: "alex@example.com".into(),
                author_timestamp: 1796120000,
                committer_name: "Alex Chen".into(),
                committer_email: "alex@example.com".into(),
                committer_timestamp: 1796120000,
                co_authors: Vec::new(),
                tags: vec!["v0.1.0".into()],
                refs: Vec::new(),
                is_unpushed: false,
            },
        ];
        self.remotes = vec![RemoteInfo {
            name: "origin".into(),
            fetch_url: "https://github.com/R44VC0RP/graft.git".into(),
            push_url: "https://github.com/R44VC0RP/graft.git".into(),
        }];
        self.reflog_entries = vec![
            ReflogEntry {
                selector: "HEAD@{0}".into(),
                sha: self.commits[0].sha.clone(),
                short_sha: "8f3a12c".into(),
                action: "commit".into(),
                message: "Add word-level intra-line diff highlights in virtual rows".into(),
                timestamp: 1796140400,
            },
            ReflogEntry {
                selector: "HEAD@{1}".into(),
                sha: self.commits[1].sha.clone(),
                short_sha: "7e21bb0".into(),
                action: "merge feat/image-swipe".into(),
                message: "Merge made by the 'ort' strategy.".into(),
                timestamp: 1796137000,
            },
            ReflogEntry {
                selector: "HEAD@{2}".into(),
                sha: self.commits[3].sha.clone(),
                short_sha: "5d10aa0".into(),
                action: "checkout".into(),
                message: "moving from main to feat/virtual-diff-gutter".into(),
                timestamp: 1796130100,
            },
        ];
        self.command_logs = vec![
            GitCommandLog {
                id: 3,
                command: "git status --porcelain=v2 -z --branch --untracked-files=all".into(),
                repo_name: "graft".into(),
                exit_code: 0,
                duration_ms: 6,
                stderr: String::new(),
                stdout_preview: "# branch.head feat/virtual-diff-gutter".into(),
                timestamp_epoch: 1796140800,
            },
            GitCommandLog {
                id: 2,
                command: "git diff --no-color --no-ext-diff -U3 -- apps/desktop/src/diff_view.rs"
                    .into(),
                repo_name: "graft".into(),
                exit_code: 0,
                duration_ms: 4,
                stderr: String::new(),
                stdout_preview: "@@ -38,9 +38,12 @@ fn render_diff_row(".into(),
                timestamp_epoch: 1796140799,
            },
            GitCommandLog {
                id: 1,
                command: "git fetch origin --prune".into(),
                repo_name: "graft".into(),
                exit_code: 0,
                duration_ms: 312,
                stderr: String::new(),
                stdout_preview: String::new(),
                timestamp_epoch: 1796140700,
            },
        ];
        self.rebuild_commit_graph();

        self.active_change_path = Some("apps/desktop/src/diff_view.rs".into());
        self.selected_change_paths
            .insert("apps/desktop/src/diff_view.rs".into());
        self.selected_commit_shas = vec![self.commits[0].sha.clone()];
        self.commit_details = Some(CommitDetails {
            commits: vec![self.commits[0].clone()],
            files: self.status.files[0..2].to_vec(),
            total_additions: 72,
            total_deletions: 19,
        });
        self.active_commit_file = Some("apps/desktop/src/diff_view.rs".into());

        let demo_diff = FileDiffData {
            path: "apps/desktop/src/diff_view.rs".into(),
            old_path: None,
            status: FileStatusKind::Modified,
            additions: 6,
            deletions: 3,
            raw_patch: String::new(),
            kind: FileDiffKind::Text {
                max_line_number: 64,
                is_eof_newline_changed: false,
                total_lines: 13,
                hunks: vec![DiffHunk {
                    header: "@@ -38,9 +38,12 @@ fn render_diff_row(".into(),
                    section_heading: "fn render_diff_row(".into(),
                    old_start: 38,
                    old_count: 9,
                    new_start: 38,
                    new_count: 12,
                    can_expand_up: true,
                    can_expand_down: true,
                    lines: vec![
                        DiffLine { kind: DiffLineKind::Context, old_line: Some(38), new_line: Some(38), text: "pub fn render_diff_row(t: &GitTheme, line: &DiffLine, selected: bool) -> El {".into(), no_newline: false, word_highlights: Vec::new(), flat_index: 0 },
                        DiffLine { kind: DiffLineKind::Context, old_line: Some(39), new_line: Some(39), text: "    let bg = match line.kind {".into(), no_newline: false, word_highlights: Vec::new(), flat_index: 1 },
                        DiffLine { kind: DiffLineKind::Removed, old_line: Some(40), new_line: None, text: "        DiffLineKind::Added => t.success_bg,".into(), no_newline: false, word_highlights: Vec::from([31..43]), flat_index: 2 },
                        DiffLine { kind: DiffLineKind::Removed, old_line: Some(41), new_line: None, text: "        DiffLineKind::Removed => t.danger_bg,".into(), no_newline: false, word_highlights: Vec::from([33..44]), flat_index: 3 },
                        DiffLine { kind: DiffLineKind::Added, old_line: None, new_line: Some(40), text: "        DiffLineKind::Added => t.diff_add_bg,".into(), no_newline: false, word_highlights: Vec::from([31..44]), flat_index: 4 },
                        DiffLine { kind: DiffLineKind::Added, old_line: None, new_line: Some(41), text: "        DiffLineKind::Removed => t.diff_del_bg,".into(), no_newline: false, word_highlights: Vec::from([33..46]), flat_index: 5 },
                        DiffLine { kind: DiffLineKind::Added, old_line: None, new_line: Some(42), text: "        DiffLineKind::HunkHeader => t.diff_hunk_bg,".into(), no_newline: false, word_highlights: Vec::new(), flat_index: 6 },
                        DiffLine { kind: DiffLineKind::Context, old_line: Some(42), new_line: Some(43), text: "        DiffLineKind::Context => t.diff_bg,".into(), no_newline: false, word_highlights: Vec::new(), flat_index: 7 },
                        DiffLine { kind: DiffLineKind::Context, old_line: Some(43), new_line: Some(44), text: "    };".into(), no_newline: false, word_highlights: Vec::new(), flat_index: 8 },
                        DiffLine { kind: DiffLineKind::Removed, old_line: Some(44), new_line: None, text: "    row().h(20.0).fill(bg).child(text(&line.text))".into(), no_newline: false, word_highlights: Vec::from([33..50]), flat_index: 9 },
                        DiffLine { kind: DiffLineKind::Added, old_line: None, new_line: Some(45), text: "    let spans = highlight_diff_line(t, &line.text, &line.word_highlights);".into(), no_newline: false, word_highlights: Vec::new(), flat_index: 10 },
                        DiffLine { kind: DiffLineKind::Added, old_line: None, new_line: Some(46), text: "    row().h(DIFF_LINE_HEIGHT).fill(bg).child(rich(&line.text, spans))".into(), no_newline: false, word_highlights: Vec::from([45..69]), flat_index: 11 },
                        DiffLine { kind: DiffLineKind::Context, old_line: Some(45), new_line: Some(47), text: "}".into(), no_newline: false, word_highlights: Vec::new(), flat_index: 12 },
                    ],
                }],
            },
        };
        self.active_diff = Some(demo_diff.clone());
        self.commit_file_diff = Some(demo_diff);
        self.undo_commit = Some(UndoCommitInfo {
            sha: self.commits[0].sha.clone(),
            short_sha: self.commits[0].short_sha.clone(),
            summary: self.commits[0].summary.clone(),
            body: self.commits[0].body.clone(),
            co_authors: self.commits[0].co_authors.clone(),
            timestamp: self.commits[0].author_timestamp,
        });
        self.commit_summary
            .replace_text("Wire interactive partial line staging in gutter");
    }
}

/// Extract a lowercase hostname from a URL or bare host (stripping scheme, userinfo,
/// path/query/fragment, and optional `:port`), returning `None` if empty.
fn extract_host(url_or_host: &str) -> Option<String> {
    let trimmed = url_or_host.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_scheme = match trimmed.split_once("://") {
        Some((_, rest)) => rest,
        None => trimmed,
    };
    let authority = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(without_scheme);
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = if let Some(bracketed) = host_port.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or(host_port)
    };
    let host = host.trim();
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}
