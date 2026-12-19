//! Core domain types for graft.
//! This file is the shared contract for git-core and the Rune desktop UI.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Domain error for all Git, GitHub, and persistence operations.
#[derive(Debug, Error)]
pub enum GitError {
    #[error("git command failed ({code}): {stderr}")]
    CommandFailed {
        args: Vec<String>,
        code: i32,
        stderr: String,
    },
    #[error("git command timed out after {secs}s: {cmd}")]
    Timeout { cmd: String, secs: u64 },
    #[error("not a git repository: {0}")]
    NotARepository(PathBuf),
    #[error("repository path is missing: {0}")]
    MissingRepository(PathBuf),
    #[error("merge or rebase conflict in {count} file(s)")]
    Conflict {
        count: usize,
        files: Vec<ConflictFile>,
    },
    #[error("authentication required for {host}")]
    AuthRequired { host: String },
    #[error("remote rejected push (pull required)")]
    PushRejectedNeedsPull { stderr: String },
    #[error("github api error ({status}): {message}")]
    GitHubApi { status: u16, message: String },
    #[error("origin error: {0}")]
    Origin(String),
    #[error("opencode error: {0}")]
    OpenCode(String),
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    /// In the browser build: what needs the machine (files, processes, the network) and why it
    /// can't happen there.
    #[cfg(target_arch = "wasm32")]
    #[error("{0}")]
    Unavailable(&'static str),
}

pub type Result<T> = std::result::Result<T, GitError>;

/// Stable identifier for a tracked repository.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RepoId(pub String);

/// Which hosting forge an account or repository belongs to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ForgeKind {
    #[default]
    GitHub,
    Origin,
}

impl ForgeKind {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::GitHub => "GitHub",
            Self::Origin => "Origin",
        }
    }
}

/// Where a repository is hosted, used for grouping in the Repository List foldout.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RepoHost {
    GitHub {
        owner: String,
        name: String,
        enterprise_host: Option<String>,
    },
    Origin {
        owner: String,
        name: String,
        host: String,
    },
    Other,
}

impl RepoHost {
    pub fn is_origin(&self) -> bool {
        matches!(self, Self::Origin { .. })
    }

    pub fn forge_name(&self) -> &'static str {
        match self {
            Self::GitHub { .. } => "GitHub",
            Self::Origin { .. } => "Origin",
            Self::Other => "Remote",
        }
    }

    pub fn owner_repo(&self) -> Option<(&str, &str)> {
        match self {
            Self::GitHub { owner, name, .. } | Self::Origin { owner, name, .. } => {
                Some((owner.as_str(), name.as_str()))
            }
            Self::Other => None,
        }
    }
}

/// Fork workflow preference (mirrors GitHub Desktop Repository Settings -> Fork Behavior).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ForkBehavior {
    #[default]
    ContributeToParent,
    ForMyOwnPurposes,
}

/// A local repository entry tracked by the app.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repository {
    pub id: RepoId,
    pub path: PathBuf,
    pub name: String,
    pub alias: Option<String>,
    pub host: RepoHost,
    pub remote_url: Option<String>,
    pub is_private: bool,
    pub is_fork: bool,
    pub parent_full_name: Option<String>,
    pub fork_behavior: ForkBehavior,
    pub default_branch: String,
    pub missing: bool,
    pub last_opened_epoch: i64,
    pub last_fetched_epoch: Option<i64>,
    /// Cached summary indicators for the repository list foldout.
    #[serde(default)]
    pub cached_dirty: bool,
    #[serde(default)]
    pub cached_branch: String,
    #[serde(default)]
    pub cached_ahead: u32,
    #[serde(default)]
    pub cached_behind: u32,
    /// Origin mirror status (`"inbound"`, `"outbound"`, `"no-mirror"`), when hosted on Origin.
    #[serde(default)]
    pub origin_mirror_status: Option<String>,
}

impl Repository {
    pub fn display_name(&self) -> &str {
        self.alias.as_deref().unwrap_or(&self.name)
    }

    pub fn is_origin(&self) -> bool {
        self.host.is_origin()
    }

    pub fn is_origin_inbound_mirror(&self) -> bool {
        self.is_origin() && self.origin_mirror_status.as_deref() == Some("inbound")
    }

    pub fn forge_name(&self) -> &'static str {
        self.host.forge_name()
    }

    pub fn group_name(&self) -> String {
        match &self.host {
            RepoHost::GitHub {
                enterprise_host: Some(h),
                ..
            } => h.clone(),
            RepoHost::GitHub {
                enterprise_host: None,
                ..
            } => "GitHub.com".to_string(),
            RepoHost::Origin { host, .. } if host.eq_ignore_ascii_case("origin.cursor.com") => {
                "Origin".to_string()
            }
            RepoHost::Origin { host, .. } => format!("Origin ({host})"),
            RepoHost::Other => "Other".to_string(),
        }
    }

    pub fn github_owner_repo(&self) -> Option<(&str, &str)> {
        self.host.owner_repo()
    }
}

/// Ahead / behind commit counts against upstream or another ref.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AheadBehind {
    pub ahead: u32,
    pub behind: u32,
}

/// Local or remote branch reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BranchKind {
    Local,
    Remote,
}

/// A Git branch entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Branch {
    pub name: String,
    pub short_name: String,
    pub kind: BranchKind,
    pub upstream: Option<String>,
    pub tip_sha: String,
    pub tip_timestamp: i64,
    pub tip_author: String,
    pub is_head: bool,
    pub is_default: bool,
    pub ahead_behind: Option<AheadBehind>,
}

/// A Git worktree entry (GitHub Desktop 3.5.13+ Worktree dropdown).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeInfo {
    pub path: PathBuf,
    pub name: String,
    pub branch: Option<String>,
    pub head_sha: String,
    pub is_main: bool,
    pub is_bare: bool,
    pub is_detached: bool,
    pub is_locked: bool,
    pub lock_reason: Option<String>,
    pub is_prunable: bool,
    pub missing: bool,
}

/// Active multi-step Git operation detected in `.git/`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RepoOperationState {
    #[default]
    None,
    Merging {
        source_branch: Option<String>,
        conflicts: Vec<ConflictFile>,
    },
    Rebasing {
        onto_branch: Option<String>,
        current_step: u32,
        total_steps: u32,
        conflicts: Vec<ConflictFile>,
    },
    CherryPicking {
        commits_remaining: u32,
        conflicts: Vec<ConflictFile>,
    },
    Reverting {
        conflicts: Vec<ConflictFile>,
    },
    Bisecting,
}

/// A file currently containing merge/rebase conflict markers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictFile {
    pub path: String,
    pub conflict_markers: usize,
    pub our_status: String,
    pub their_status: String,
}

/// Dry-run merge preview computed via `git merge-tree`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeTreePreview {
    pub target_branch: String,
    pub source_branch: String,
    pub commits_to_merge: u32,
    pub conflicting_files: Vec<String>,
    pub is_already_up_to_date: bool,
}

/// Status of a changed file in the working tree or commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FileStatusKind {
    New,
    Modified,
    Deleted,
    Renamed,
    Copied,
    Conflicted,
    Untracked,
}

impl FileStatusKind {
    pub fn short_label(self) -> &'static str {
        match self {
            Self::New | Self::Untracked => "A",
            Self::Modified => "M",
            Self::Deleted => "D",
            Self::Renamed => "R",
            Self::Copied => "C",
            Self::Conflicted => "!",
        }
    }
}

/// Partial staging selection for a single changed file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LineSelection {
    All,
    None,
    /// Indices of selected diff lines (flattened across hunks, only Added/Removed indices).
    Partial(BTreeSet<usize>),
}

impl LineSelection {
    pub fn is_all(&self) -> bool {
        matches!(self, Self::All)
    }

    pub fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }

    pub fn is_line_selected(&self, flat_idx: usize) -> bool {
        match self {
            Self::All => true,
            Self::None => false,
            Self::Partial(set) => set.contains(&flat_idx),
        }
    }

    /// Toggle one diffable line index given total diffable line indices in the file.
    pub fn toggle_line(&mut self, flat_idx: usize, all_diffable: &[usize]) {
        let mut set: BTreeSet<usize> = match self {
            Self::All => all_diffable.iter().copied().collect(),
            Self::None => BTreeSet::new(),
            Self::Partial(s) => s.clone(),
        };
        if set.contains(&flat_idx) {
            set.remove(&flat_idx);
        } else {
            set.insert(flat_idx);
        }
        *self = Self::normalize(set, all_diffable);
    }

    /// Set a contiguous range of diffable line indices to `selected`.
    pub fn set_range(&mut self, indices: &[usize], selected: bool, all_diffable: &[usize]) {
        let mut set: BTreeSet<usize> = match self {
            Self::All => all_diffable.iter().copied().collect(),
            Self::None => BTreeSet::new(),
            Self::Partial(s) => s.clone(),
        };
        for &idx in indices {
            if selected {
                set.insert(idx);
            } else {
                set.remove(&idx);
            }
        }
        *self = Self::normalize(set, all_diffable);
    }

    pub fn normalize(mut set: BTreeSet<usize>, all_diffable: &[usize]) -> Self {
        set.retain(|i| all_diffable.contains(i));
        if set.is_empty() {
            Self::None
        } else if !all_diffable.is_empty() && all_diffable.iter().all(|i| set.contains(i)) {
            Self::All
        } else {
            Self::Partial(set)
        }
    }
}

/// One changed file in the working tree (Changes tab) or in a commit (History tab).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChange {
    pub path: String,
    pub old_path: Option<String>,
    pub status: FileStatusKind,
    pub staged_status: Option<char>,
    pub unstaged_status: Option<char>,
    pub is_submodule: bool,
    pub conflict_markers: usize,
    pub additions: u32,
    pub deletions: u32,
    pub selection: LineSelection,
}

impl FileChange {
    pub fn file_name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }

    pub fn dir_name(&self) -> Option<&str> {
        self.path.rsplit_once('/').map(|(d, _)| d)
    }
}

/// Full working-tree status snapshot returned by `status::read_status`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkingTreeStatus {
    pub current_branch: Option<String>,
    pub head_sha: Option<String>,
    pub is_detached: bool,
    pub is_unborn: bool,
    pub upstream: Option<String>,
    pub ahead_behind: AheadBehind,
    pub files: Vec<FileChange>,
    pub operation: RepoOperationState,
    pub has_stash_for_branch: bool,
    pub stashes: Vec<StashEntry>,
    pub repo_path: PathBuf,
}

/// Kind of line inside a diff hunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DiffLineKind {
    Context,
    Added,
    Removed,
    HunkHeader,
}

/// One line in a parsed text diff.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub old_line: Option<u32>,
    pub new_line: Option<u32>,
    pub text: String,
    pub no_newline: bool,
    /// Intra-line word-diff byte ranges inside `text`.
    pub word_highlights: Vec<Range<usize>>,
    /// Stable flat index inside the file's diff (used for partial line selection).
    pub flat_index: usize,
}

/// One hunk in a parsed text diff.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffHunk {
    pub header: String,
    pub section_heading: String,
    pub old_start: u32,
    pub old_count: u32,
    pub new_start: u32,
    pub new_count: u32,
    pub lines: Vec<DiffLine>,
    /// True if there are hidden context lines immediately above this hunk.
    pub can_expand_up: bool,
    /// True if there are hidden context lines immediately below this hunk.
    pub can_expand_down: bool,
}

/// Image payload for visual image diffing (2-up, Swipe, Onion Skin, Diff).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageBlob {
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub byte_len: u64,
    pub mime: String,
}

/// Submodule diff metadata.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmoduleDiff {
    pub full_path: PathBuf,
    pub old_oid: Option<String>,
    pub new_oid: Option<String>,
    pub has_modified_changes: bool,
    pub has_untracked_changes: bool,
}

/// Structured diff content for one file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileDiffKind {
    Text {
        hunks: Vec<DiffHunk>,
        max_line_number: u32,
        is_eof_newline_changed: bool,
        total_lines: usize,
    },
    Image {
        previous: Option<ImageBlob>,
        current: Option<ImageBlob>,
    },
    Binary {
        old_size: Option<u64>,
        new_size: Option<u64>,
    },
    Submodule(SubmoduleDiff),
    LargeText {
        byte_len: u64,
    },
    Empty,
}

/// Complete parsed diff for one selected file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDiffData {
    pub path: String,
    pub old_path: Option<String>,
    pub status: FileStatusKind,
    pub additions: u32,
    pub deletions: u32,
    pub kind: FileDiffKind,
    pub raw_patch: String,
}

impl FileDiffData {
    pub fn diffable_line_indices(&self) -> Vec<usize> {
        match &self.kind {
            FileDiffKind::Text { hunks, .. } => hunks
                .iter()
                .flat_map(|h| h.lines.iter())
                .filter(|l| matches!(l.kind, DiffLineKind::Added | DiffLineKind::Removed))
                .map(|l| l.flat_index)
                .collect(),
            _ => Vec::new(),
        }
    }
}

/// A Git commit in History.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Commit {
    pub sha: String,
    pub short_sha: String,
    pub parent_shas: Vec<String>,
    pub summary: String,
    pub body: String,
    pub author_name: String,
    pub author_email: String,
    pub author_timestamp: i64,
    pub committer_name: String,
    pub committer_email: String,
    pub committer_timestamp: i64,
    pub co_authors: Vec<CoAuthor>,
    pub tags: Vec<String>,
    /// Branch/HEAD ref decorations parsed from `git log %D` (excluding `tag: `).
    #[serde(default)]
    pub refs: Vec<String>,
    pub is_unpushed: bool,
}

/// Co-author entry parsed from or written to `Co-authored-by:` trailers.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CoAuthor {
    pub name: String,
    pub email: String,
    pub username: Option<String>,
}

/// Detailed view of a selected commit (or multi-commit range) in History.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitDetails {
    pub commits: Vec<Commit>,
    pub files: Vec<FileChange>,
    pub total_additions: u32,
    pub total_deletions: u32,
}

/// A Git stash entry (GitHub Desktop surfaces one stash per branch plus full list).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StashEntry {
    pub index: usize,
    pub ref_name: String,
    pub branch_name: String,
    pub message: String,
    pub timestamp: i64,
    pub files: Vec<FileChange>,
    /// Whether `files` has been lazily fetched via `load_stash_files`.
    #[serde(default)]
    pub files_loaded: bool,
}

/// A Git tag entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagInfo {
    pub name: String,
    pub target_sha: String,
    pub is_annotated: bool,
    pub is_pushed: bool,
}

/// Branch comparison result (History -> Compare to Branch).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchCompare {
    pub base_branch: String,
    pub ahead: Vec<Commit>,
    pub behind: Vec<Commit>,
}

/// Undoable last local commit (drives the Undo Commit animated banner).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoCommitInfo {
    pub sha: String,
    pub short_sha: String,
    pub summary: String,
    pub body: String,
    pub co_authors: Vec<CoAuthor>,
    pub timestamp: i64,
}

/// GitHub account (GitHub.com or GitHub Enterprise).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitAccount {
    pub id: String,
    pub login: String,
    pub name: String,
    pub email: String,
    pub endpoint: String,
    pub avatar_url: Option<String>,
    /// Token kept in memory / keychain; redacted in Debug.
    #[serde(default)]
    pub token: String,
    pub is_enterprise: bool,
    #[serde(default)]
    pub forge: ForgeKind,
}

impl GitAccount {
    pub fn is_origin(&self) -> bool {
        self.forge == ForgeKind::Origin
    }

    pub fn provider_label(&self) -> &'static str {
        if self.is_origin() {
            "Origin"
        } else if self.is_enterprise {
            "Enterprise"
        } else {
            "GitHub.com"
        }
    }
}

impl std::fmt::Debug for GitAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitAccount")
            .field("id", &self.id)
            .field("login", &self.login)
            .field("name", &self.name)
            .field("email", &self.email)
            .field("endpoint", &self.endpoint)
            .field("token", &"<redacted>")
            .field("is_enterprise", &self.is_enterprise)
            .finish()
    }
}

/// Remote repository returned by GitHub API for the Clone dialog.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteRepoInfo {
    pub full_name: String,
    pub owner: String,
    pub name: String,
    pub description: Option<String>,
    pub clone_url: String,
    pub ssh_url: String,
    pub html_url: String,
    pub is_private: bool,
    pub is_fork: bool,
    pub default_branch: String,
    pub updated_at: String,
    #[serde(default)]
    pub is_enterprise: bool,
    #[serde(default)]
    pub account_id: String,
    #[serde(default)]
    pub forge: ForgeKind,
    #[serde(default)]
    pub mirror_status: Option<String>,
}

/// CI check conclusion / status.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CheckStatus {
    Success,
    Failure,
    Pending,
    Neutral,
    Skipped,
    Cancelled,
}

/// A single GitHub Actions / Check Run item.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckRun {
    pub id: u64,
    pub name: String,
    pub app_name: String,
    pub status: CheckStatus,
    pub conclusion: Option<String>,
    pub details_url: Option<String>,
    pub duration_secs: Option<u64>,
    pub workflow_run_id: Option<u64>,
    /// String check-run identifier on Origin (used for `POST .../check-runs/{id}/rerequest`).
    #[serde(default)]
    pub external_id: Option<String>,
    /// Whether this check run can be re-requested individually (Origin).
    #[serde(default)]
    pub is_rerequestable: bool,
}

/// An open Pull Request on GitHub.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequest {
    pub number: u64,
    pub title: String,
    pub body: String,
    pub author_login: String,
    pub head_ref: String,
    pub head_sha: String,
    pub head_repo_clone_url: Option<String>,
    pub base_ref: String,
    pub draft: bool,
    pub html_url: String,
    pub updated_at: String,
    pub ci_status: Option<CheckStatus>,
    pub checks: Vec<CheckRun>,
    /// Parent pull request number when this PR is stacked on Origin.
    #[serde(default)]
    pub stack_parent_number: Option<u64>,
}

/// GitHub Issue / Collaborator item for commit message `#` / `@` autocompletion.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutocompleteItem {
    pub key: String,
    pub label: String,
    pub subtitle: String,
    pub insert_text: String,
    pub is_issue: bool,
}

/// Diff display layout mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DiffLayoutMode {
    #[default]
    Unified,
    Split,
}

/// Image diff comparison mode (mirrors GitHub Desktop 4 modes).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImageDiffMode {
    #[default]
    TwoUp,
    Swipe,
    OnionSkin,
    Difference,
}

/// App theme preference.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemePreference {
    #[default]
    Dark,
    Light,
    System,
}

/// Detected external editor on the host OS.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalEditor {
    pub id: String,
    pub name: String,
    pub command: String,
    pub bundle_id: Option<String>,
}

/// Detected external shell/terminal on the host OS.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalShell {
    pub id: String,
    pub name: String,
    pub command: String,
}

/// Git reset mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResetMode {
    Soft,
    Mixed,
    Hard,
}

/// Per-repository persisted UI preferences.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoUiPrefs {
    pub last_branch: Option<String>,
    pub last_worktree: Option<PathBuf>,
}

fn default_true() -> bool {
    true
}

/// Default OpenCode model used for read-only commit message generation (`provider/model#variant`).
pub const DEFAULT_OPENCODE_MODEL: &str = "opencode/deepseek-v4.1-flash-ultra-fast#low";

fn default_opencode_model() -> String {
    DEFAULT_OPENCODE_MODEL.to_string()
}

/// Global application preferences persisted to disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppPrefs {
    pub theme: ThemePreference,
    pub diff_mode: DiffLayoutMode,
    pub hide_whitespace_changes: bool,
    pub hide_whitespace_history: bool,
    pub show_diff_checkmarks: bool,
    pub prefer_absolute_dates: bool,
    pub confirm_discard_changes: bool,
    pub confirm_discard_changes_permanently: bool,
    pub confirm_force_push: bool,
    pub confirm_undo_commit: bool,
    pub confirm_branch_delete: bool,
    pub confirm_stash_overwrite: bool,
    pub confirm_repo_removal: bool,
    pub background_fetch_enabled: bool,
    pub background_fetch_interval_secs: u64,
    pub selected_editor_id: String,
    pub selected_shell_id: String,
    pub default_branch_name: String,
    pub git_user_name: String,
    pub git_user_email: String,
    pub clone_base_dir: PathBuf,
    pub sidebar_width: u32,
    pub commit_files_width: u32,
    pub repo_prefs: BTreeMap<String, RepoUiPrefs>,
    #[serde(default)]
    pub changes_tree_view: bool,
    #[serde(default)]
    pub history_tree_view: bool,
    #[serde(default)]
    pub history_all_branches: bool,
    #[serde(default = "default_true")]
    pub show_commit_graph: bool,
    #[serde(default)]
    pub diff_wrap_lines: bool,
    #[serde(default)]
    pub window_width: Option<u32>,
    #[serde(default)]
    pub window_height: Option<u32>,
    #[serde(default = "default_opencode_model")]
    pub opencode_model: String,
}

impl Default for AppPrefs {
    fn default() -> Self {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        Self {
            theme: ThemePreference::Dark,
            diff_mode: DiffLayoutMode::Unified,
            hide_whitespace_changes: false,
            hide_whitespace_history: false,
            show_diff_checkmarks: true,
            prefer_absolute_dates: false,
            confirm_discard_changes: true,
            confirm_discard_changes_permanently: true,
            confirm_force_push: true,
            confirm_undo_commit: false,
            confirm_branch_delete: true,
            confirm_stash_overwrite: true,
            confirm_repo_removal: true,
            background_fetch_enabled: true,
            background_fetch_interval_secs: 300,
            selected_editor_id: "cursor".into(),
            selected_shell_id: "terminal".into(),
            default_branch_name: "main".into(),
            git_user_name: String::new(),
            git_user_email: String::new(),
            clone_base_dir: home.join("dev"),
            sidebar_width: 260,
            commit_files_width: 240,
            repo_prefs: BTreeMap::new(),
            changes_tree_view: false,
            history_tree_view: false,
            history_all_branches: false,
            show_commit_graph: true,
            diff_wrap_lines: false,
            window_width: None,
            window_height: None,
            opencode_model: default_opencode_model(),
        }
    }
}

/// Complete persisted app store saved atomically to disk.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PersistedStore {
    pub repositories: Vec<Repository>,
    pub selected_repo_id: Option<RepoId>,
    pub accounts: Vec<GitAccount>,
    pub prefs: AppPrefs,
}

/// Progress update emitted during long-running git operations (fetch, pull, push, clone).
#[derive(Clone, Debug, PartialEq)]
pub struct GitProgress {
    pub title: String,
    pub description: String,
    /// 0.0..=1.0, or None for indeterminate.
    pub fraction: Option<f32>,
}

/// Options for initializing a new repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InitRepoOptions {
    pub path: PathBuf,
    pub name: String,
    pub description: String,
    pub init_readme: bool,
    pub gitignore_template: Option<String>,
    pub license_template: Option<String>,
    pub default_branch: String,
}

/// Options for publishing a local repository to GitHub.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishRepoOptions {
    pub name: String,
    pub description: String,
    pub private: bool,
    pub org: Option<String>,
}

/// Commit options passed to `commit_ops::create_commit`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitRequest {
    pub summary: String,
    pub description: String,
    pub co_authors: Vec<CoAuthor>,
    pub amend: bool,
    pub files: Vec<FileChange>,
}

/// A configured Git remote (fetch and push URLs).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteInfo {
    pub name: String,
    pub fetch_url: String,
    pub push_url: String,
}

/// A Git reflog entry for history inspection and recovery.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReflogEntry {
    pub selector: String,
    pub sha: String,
    pub short_sha: String,
    pub action: String,
    pub message: String,
    pub timestamp: i64,
}

/// Options for creating a pull request (GitHub or Origin).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatePrOptions {
    pub title: String,
    pub body: String,
    pub head: String,
    pub base: String,
    pub draft: bool,
    /// Optional parent pull request number to stack onto (Origin only).
    pub stack_on: Option<u64>,
}

/// Recorded execution of a git command for the Activity / Command Log viewer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitCommandLog {
    pub id: u64,
    pub command: String,
    pub repo_name: String,
    pub exit_code: i32,
    pub duration_ms: u64,
    pub stderr: String,
    pub stdout_preview: String,
    pub timestamp_epoch: i64,
}

/// Resolution strategy for a conflicted working-tree file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictResolution {
    Ours,
    Theirs,
    Both,
    MarkResolved,
}

/// A chat model exposed by the local OpenCode service (`GET /api/model`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCodeModelInfo {
    pub provider_id: String,
    pub model_id: String,
    pub name: String,
    #[serde(default)]
    pub variants: Vec<String>,
}

impl OpenCodeModelInfo {
    /// Canonical `provider/model` identifier without variant.
    pub fn key(&self) -> String {
        format!("{}/{}", self.provider_id, self.model_id)
    }
}

/// Summary and optional body produced by read-only commit message generation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeneratedCommitMessage {
    pub summary: String,
    pub description: String,
}

/// Computed multi-lane graph topology for one commit row in History.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommitGraphRow {
    pub lane: usize,
    pub color: usize,
    pub width_lanes: usize,
    /// Lanes entering the top of the row: `(lane, color)`.
    pub incoming: Vec<(usize, usize)>,
    /// Edges exiting the row downward: `(from_lane, to_lane, color)`.
    pub outgoing: Vec<(usize, usize, usize)>,
    pub is_merge: bool,
}
