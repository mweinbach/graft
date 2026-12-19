//! The demo repositories rune.recipes runs Graft on: `--scene web` (the site's stills) and the
//! browser build, which starts from the same state. Graft's own early history as a small
//! in-memory Git model: real file contents, commits, branches, remote branches, tags, two
//! worktrees, a stash, pull requests and working-tree changes, read the way the Git engine reads
//! a repository on disk. Diffs are written as `git diff` writes them and parsed by the engine's
//! own `git_core::diff::parse_unified_diff`. In the browser, the worker's twin (`web_git.rs`)
//! answers every command from this model and changes it.

use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

use git_core::*;
use similar::{Algorithm, DiffOp, DiffTag};

use crate::state::AppState;

/// A file tree: each path's contents.
pub(crate) type Tree = BTreeMap<String, Rc<str>>;

const MINUTE: i64 = 60;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;

pub(crate) struct Person {
    pub name: &'static str,
    pub email: &'static str,
    pub login: &'static str,
}

pub(crate) const ALEX: Person = Person {
    name: "Alex Chen",
    email: "alex@example.com",
    login: "alexchen",
};
const SAM: Person = Person {
    name: "Sam Rivera",
    email: "sam@example.com",
    login: "samrivera",
};
const PRIYA: Person = Person {
    name: "Priya Natarajan",
    email: "priya@example.com",
    login: "priyan",
};
const JONAS: Person = Person {
    name: "Jonas Weber",
    email: "jonas@example.com",
    login: "jweber",
};

pub(crate) struct DemoCommit {
    pub sha: String,
    pub parents: Vec<String>,
    pub tree: Tree,
    pub summary: String,
    pub body: String,
    pub author: (String, String),
    pub time: i64,
    pub co_authors: Vec<CoAuthor>,
}

/// What a worktree has checked out.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Head {
    Branch(String),
    Detached(String),
}

pub(crate) struct DemoWorktree {
    pub path: PathBuf,
    pub head: Head,
    /// The files on disk, as they are now.
    pub work: Tree,
    /// Locked, with its reason.
    pub lock: Option<Option<String>>,
}

pub(crate) struct DemoStash {
    pub branch: String,
    /// What the stash says it is.
    pub message: String,
    pub time: i64,
    /// The commit the changes were made on, and the working tree they were taken from.
    pub base: String,
    pub tree: Tree,
}

pub(crate) struct DemoRepo {
    pub meta: Repository,
    pub commits: HashMap<String, DemoCommit>,
    /// Local branches and their tips.
    pub branches: BTreeMap<String, String>,
    /// Local branch to its upstream (`origin/…`).
    pub upstreams: BTreeMap<String, String>,
    /// Remote branches (`origin/…`) and their tips.
    pub remotes: BTreeMap<String, String>,
    pub tags: Vec<(String, String)>,
    /// Newest first, as `git stash list` gives them.
    pub stashes: Vec<DemoStash>,
    /// The main worktree first.
    pub worktrees: Vec<DemoWorktree>,
    pub user: (String, String),
    pub pulls: Vec<PullRequest>,
}

/// Every demo repository.
pub(crate) struct Demo {
    pub repos: Vec<DemoRepo>,
}

/// The Changes tab opens with the first two hunks of `diff_view.rs` ticked and the rename left
/// out, so the commit button reads "Commit 4 of 5 files". The message is the third go at deleting
/// old_toolbar.rs; History has the first two.
const SUMMARY: &str = "Wire word highlights, retire old_toolbar.rs";
const DESCRIPTION: &str = "The visual diff gate has its own copy now. I checked. Twice.";

/// What rune.recipes shows: Graft on its own repository, on a feature branch with work in
/// progress, the appearance following the system's (`dark`). Its stills are
/// `docs/still-dark.png` and `docs/still-light.png`; the browser build starts from the same state
/// and keeps the returned model for its worker (`web.rs`).
pub fn web(s: &mut AppState, dark: bool) -> Demo {
    let demo = Demo::new(jiff::Timestamp::now().as_second());
    // No worker here: a headless render never asks for one. The browser attaches its own.
    s.fixture_mode = true;
    s.system_dark = dark;
    s.store = demo.store();
    s.sidebar_width = s.store.prefs.sidebar_width as f32;
    s.commit_files_width = s.store.prefs.commit_files_width as f32;
    s.editors = editors();
    s.shells = shells();
    s.remote_repos = remote_repos();
    s.autocomplete_items = autocomplete();

    let repo = &demo.repos[0];
    let status = repo.status(0);
    s.branches = repo.branch_list(0);
    s.worktrees = repo.worktree_infos();
    s.commits = repo.log(repo.head_sha(0).as_deref(), &repo.unpushed(0));
    s.tags = repo.tag_infos();
    s.pull_requests = repo.pulls.clone();
    s.repo_gitignore_cache = repo.worktrees[0]
        .work
        .get(".gitignore")
        .map(|c| c.to_string())
        .unwrap_or_default();
    s.repo_user_name_cache = repo.user.0.clone();
    s.repo_user_email_cache = repo.user.1.clone();
    s.repo_settings_loaded = true;
    s.status = status;

    // Changes: diff_view.rs open, its first two hunks ticked; the rename left out.
    if let Some(file) = s.status.files.first().cloned() {
        let diff = repo.working_diff(0, &file, false, 3);
        if let FileDiffKind::Text { hunks, .. } = &diff.kind {
            let ticked: BTreeSet<usize> = hunks
                .iter()
                .take(2)
                .flat_map(|hunk| hunk.lines.iter())
                .filter(|line| matches!(line.kind, DiffLineKind::Added | DiffLineKind::Removed))
                .map(|line| line.flat_index)
                .collect();
            s.status.files[0].selection =
                LineSelection::normalize(ticked, &diff.diffable_line_indices());
        }
        s.active_change_path = Some(file.path.clone());
        s.selected_change_paths.insert(file.path);
        s.active_diff = Some(diff);
    }
    for file in &mut s.status.files {
        if file.status == FileStatusKind::Renamed {
            file.selection = LineSelection::None;
        }
    }
    s.commit_summary.replace_text(SUMMARY);
    s.commit_description.replace_text(DESCRIPTION);

    // History: the newest commit and its first file, as a click on it shows them.
    if let Some(commit) = s.commits.first().cloned() {
        let shas = vec![commit.sha.clone()];
        let details = repo.commit_details(0, &shas);
        if let Some(file) = details.files.first().cloned() {
            s.commit_file_diff = Some(repo.commit_file_diff(&shas, &file, false, 3));
            s.active_commit_file = Some(file.path);
        }
        s.selected_commit_shas = shas;
        s.commit_details = Some(details);
    }
    if let Some(url) = &repo.meta.remote_url {
        s.remotes = vec![RemoteInfo {
            name: "origin".into(),
            fetch_url: url.clone(),
            push_url: url.clone(),
        }];
    }
    s.rebuild_commit_graph();
    demo
}

impl Demo {
    pub fn new(now: i64) -> Self {
        Self {
            repos: vec![
                graft(now),
                weekend_project(now),
                dotfiles(now),
                rebase_practice(now),
            ],
        }
    }

    /// The app's store as a person who has used Graft for a while has it.
    pub fn store(&self) -> PersistedStore {
        let mut store = PersistedStore {
            repositories: self.repos.iter().map(DemoRepo::summary).collect(),
            selected_repo_id: Some(self.repos[0].meta.id.clone()),
            accounts: vec![account()],
            prefs: AppPrefs::default(),
        };
        let prefs = &mut store.prefs;
        prefs.theme = ThemePreference::System;
        prefs.git_user_name = ALEX.name.into();
        prefs.git_user_email = ALEX.email.into();
        prefs.selected_editor_id = "vscode".into();
        prefs.selected_shell_id = "terminal".into();
        prefs.clone_base_dir = PathBuf::from("/Users/alex/dev");
        store
    }
}

impl DemoRepo {
    pub fn new(meta: Repository, user: &Person) -> Self {
        Self {
            meta,
            commits: HashMap::new(),
            branches: BTreeMap::new(),
            upstreams: BTreeMap::new(),
            remotes: BTreeMap::new(),
            tags: Vec::new(),
            stashes: Vec::new(),
            worktrees: Vec::new(),
            user: (user.name.into(), user.email.into()),
            pulls: Vec::new(),
        }
    }

    /// The repository as the list foldout shows it: its main worktree's branch and state.
    pub fn summary(&self) -> Repository {
        let mut meta = self.meta.clone();
        let status = self.status(0);
        meta.cached_dirty = !status.files.is_empty();
        meta.cached_branch = status.current_branch.unwrap_or_default();
        meta.cached_ahead = status.ahead_behind.ahead;
        meta.cached_behind = status.ahead_behind.behind;
        meta
    }

    pub fn head_sha(&self, wt: usize) -> Option<String> {
        match &self.worktrees.get(wt)?.head {
            Head::Branch(name) => self.branches.get(name).cloned(),
            Head::Detached(sha) => Some(sha.clone()),
        }
    }

    pub fn tree_at(&self, sha: Option<&str>) -> Tree {
        sha.and_then(|sha| self.commits.get(sha))
            .map(|commit| commit.tree.clone())
            .unwrap_or_default()
    }

    /// `sha` and every commit it descends from.
    pub fn ancestors(&self, sha: &str) -> HashSet<String> {
        let mut seen = HashSet::new();
        let mut stack = vec![sha.to_string()];
        while let Some(sha) = stack.pop() {
            if let Some(commit) = self.commits.get(&sha)
                && seen.insert(sha)
            {
                stack.extend(commit.parents.iter().cloned());
            }
        }
        seen
    }

    /// Commits in `a` and not in `b` (ahead), and the reverse (behind).
    pub fn ahead_behind(&self, a: &str, b: &str) -> AheadBehind {
        let (a, b) = (self.ancestors(a), self.ancestors(b));
        AheadBehind {
            ahead: a.difference(&b).count() as u32,
            behind: b.difference(&a).count() as u32,
        }
    }

    /// Orders commits in `nodes` topologically so parents always appear after their children,
    /// picking the ready commit with the highest `(time, sha)` at each step.
    fn topo_order(&self, nodes: &HashSet<String>) -> Vec<&DemoCommit> {
        let mut child_count: HashMap<&str, usize> = HashMap::with_capacity(nodes.len());
        for sha in nodes {
            if let Some(commit) = self.commits.get(sha) {
                child_count.insert(commit.sha.as_str(), 0);
            }
        }
        for sha in nodes {
            let Some(commit) = self.commits.get(sha) else {
                continue;
            };
            for parent in &commit.parents {
                if let Some(count) = child_count.get_mut(parent.as_str()) {
                    *count += 1;
                }
            }
        }
        let mut ready: BinaryHeap<(i64, &str)> = child_count
            .iter()
            .filter(|&(_, &count)| count == 0)
            .map(|(&sha, _)| (self.commits[sha].time, sha))
            .collect();
        let mut ordered = Vec::with_capacity(child_count.len());
        while let Some((_, sha)) = ready.pop() {
            let commit = &self.commits[sha];
            ordered.push(commit);
            for parent in &commit.parents {
                if let Some(count) = child_count.get_mut(parent.as_str()) {
                    *count -= 1;
                    if *count == 0 {
                        let parent = &self.commits[parent.as_str()];
                        ready.push((parent.time, parent.sha.as_str()));
                    }
                }
            }
        }
        if ordered.len() < child_count.len() {
            let mut remaining: Vec<&DemoCommit> = child_count
                .into_iter()
                .filter(|&(_, count)| count > 0)
                .map(|(sha, _)| &self.commits[sha])
                .collect();
            remaining.sort_by(|a, b| b.time.cmp(&a.time).then_with(|| b.sha.cmp(&a.sha)));
            ordered.extend(remaining);
        }
        ordered
    }

    /// The commits reachable from `head`, topologically ordered (children before parents), as
    /// History lists them.
    pub fn log(&self, head: Option<&str>, unpushed: &HashSet<String>) -> Vec<Commit> {
        let Some(head) = head else { return Vec::new() };
        let reachable = self.ancestors(head);
        self.topo_order(&reachable)
            .into_iter()
            .map(|commit| self.commit(commit, unpushed))
            .collect()
    }

    /// Commits on worktree `wt`'s branch that its upstream doesn't have (`@{u}..HEAD`): none
    /// without an upstream or on a detached HEAD.
    pub fn unpushed(&self, wt: usize) -> HashSet<String> {
        let (Some(head), Head::Branch(name)) = (self.head_sha(wt), &self.worktrees[wt].head) else {
            return HashSet::new();
        };
        match self
            .upstreams
            .get(name)
            .and_then(|upstream| self.remotes.get(upstream))
        {
            Some(tip) => {
                let pushed = self.ancestors(tip);
                self.ancestors(&head)
                    .into_iter()
                    .filter(|sha| !pushed.contains(sha))
                    .collect()
            }
            None => HashSet::new(),
        }
    }

    pub fn commit(&self, commit: &DemoCommit, unpushed: &HashSet<String>) -> Commit {
        Commit {
            sha: commit.sha.clone(),
            short_sha: commit.sha[..7].to_string(),
            parent_shas: commit.parents.clone(),
            summary: commit.summary.clone(),
            body: commit.body.clone(),
            author_name: commit.author.0.clone(),
            author_email: commit.author.1.clone(),
            author_timestamp: commit.time,
            committer_name: commit.author.0.clone(),
            committer_email: commit.author.1.clone(),
            committer_timestamp: commit.time,
            co_authors: commit.co_authors.clone(),
            tags: self
                .tags
                .iter()
                .filter(|(_, sha)| *sha == commit.sha)
                .map(|(name, _)| name.clone())
                .collect(),
            refs: {
                let mut r = Vec::new();
                for (name, tip) in &self.branches {
                    if tip == &commit.sha {
                        r.push(name.clone());
                    }
                }
                for (name, tip) in &self.remotes {
                    if tip == &commit.sha {
                        r.push(name.clone());
                    }
                }
                r
            },
            is_unpushed: unpushed.contains(&commit.sha),
        }
    }

    /// `git status` for worktree `wt`.
    pub fn status(&self, wt: usize) -> WorkingTreeStatus {
        let worktree = &self.worktrees[wt];
        let head = self.head_sha(wt);
        let branch = match &worktree.head {
            Head::Branch(name) => Some(name.clone()),
            Head::Detached(_) => None,
        };
        let upstream = branch
            .as_ref()
            .and_then(|name| self.upstreams.get(name))
            .cloned();
        let ahead_behind = match (&head, upstream.as_ref().and_then(|u| self.remotes.get(u))) {
            (Some(head), Some(tip)) => self.ahead_behind(head, tip),
            _ => AheadBehind::default(),
        };
        let mut files = changes(&self.tree_at(head.as_deref()), &worktree.work);
        for file in &mut files {
            let (staged, unstaged) = match file.status {
                FileStatusKind::New | FileStatusKind::Untracked => (None, Some('?')),
                FileStatusKind::Deleted => (None, Some('D')),
                FileStatusKind::Renamed => (Some('R'), None),
                _ => (None, Some('M')),
            };
            if file.status == FileStatusKind::New {
                file.status = FileStatusKind::Untracked;
            }
            file.staged_status = staged;
            file.unstaged_status = unstaged;
        }
        let stashes = self.stash_entries();
        WorkingTreeStatus {
            has_stash_for_branch: branch
                .as_ref()
                .is_some_and(|b| stashes.iter().any(|s| &s.branch_name == b)),
            current_branch: branch,
            is_detached: matches!(worktree.head, Head::Detached(_)),
            is_unborn: head.is_none(),
            head_sha: head,
            upstream,
            ahead_behind,
            files,
            operation: RepoOperationState::None,
            stashes,
            repo_path: worktree.path.clone(),
        }
    }

    /// Local and remote branches, most recently committed first, as `git for-each-ref` sorts them,
    /// seen from worktree `wt` (its branch is the current one).
    pub fn branch_list(&self, wt: usize) -> Vec<Branch> {
        let current = match self.worktrees.get(wt).map(|w| &w.head) {
            Some(Head::Branch(name)) => Some(name.as_str()),
            _ => None,
        };
        let default = self.meta.default_branch.as_str();
        let mut list = Vec::new();
        for (name, tip) in &self.branches {
            let upstream = self.upstreams.get(name).cloned();
            let ahead_behind = upstream
                .as_ref()
                .and_then(|u| self.remotes.get(u))
                .map(|remote| self.ahead_behind(tip, remote));
            list.push(self.branch(
                name,
                name,
                BranchKind::Local,
                upstream,
                tip,
                current == Some(name.as_str()),
                name == default,
                ahead_behind,
            ));
        }
        for (name, tip) in &self.remotes {
            let short = name
                .split_once('/')
                .map_or(name.as_str(), |(_, short)| short);
            list.push(self.branch(
                name,
                short,
                BranchKind::Remote,
                None,
                tip,
                false,
                short == default,
                None,
            ));
        }
        list.sort_by(|a, b| {
            b.tip_timestamp
                .cmp(&a.tip_timestamp)
                .then_with(|| a.name.cmp(&b.name))
        });
        list
    }

    #[allow(clippy::too_many_arguments)]
    fn branch(
        &self,
        name: &str,
        short: &str,
        kind: BranchKind,
        upstream: Option<String>,
        tip: &str,
        is_head: bool,
        is_default: bool,
        ahead_behind: Option<AheadBehind>,
    ) -> Branch {
        let commit = self.commits.get(tip);
        Branch {
            name: name.into(),
            short_name: short.into(),
            kind,
            upstream,
            tip_sha: tip[..7].to_string(),
            tip_timestamp: commit.map_or(0, |c| c.time),
            tip_author: commit.map(|c| c.author.0.clone()).unwrap_or_default(),
            is_head,
            is_default,
            ahead_behind,
        }
    }

    pub fn worktree_infos(&self) -> Vec<WorktreeInfo> {
        self.worktrees
            .iter()
            .enumerate()
            .map(|(i, w)| WorktreeInfo {
                name: w
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                path: w.path.clone(),
                branch: match &w.head {
                    Head::Branch(name) => Some(name.clone()),
                    Head::Detached(_) => None,
                },
                head_sha: self.head_sha(i).unwrap_or_default(),
                is_main: i == 0,
                is_bare: false,
                is_detached: matches!(w.head, Head::Detached(_)),
                is_locked: w.lock.is_some(),
                lock_reason: w.lock.clone().flatten(),
                is_prunable: false,
                missing: false,
            })
            .collect()
    }

    pub fn tag_infos(&self) -> Vec<TagInfo> {
        let pushed: HashSet<String> = self
            .remotes
            .values()
            .flat_map(|tip| self.ancestors(tip))
            .collect();
        let mut tags: Vec<TagInfo> = self
            .tags
            .iter()
            .map(|(name, sha)| TagInfo {
                name: name.clone(),
                target_sha: sha.clone(),
                is_annotated: false,
                is_pushed: pushed.contains(sha),
            })
            .collect();
        tags.reverse();
        tags
    }

    pub fn stash_entries(&self) -> Vec<StashEntry> {
        self.stashes
            .iter()
            .enumerate()
            .map(|(index, stash)| StashEntry {
                index,
                ref_name: format!("stash@{{{index}}}"),
                branch_name: stash.branch.clone(),
                message: stash.message.clone(),
                timestamp: stash.time,
                files: changes(&self.tree_at(Some(&stash.base)), &stash.tree),
                files_loaded: true,
            })
            .collect()
    }

    /// The Changes tab's diff of `file` in worktree `wt`.
    pub fn working_diff(
        &self,
        wt: usize,
        file: &FileChange,
        hide_whitespace: bool,
        context: u32,
    ) -> FileDiffData {
        let head = self.tree_at(self.head_sha(wt).as_deref());
        let old_path = file.old_path.as_deref().unwrap_or(&file.path);
        let old = head.get(old_path).map(|c| c.as_ref()).unwrap_or("");
        let new = self.worktrees[wt]
            .work
            .get(&file.path)
            .map(|c| c.as_ref())
            .unwrap_or("");
        text_diff(file, old, new, hide_whitespace, context)
    }

    /// The trees a History selection compares: the oldest commit's parent and the newest commit.
    pub fn range_trees(&self, shas: &[String]) -> (Tree, Tree) {
        let selected: HashSet<&str> = shas
            .iter()
            .map(String::as_str)
            .filter(|sha| self.commits.contains_key(*sha))
            .collect();
        let Some(&only) = selected.iter().next() else {
            return (Tree::new(), Tree::new());
        };
        if selected.len() == 1 {
            let commit = &self.commits[only];
            return (
                self.tree_at(commit.parents.first().map(String::as_str)),
                commit.tree.clone(),
            );
        }
        let mut reachable = HashSet::new();
        let mut stack: Vec<String> = selected.iter().map(|&sha| sha.to_string()).collect();
        while let Some(sha) = stack.pop() {
            if let Some(commit) = self.commits.get(&sha)
                && reachable.insert(sha)
            {
                stack.extend(commit.parents.iter().cloned());
            }
        }
        let mut picked: Vec<&DemoCommit> = self
            .topo_order(&reachable)
            .into_iter()
            .filter(|commit| selected.contains(commit.sha.as_str()))
            .collect();
        picked.reverse();
        let (Some(oldest), Some(newest)) = (picked.first(), picked.last()) else {
            return (Tree::new(), Tree::new());
        };
        (
            self.tree_at(oldest.parents.first().map(String::as_str)),
            newest.tree.clone(),
        )
    }

    pub fn commit_details(&self, wt: usize, shas: &[String]) -> CommitDetails {
        let unpushed = self.unpushed(wt);
        let mut commits: Vec<Commit> = shas
            .iter()
            .filter_map(|sha| self.commits.get(sha))
            .map(|c| self.commit(c, &unpushed))
            .collect();
        commits.sort_by_key(|commit| std::cmp::Reverse(commit.author_timestamp));
        let (old, new) = self.range_trees(shas);
        let files = changes(&old, &new);
        CommitDetails {
            total_additions: files.iter().map(|f| f.additions).sum(),
            total_deletions: files.iter().map(|f| f.deletions).sum(),
            commits,
            files,
        }
    }

    pub fn commit_file_diff(
        &self,
        shas: &[String],
        file: &FileChange,
        hide_whitespace: bool,
        context: u32,
    ) -> FileDiffData {
        let (old, new) = self.range_trees(shas);
        let old_text = old
            .get(file.old_path.as_deref().unwrap_or(&file.path))
            .map(|c| c.as_ref())
            .unwrap_or("");
        let new_text = new.get(&file.path).map(|c| c.as_ref()).unwrap_or("");
        text_diff(file, old_text, new_text, hide_whitespace, context)
    }
}

/// The files that differ from `old` to `new`, sorted by path, with renames paired up as git's
/// rename detection pairs them (a deleted and an added file at least half the same).
pub(crate) fn changes(old: &Tree, new: &Tree) -> Vec<FileChange> {
    let mut files = Vec::new();
    let mut added: Vec<&String> = Vec::new();
    let mut deleted: Vec<&String> = Vec::new();
    for (path, content) in new {
        match old.get(path) {
            Some(before) if before == content => {}
            Some(before) => files.push(file_change(
                path,
                None,
                FileStatusKind::Modified,
                before,
                content,
            )),
            None => added.push(path),
        }
    }
    for path in old.keys() {
        if !new.contains_key(path) {
            deleted.push(path);
        }
    }
    for path in added {
        let content = &new[path];
        let renamed_from = deleted.iter().position(|from| {
            similar::TextDiff::from_lines(old[*from].as_ref(), content.as_ref()).ratio() >= 0.5
        });
        match renamed_from {
            Some(index) => {
                let from = deleted.remove(index);
                files.push(file_change(
                    path,
                    Some(from.clone()),
                    FileStatusKind::Renamed,
                    &old[from],
                    content,
                ));
            }
            None => files.push(file_change(path, None, FileStatusKind::New, "", content)),
        }
    }
    for path in deleted {
        files.push(file_change(
            path,
            None,
            FileStatusKind::Deleted,
            &old[path],
            "",
        ));
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files
}

fn file_change(
    path: &str,
    old_path: Option<String>,
    status: FileStatusKind,
    old: &str,
    new: &str,
) -> FileChange {
    let (additions, deletions) = line_counts(old, new);
    FileChange {
        path: path.to_string(),
        old_path,
        status,
        staged_status: None,
        unstaged_status: None,
        is_submodule: false,
        conflict_markers: 0,
        additions,
        deletions,
        selection: LineSelection::All,
    }
}

fn line_counts(old: &str, new: &str) -> (u32, u32) {
    let (a, b): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let mut counts = (0, 0);
    for op in similar::capture_diff_slices(Algorithm::Myers, &a, &b) {
        let (_, old_range, new_range) = op.as_tag_tuple();
        if op.tag() != DiffTag::Equal {
            counts.0 += new_range.len() as u32;
            counts.1 += old_range.len() as u32;
        }
    }
    counts
}

/// `file`'s diff from `old` to `new` as `git diff --unified=<context>` (with `-w` when whitespace
/// is hidden) writes it, parsed by the engine.
pub(crate) fn text_diff(
    file: &FileChange,
    old: &str,
    new: &str,
    hide_whitespace: bool,
    context: u32,
) -> FileDiffData {
    let patch = unified(
        &file.path,
        file.old_path.as_deref(),
        old,
        new,
        hide_whitespace,
        context as usize,
    );
    diff::parse_unified_diff(&patch, &file.path, file.old_path.clone(), file.status)
}

fn unified(
    path: &str,
    old_path: Option<&str>,
    old: &str,
    new: &str,
    hide_whitespace: bool,
    context: usize,
) -> String {
    let (a, b): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let key = |line: &&str| -> String {
        if hide_whitespace {
            line.chars().filter(|c| !c.is_whitespace()).collect()
        } else {
            line.to_string()
        }
    };
    let (ka, kb): (Vec<String>, Vec<String>) =
        (a.iter().map(key).collect(), b.iter().map(key).collect());
    let ops = similar::capture_diff_slices(Algorithm::Myers, &ka, &kb);
    let from = old_path.unwrap_or(path);
    let mut patch = format!("diff --git a/{from} b/{path}\n--- a/{from}\n+++ b/{path}\n");
    for group in similar::group_diff_ops(ops, context) {
        let (Some(first), Some(last)) = (group.first(), group.last()) else {
            continue;
        };
        let (old_start, new_start) = (first.old_range().start, first.new_range().start);
        let (old_len, new_len) = (
            last.old_range().end - old_start,
            last.new_range().end - new_start,
        );
        patch.push_str(&format!(
            "@@ -{} +{} @@",
            hunk_range(old_start, old_len),
            hunk_range(new_start, new_len)
        ));
        if let Some(heading) = a[..old_start.min(a.len())]
            .iter()
            .rev()
            .find(|line| line.starts_with(|c: char| c.is_alphabetic() || c == '_' || c == '$'))
        {
            patch.push(' ');
            patch.extend(heading.chars().take(80));
        }
        patch.push('\n');
        for op in &group {
            write_op(&mut patch, op, &a, &b);
        }
    }
    patch
}

fn write_op(patch: &mut String, op: &DiffOp, a: &[&str], b: &[&str]) {
    let (tag, old_range, new_range) = op.as_tag_tuple();
    let mut push = |marker: char, line: &str| {
        patch.push(marker);
        patch.push_str(line);
        patch.push('\n');
    };
    match tag {
        // Equal under `-w` can still differ in whitespace: git shows the new side.
        DiffTag::Equal => new_range.for_each(|i| push(' ', b[i])),
        DiffTag::Delete => old_range.for_each(|i| push('-', a[i])),
        DiffTag::Insert => new_range.for_each(|i| push('+', b[i])),
        DiffTag::Replace => {
            old_range.for_each(|i| push('-', a[i]));
            new_range.for_each(|i| push('+', b[i]));
        }
    }
}

/// A hunk header's range: `start,count`, 1-based, with git's shorthands for one line and none.
fn hunk_range(start: usize, len: usize) -> String {
    match len {
        0 => format!("{start},0"),
        1 => format!("{}", start + 1),
        _ => format!("{},{len}", start + 1),
    }
}

/// A stable, git-looking SHA for a demo commit.
pub(crate) fn demo_sha(seed: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut out = String::with_capacity(48);
    for round in 0u8..3 {
        for byte in seed.bytes().chain([round]) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        out.push_str(&format!("{hash:016x}"));
    }
    out.truncate(40);
    out
}

/// A change to a file tree, as a commit or the working tree makes it.
enum Op {
    Add(&'static str, &'static str),
    /// Each `(from, to)` replaces the one place `from` appears.
    Edit(&'static str, &'static [(&'static str, &'static str)]),
    Delete(&'static str),
    Rename(
        &'static str,
        &'static str,
        &'static [(&'static str, &'static str)],
    ),
}

fn apply(tree: &mut Tree, ops: &[Op]) {
    let edit = |content: &str, edits: &[(&str, &str)]| -> Rc<str> {
        let mut content = content.to_string();
        for (from, to) in edits {
            debug_assert_eq!(
                content.matches(from).count(),
                1,
                "demo edit anchor {from:?}"
            );
            content = content.replacen(from, to, 1);
        }
        content.into()
    };
    for op in ops {
        match op {
            Op::Add(path, content) => {
                tree.insert(path.to_string(), (*content).into());
            }
            Op::Edit(path, edits) => {
                let content = tree.get(*path).map(|c| edit(c, edits));
                debug_assert!(content.is_some(), "demo edit of a missing file {path}");
                if let Some(content) = content {
                    tree.insert(path.to_string(), content);
                }
            }
            Op::Delete(path) => {
                tree.remove(*path);
            }
            Op::Rename(from, to, edits) => {
                if let Some(content) = tree.remove(*from) {
                    tree.insert(to.to_string(), edit(&content, edits));
                }
            }
        }
    }
}

impl DemoRepo {
    /// Commit `ops` on `parent`, `ago` seconds before `now`; returns the new commit's SHA.
    #[allow(clippy::too_many_arguments)]
    fn commit_ops(
        &mut self,
        now: i64,
        parent: Option<&str>,
        ops: &[Op],
        summary: &str,
        body: &str,
        author: &Person,
        ago: i64,
        co_authors: &[&Person],
    ) -> String {
        let mut tree = self.tree_at(parent);
        apply(&mut tree, ops);
        let sha = demo_sha(&format!(
            "{}\n{summary}\n{}",
            parent.unwrap_or(""),
            author.email
        ));
        self.commits.insert(
            sha.clone(),
            DemoCommit {
                sha: sha.clone(),
                parents: parent.map(|p| vec![p.to_string()]).unwrap_or_default(),
                tree,
                summary: summary.into(),
                body: body.into(),
                author: (author.name.into(), author.email.into()),
                time: now - ago,
                co_authors: co_authors
                    .iter()
                    .map(|p| CoAuthor {
                        name: p.name.into(),
                        email: p.email.into(),
                        username: Some(p.login.into()),
                    })
                    .collect(),
            },
        );
        sha
    }

    /// What `git checkout <refname>` checks out: a local branch, or else a detached HEAD there.
    pub fn resolve(&self, refname: &str) -> Head {
        if self.branches.contains_key(refname) {
            Head::Branch(refname.to_string())
        } else {
            Head::Detached(refname.to_string())
        }
    }

    /// A worktree at `path` with `refname` checked out and `ops` made on top of it.
    fn checkout(&mut self, path: &str, refname: &str, ops: &[Op], lock: Option<Option<String>>) {
        let head = self.resolve(refname);
        let sha = match &head {
            Head::Branch(name) => self.branches.get(name).cloned(),
            Head::Detached(sha) => Some(sha.clone()),
        };
        let mut work = self.tree_at(sha.as_deref());
        apply(&mut work, ops);
        self.worktrees.push(DemoWorktree {
            path: PathBuf::from(path),
            head,
            work,
            lock,
        });
    }
}

fn github_repo(
    owner: &str,
    name: &str,
    path: &str,
    default_branch: &str,
    private: bool,
    opened: i64,
    fetched: i64,
) -> Repository {
    Repository {
        id: RepoId(format!("{owner}/{name}")),
        path: PathBuf::from(path),
        name: name.into(),
        alias: None,
        host: RepoHost::GitHub {
            owner: owner.into(),
            name: name.into(),
            enterprise_host: None,
        },
        remote_url: Some(format!("https://github.com/{owner}/{name}.git")),
        is_private: private,
        is_fork: false,
        parent_full_name: None,
        fork_behavior: ForkBehavior::ContributeToParent,
        default_branch: default_branch.into(),
        missing: false,
        last_opened_epoch: opened,
        last_fetched_epoch: Some(fetched),
        cached_dirty: false,
        cached_branch: String::new(),
        cached_ahead: 0,
        cached_behind: 0,
        origin_mirror_status: None,
    }
}

fn graft(now: i64) -> DemoRepo {
    use Op::*;
    let mut r = DemoRepo::new(
        github_repo(
            "R44VC0RP",
            "graft",
            "/Users/alex/dev/graft",
            "main",
            false,
            now - 2 * MINUTE,
            now - 12 * MINUTE,
        ),
        &ALEX,
    );
    let c1 = r.commit_ops(
        now,
        None,
        &[
            Add("Cargo.toml", include_str!("demo/graft/Cargo.toml.txt")),
            Add("README.md", include_str!("demo/graft/README.md.txt")),
            Add(".gitignore", include_str!("demo/graft/gitignore.txt")),
            Add(
                "apps/desktop/Cargo.toml",
                include_str!("demo/graft/desktop-Cargo.toml.txt"),
            ),
            Add(
                "apps/desktop/src/main.rs",
                include_str!("demo/graft/main.rs.txt"),
            ),
            Add("apps/desktop/src/icons.rs", ICONS),
            Add(
                "apps/desktop/src/theme.rs",
                include_str!("demo/graft/theme.rs.txt"),
            ),
            Add(
                OLD_TOOLBAR_PATH,
                include_str!("demo/graft/old_toolbar.rs.txt"),
            ),
        ],
        "Start a Git client",
        "Toolbar, sidebar and both colour schemes. How hard can the rest be.",
        &ALEX,
        24 * DAY + 2 * HOUR,
        &[],
    );
    let c2 = r.commit_ops(
        now,
        Some(&c1),
        &[
            Add(
                "crates/git-core/Cargo.toml",
                include_str!("demo/graft/core-Cargo.toml.txt"),
            ),
            Add(
                "crates/git-core/src/lib.rs",
                include_str!("demo/graft/core-lib.rs.txt"),
            ),
            Add(
                "crates/git-core/src/model.rs",
                include_str!("demo/graft/model.rs.txt"),
            ),
            Add(
                "crates/git-core/src/status.rs",
                include_str!("demo/graft/status.rs.txt"),
            ),
            Edit(
                "Cargo.toml",
                &[
                    (
                        "members = [\"apps/desktop\"]",
                        "members = [\"apps/desktop\", \"crates/git-core\"]",
                    ),
                    (
                        "serde = { version = \"1\", features = [\"derive\"] }\n",
                        "serde = { version = \"1\", features = [\"derive\"] }\nthiserror = \"2\"\n",
                    ),
                ],
            ),
            Edit(
                "apps/desktop/Cargo.toml",
                &[(
                    "[dependencies]\n",
                    "[dependencies]\ngit-core = { path = \"../../crates/git-core\" }\n",
                )],
            ),
        ],
        "Parse git status",
        "Porcelain v2 with -z. The app now knows which files changed, which is most of the job.",
        &ALEX,
        22 * DAY + 5 * HOUR,
        &[],
    );
    let c3 = r.commit_ops(now, Some(&c2), &[
        Add("crates/git-core/src/diff.rs", include_str!("demo/graft/diff.rs.txt")),
        Edit("crates/git-core/src/lib.rs", &[("pub mod model;", "pub mod diff;\npub mod model;")]),
    ], "Parse unified diffs into hunks with line numbers", "Every line gets a flat index so partial staging can point at it. Every line deserves an address.", &PRIYA, 20 * DAY + HOUR, &[]);
    let c4 = r.commit_ops(
        now,
        Some(&c3),
        &[
            Add(
                "apps/desktop/src/diff_view.rs",
                include_str!("demo/graft/diff_view.rs.txt"),
            ),
            Edit(
                "apps/desktop/src/main.rs",
                &[("mod icons;", "mod diff_view;\nmod icons;")],
            ),
        ],
        "Draw diffs as rows with a line-number gutter",
        "",
        &ALEX,
        18 * DAY + 6 * HOUR,
        &[],
    );
    let c5 = r.commit_ops(
        now,
        Some(&c4),
        &[Add(
            ".github/workflows/ci.yml",
            include_str!("demo/graft/ci.yml.txt"),
        )],
        "Run clippy and tests in CI",
        "Now something tells us what we did wrong on two operating systems at once.",
        &SAM,
        16 * DAY + 3 * HOUR,
        &[],
    );
    let c6 = r.commit_ops(
        now,
        Some(&c5),
        &[
            Add(
                "crates/git-core/src/branch_ops.rs",
                include_str!("demo/graft/branch_ops.rs.txt"),
            ),
            Add(
                "apps/desktop/src/popovers.rs",
                include_str!("demo/graft/popovers.rs.txt"),
            ),
            Edit(
                "crates/git-core/src/lib.rs",
                &[("pub mod diff;", "pub mod branch_ops;\npub mod diff;")],
            ),
            Edit(
                "crates/git-core/src/model.rs",
                &[(MODEL_STATUS_ANCHOR, MODEL_BRANCH)],
            ),
            Edit(
                "apps/desktop/src/main.rs",
                &[("mod old_toolbar;", "mod old_toolbar;\nmod popovers;")],
            ),
        ],
        "Branch list with a filter in a toolbar popover",
        "The filter is for the day there are more than four branches.",
        &ALEX,
        14 * DAY + 4 * HOUR,
        &[],
    );
    let c7 = r.commit_ops(now, Some(&c6), &[
        Edit("crates/git-core/src/status.rs", &[("            status.files.extend(parse_entry(entry, 8, old_path));", "            // A rename has one more field, its similarity score, before the path.\n            status.files.extend(parse_entry(entry, 9, old_path));")]),
    ], "Fix status parsing of renamed files", "Rename records carry a similarity score before the path, so they have nine fields, not eight. Found by renaming a file to final final.rs.", &JONAS, 12 * DAY + 2 * HOUR, &[]);
    let c8 = r.commit_ops(
        now,
        Some(&c7),
        &[
            Add(
                "apps/desktop/src/toolbar.rs",
                include_str!("demo/graft/toolbar.rs.txt"),
            ),
            Edit(
                "apps/desktop/src/main.rs",
                &[
                    ("mod old_toolbar;\n", ""),
                    ("mod theme;\n", "mod theme;\nmod toolbar;\n"),
                    (
                        ".child(old_toolbar::view(s, &t))",
                        ".child(toolbar::view(s, &t))",
                    ),
                ],
            ),
            Edit(OLD_TOOLBAR_PATH, &[(OLD_TOOLBAR_DOC, OLD_TOOLBAR_RETIRED)]),
        ],
        "Move the toolbar into its own module",
        "old_toolbar.rs stays for now. Nothing uses it.",
        &ALEX,
        11 * DAY + 5 * HOUR,
        &[],
    );
    let c9 = r.commit_ops(
        now,
        Some(&c8),
        &[
            Add(
                "apps/desktop/src/history.rs",
                include_str!("demo/graft/history.rs.txt"),
            ),
            Edit(
                "apps/desktop/src/main.rs",
                &[("mod diff_view;", "mod diff_view;\nmod history;")],
            ),
        ],
        "Show history with relative dates",
        "\"3 days ago\" is easier to read than a timestamp, and harder to argue with.",
        &PRIYA,
        9 * DAY + 7 * HOUR,
        &[],
    );
    let c10 = r.commit_ops(
        now,
        Some(&c9),
        &[Edit(
            "crates/git-core/src/diff.rs",
            &[(DIFF_TODO, DIFF_TODO_TODO)],
        )],
        "Add a TODO to remove the TODO",
        "So it does not get forgotten.",
        &JONAS,
        8 * DAY + 2 * HOUR,
        &[],
    );
    let c11 = r.commit_ops(
        now,
        Some(&c10),
        &[Edit("apps/desktop/src/theme.rs", THEME_DIFF_COLOURS)],
        "Diff colours that look like diff colours",
        "",
        &SAM,
        7 * DAY + 2 * HOUR,
        &[],
    );
    let c12 = r.commit_ops(
        now,
        Some(&c11),
        &[Delete(OLD_TOOLBAR_PATH)],
        "Remove old_toolbar.rs, nothing uses it",
        "",
        &SAM,
        6 * DAY + 6 * HOUR,
        &[],
    );
    let revert_body = format!(
        "This reverts commit {c12}.\n\nThe headless visual diff gate renders it as its baseline. Load-bearing after all."
    );
    let c13 = r.commit_ops(
        now,
        Some(&c12),
        &[],
        "Revert \"Remove old_toolbar.rs, nothing uses it\"",
        &revert_body,
        &SAM,
        6 * DAY + 4 * HOUR,
        &[],
    );
    // A revert puts back exactly what the removal took.
    if let (Some(content), Some(revert)) = (
        r.tree_at(Some(&c11)).get(OLD_TOOLBAR_PATH).cloned(),
        r.commits.get_mut(&c13),
    ) {
        revert.tree.insert(OLD_TOOLBAR_PATH.into(), content);
    }
    let c14 = r.commit_ops(
        now,
        Some(&c13),
        &[
            Edit(
                "Cargo.toml",
                &[("version = \"0.1.0\"", "version = \"0.2.0-beta.2\"")],
            ),
            Edit("README.md", &[(README_STATUS, README_STATUS_BETA)]),
        ],
        "Release 0.2.0-beta.2",
        "beta.1 was tagged on the wrong commit, and tags are forever.",
        &ALEX,
        6 * DAY + HOUR,
        &[],
    );
    let c15 = r.commit_ops(
        now,
        Some(&c14),
        &[Edit(
            "crates/git-core/src/diff.rs",
            &[(
                "    for raw_line in raw.lines() {",
                "    for raw_line in raw.replace('\\r', \"\").lines() {",
            )],
        )],
        "Strip carriage returns from diffs",
        "Patches from CRLF checkouts parsed every line as context.",
        &JONAS,
        4 * DAY + 5 * HOUR,
        &[],
    );
    let c16 = r.commit_ops(
        now,
        Some(&c15),
        &[Edit(
            "crates/git-core/src/diff.rs",
            &[(
                "    for raw_line in raw.replace('\\r', \"\").lines() {",
                "    for raw_line in raw.lines().map(|line| line.trim_end_matches('\\r')) {",
            )],
        )],
        "Fix the fix: strip only the carriage return at the end",
        "A carriage return in the middle of a line is someone's business, not ours.",
        &JONAS,
        4 * DAY + 3 * HOUR,
        &[],
    );
    let f1 = r.commit_ops(
        now,
        Some(&c16),
        &[
            Edit("crates/git-core/src/branch_ops.rs", BRANCH_OPS_WORKTREES),
            Edit(
                "crates/git-core/src/model.rs",
                &[(MODEL_STATUS_END, MODEL_WORKTREE)],
            ),
            Edit("apps/desktop/src/toolbar.rs", TOOLBAR_WORKTREE),
        ],
        "Wire git worktree list, create, rename and lock",
        "",
        &ALEX,
        2 * DAY + 4 * HOUR,
        &[],
    );
    let f2 = r.commit_ops(now, Some(&f1), &[
        Edit("crates/git-core/src/diff.rs", DIFF_WORD_HIGHLIGHTS),
        Edit("crates/git-core/Cargo.toml", &[("serde.workspace = true\n", "serde.workspace = true\nsimilar = \"3\"\n")]),
        Edit("apps/desktop/src/diff_view.rs", DIFF_VIEW_SPANS),
    ], "Highlight the words that changed inside a line", "similar::TextDiff::from_words finds them, so a one-character fix no longer looks like a rewrite.", &ALEX, 5 * HOUR, &[&SAM]);
    let f3 = r.commit_ops(
        now,
        Some(&f2),
        &[
            Edit("apps/desktop/src/diff_view.rs", DIFF_VIEW_GUTTER),
            Edit(
                "crates/git-core/src/model.rs",
                &[(MODEL_STATUS_ANCHOR, MODEL_SELECTION)],
            ),
        ],
        "Select diff lines by dragging across the gutter",
        "Click a line number, drag, let go: the thing everyone tried first now works.",
        &ALEX,
        35 * MINUTE,
        &[],
    );
    let w1 = r.commit_ops(
        now,
        Some(&c14),
        &[Edit("crates/git-core/src/diff.rs", DIFF_CRLF)],
        "It was not the cache",
        "Normalize CRLF line endings before parsing a patch. The branch name was a hypothesis.",
        &JONAS,
        3 * DAY + 5 * HOUR,
        &[],
    );
    let s1 = r.commit_ops(
        now,
        Some(&c11),
        &[
            Add(
                "apps/desktop/src/image_diff.rs",
                include_str!("demo/graft/image_diff.rs.txt"),
            ),
            Edit(
                "apps/desktop/src/main.rs",
                &[("mod icons;\n", "mod icons;\nmod image_diff;\n")],
            ),
        ],
        "Add 2-up and swipe image diffs",
        "",
        &SAM,
        3 * DAY + HOUR,
        &[],
    );
    let s2 = r.commit_ops(
        now,
        Some(&s1),
        &[Edit("apps/desktop/src/image_diff.rs", IMAGE_DIFF_MODES)],
        "Add onion skin and difference modes",
        "Difference mode shows exactly what changed, which is rarely what you meant to change.",
        &SAM,
        2 * DAY + 6 * HOUR,
        &[],
    );
    let p1 = r.commit_ops(
        now,
        Some(&c14),
        &[
            Add(
                "apps/desktop/src/layout.rs",
                include_str!("demo/graft/layout.rs.txt"),
            ),
            Edit(
                "apps/desktop/src/main.rs",
                &[("mod history;\n", "mod history;\nmod layout;\n")],
            ),
        ],
        "Remember the sidebar width per repository",
        "It went back to 260 points on every launch.",
        &PRIYA,
        DAY + 3 * HOUR,
        &[],
    );
    let stash_base = f1.clone();

    for (name, tip, upstream) in [
        ("main", &c16, Some("origin/main")),
        (
            "feat/virtual-diff-gutter",
            &f3,
            Some("origin/feat/virtual-diff-gutter"),
        ),
        (
            "feat/remember-sidebar-width",
            &p1,
            Some("origin/feat/remember-sidebar-width"),
        ),
        ("fix/it-was-the-cache", &w1, None),
    ] {
        r.branches.insert(name.into(), tip.clone());
        if let Some(upstream) = upstream {
            r.upstreams.insert(name.into(), upstream.into());
        }
    }
    for (name, tip) in [
        ("origin/main", &c16),
        ("origin/feat/virtual-diff-gutter", &f1),
        ("origin/feat/compare-images", &s2),
        ("origin/feat/remember-sidebar-width", &p1),
    ] {
        r.remotes.insert(name.into(), tip.clone());
    }
    r.tags = vec![("v0.1.0".into(), c5), ("v0.2.0-beta.2".into(), c14)];

    let mut stash = r.tree_at(Some(&stash_base));
    apply(
        &mut stash,
        &[Edit("apps/desktop/src/theme.rs", THEME_STASH)],
    );
    r.stashes.push(DemoStash {
        branch: "feat/virtual-diff-gutter".into(),
        message: "Colours I am not ready to talk about".into(),
        time: now - DAY - 2 * HOUR,
        base: stash_base,
        tree: stash,
    });

    r.checkout(
        "/Users/alex/dev/graft",
        "feat/virtual-diff-gutter",
        &[
            Edit("apps/desktop/src/diff_view.rs", DIFF_VIEW_WORK),
            Edit("crates/git-core/src/diff.rs", DIFF_WORK),
            Add(
                "crates/git-core/src/worktree.rs",
                include_str!("demo/graft/worktree.rs.txt"),
            ),
            Delete(OLD_TOOLBAR_PATH),
            Rename(
                "apps/desktop/src/popovers.rs",
                "apps/desktop/src/foldouts.rs",
                FOLDOUTS_RENAME,
            ),
        ],
        None,
    );
    r.checkout(
        "/Users/alex/dev/graft-just-in-case",
        "fix/it-was-the-cache",
        &[],
        Some(Some("do not touch, it builds".into())),
    );

    r.pulls = graft_pulls(&r);
    r
}
fn check(
    id: u64,
    name: &str,
    status: CheckStatus,
    conclusion: Option<&str>,
    secs: Option<u64>,
) -> CheckRun {
    CheckRun {
        id,
        name: name.into(),
        app_name: "GitHub Actions".into(),
        status,
        conclusion: conclusion.map(Into::into),
        details_url: None,
        duration_secs: secs,
        workflow_run_id: Some(9000 + id / 10),
        external_id: None,
        is_rerequestable: false,
    }
}

fn graft_pulls(r: &DemoRepo) -> Vec<PullRequest> {
    let tip = |name: &str| r.remotes.get(name).cloned().unwrap_or_default();
    vec![
        PullRequest {
            number: 42,
            title: "Make the diff viewer about 4% more diff".into(),
            body: "Pick lines from the gutter, see which words changed, and colours that mean something. The 4% is by eye.".into(),
            author_login: ALEX.login.into(),
            head_ref: "feat/virtual-diff-gutter".into(),
            head_sha: tip("origin/feat/virtual-diff-gutter"),
            head_repo_clone_url: None,
            base_ref: "main".into(),
            draft: false,
            html_url: "https://github.com/R44VC0RP/graft/pull/42".into(),
            updated_at: "2 days ago".into(),
            ci_status: Some(CheckStatus::Success),
            checks: vec![
                check(421, "cargo clippy & test (macos-14)", CheckStatus::Success, Some("success"), Some(148)),
                check(422, "cargo clippy & test (ubuntu-24.04)", CheckStatus::Success, Some("success"), Some(171)),
                check(423, "headless visual diff gate", CheckStatus::Success, Some("success"), Some(19)),
            ],
            stack_parent_number: None,
        },
        PullRequest {
            number: 41,
            title: "Compare images without squinting".into(),
            body: "Two-up, swipe, onion skin and difference, for the times one pixel moved.".into(),
            author_login: SAM.login.into(),
            head_ref: "feat/compare-images".into(),
            head_sha: tip("origin/feat/compare-images"),
            head_repo_clone_url: None,
            base_ref: "main".into(),
            draft: true,
            html_url: "https://github.com/R44VC0RP/graft/pull/41".into(),
            updated_at: "2 days ago".into(),
            ci_status: Some(CheckStatus::Pending),
            checks: vec![
                check(411, "cargo clippy & test (macos-14)", CheckStatus::Pending, None, None),
                check(412, "cargo clippy & test (ubuntu-24.04)", CheckStatus::Success, Some("success"), Some(163)),
            ],
            stack_parent_number: None,
        },
        PullRequest {
            number: 39,
            title: "Teach the sidebar to remember how wide it was".into(),
            body: "It went back to 260 points on every launch. 260 is a fine number, just not everyone's.".into(),
            author_login: PRIYA.login.into(),
            head_ref: "feat/remember-sidebar-width".into(),
            head_sha: tip("origin/feat/remember-sidebar-width"),
            head_repo_clone_url: None,
            base_ref: "main".into(),
            draft: false,
            html_url: "https://github.com/R44VC0RP/graft/pull/39".into(),
            updated_at: "yesterday".into(),
            ci_status: Some(CheckStatus::Failure),
            checks: vec![
                check(391, "cargo clippy & test (macos-14)", CheckStatus::Failure, Some("failure"), Some(96)),
                check(392, "cargo clippy & test (ubuntu-24.04)", CheckStatus::Success, Some("success"), Some(158)),
                check(393, "headless visual diff gate", CheckStatus::Skipped, Some("skipped"), None),
            ],
            stack_parent_number: None,
        },
    ]
}

/// A small tool, three commits behind its remote: the other laptop got there first.
fn weekend_project(now: i64) -> DemoRepo {
    use Op::*;
    let mut r = DemoRepo::new(
        github_repo(
            "alexchen",
            "weekend-project",
            "/Users/alex/dev/weekend-project",
            "main",
            false,
            now - 3 * HOUR,
            now - 3 * HOUR,
        ),
        &ALEX,
    );
    let r1 = r.commit_ops(
        now,
        None,
        &[
            Add("README.md", WEEKEND_README),
            Add("Cargo.toml", WEEKEND_CARGO),
            Add("src/main.rs", WEEKEND_MAIN),
        ],
        "Start a weekend project",
        "Should take a weekend.",
        &ALEX,
        41 * DAY,
        &[],
    );
    let r2 = r.commit_ops(
        now,
        Some(&r1),
        &[Add("config.toml", WEEKEND_CONFIG)],
        "Add a config file",
        "For the one setting.",
        &ALEX,
        33 * DAY,
        &[],
    );
    let r3 = r.commit_ops(
        now,
        Some(&r2),
        &[
            Add("src/plugins.rs", WEEKEND_PLUGINS),
            Edit(
                "src/main.rs",
                &[(
                    "use std::path::Path;\n",
                    "mod plugins;\n\nuse std::path::Path;\n",
                )],
            ),
        ],
        "Add a plugin system for the config file",
        "",
        &ALEX,
        26 * DAY,
        &[],
    );
    let r4 = r.commit_ops(
        now,
        Some(&r3),
        &[
            Delete("src/plugins.rs"),
            Edit(
                "src/main.rs",
                &[(
                    "mod plugins;\n\nuse std::path::Path;\n",
                    "use std::path::Path;\n",
                )],
            ),
        ],
        "Remove the plugin system",
        "It was a weekend project.",
        &ALEX,
        19 * DAY,
        &[],
    );
    let r5 = r.commit_ops(now, Some(&r4), &[
        Edit("src/main.rs", &[("            println!(\"would rename {}\", path.display());\n", "            // Nothing in the picture to go on yet, so the date will have to do.\n            println!(\"would rename {} by date\", path.display());\n")]),
    ], "Fall back to the date when there is nothing to go on", "", &ALEX, 2 * DAY, &[]);
    let r6 = r.commit_ops(
        now,
        Some(&r5),
        &[Edit(
            "README.md",
            &[("Nearly done.\n", "Nearly done. Fifth weekend.\n")],
        )],
        "README: status",
        "",
        &ALEX,
        2 * DAY - HOUR,
        &[],
    );
    let r7 = r.commit_ops(
        now,
        Some(&r6),
        &[Edit(
            "config.toml",
            &[("dry_run = true\n", "dry_run = false\n")],
        )],
        "Commit from the other laptop",
        "No idea what this is. Pulling it anyway.",
        &ALEX,
        20 * HOUR,
        &[],
    );
    r.branches.insert("main".into(), r4.clone());
    r.upstreams.insert("main".into(), "origin/main".into());
    r.remotes.insert("origin/main".into(), r7);
    r.tags = vec![("v0.1.0-saturday".into(), r2)];
    r.checkout("/Users/alex/dev/weekend-project", "main", &[], None);
    r
}

fn dotfiles(now: i64) -> DemoRepo {
    use Op::*;
    let mut r = DemoRepo::new(
        github_repo(
            "alexchen",
            "new-dotfiles",
            "/Users/alex/new-dotfiles",
            "main",
            true,
            now - 5 * DAY,
            now - 5 * DAY,
        ),
        &ALEX,
    );
    let d1 = r.commit_ops(
        now,
        None,
        &[Add(".zshrc", ZSHRC), Add(".gitconfig", GITCONFIG)],
        "Start over",
        "The old ones are in old-dotfiles. Do not look in old-dotfiles.",
        &ALEX,
        90 * DAY,
        &[],
    );
    let d2 = r.commit_ops(
        now,
        Some(&d1),
        &[Edit(
            ".gitconfig",
            &[("[pull]\n\trebase = false\n", "[pull]\n\trebase = true\n")],
        )],
        "Pull with rebase by default",
        "After the incident.",
        &ALEX,
        31 * DAY,
        &[],
    );
    let d3 = r.commit_ops(
        now,
        Some(&d2),
        &[Edit(
            ".zshrc",
            &[(
                "alias gs='git status -sb'\n",
                "alias gs='git status -sb'\nalias s='gs'\n",
            )],
        )],
        "Add an alias for the alias",
        "",
        &ALEX,
        5 * DAY,
        &[],
    );
    r.branches.insert("main".into(), d3.clone());
    r.upstreams.insert("main".into(), "origin/main".into());
    r.remotes.insert("origin/main".into(), d3);
    r.checkout("/Users/alex/new-dotfiles", "main", &[], None);
    r
}

fn rebase_practice(now: i64) -> DemoRepo {
    use Op::*;
    let mut meta = github_repo(
        "local",
        "rebase-practice",
        "/Users/alex/dev/rebase-practice",
        "main",
        true,
        now - 26 * HOUR,
        now,
    );
    meta.host = RepoHost::Other;
    meta.remote_url = None;
    meta.last_fetched_epoch = None;
    meta.fork_behavior = ForkBehavior::ForMyOwnPurposes;
    let mut r = DemoRepo::new(meta, &ALEX);
    let b1 = r.commit_ops(
        now,
        None,
        &[
            Add("notes.md", PRACTICE_NOTES),
            Add("src/main.rs", PRACTICE_MAIN),
        ],
        "Make a repository to practise rebasing in",
        "So the real one survives.",
        &ALEX,
        3 * DAY,
        &[],
    );
    let b2 = r.commit_ops(
        now,
        Some(&b1),
        &[Edit(
            "src/main.rs",
            &[(
                "    println!(\"hello\");\n",
                "    println!(\"hello from the practice repository\");\n",
            )],
        )],
        "Make hello more specific",
        "",
        &ALEX,
        2 * DAY,
        &[],
    );
    r.branches.insert("main".into(), b2);
    r.checkout("/Users/alex/dev/rebase-practice", "main", &[
        Edit("notes.md", &[("- [ ] interactive rebase: reorder two commits\n", "- [x] interactive rebase: reorder two commits\n- [ ] squash three commits into one from History\n")]),
        Add("scratch.rs", PRACTICE_SCRATCH),
    ], None);
    r
}
fn account() -> GitAccount {
    GitAccount {
        id: "8412093".into(),
        login: ALEX.login.into(),
        name: ALEX.name.into(),
        email: ALEX.email.into(),
        endpoint: "https://api.github.com".into(),
        avatar_url: None,
        token: String::new(),
        is_enterprise: false,
        forge: ForgeKind::GitHub,
    }
}

fn editors() -> Vec<ExternalEditor> {
    [
        ("vscode", "Visual Studio Code", "code"),
        ("cursor", "Cursor", "cursor"),
        ("zed", "Zed", "zed"),
    ]
    .into_iter()
    .map(|(id, name, command)| ExternalEditor {
        id: id.into(),
        name: name.into(),
        command: command.into(),
        bundle_id: None,
    })
    .collect()
}

fn shells() -> Vec<ExternalShell> {
    [
        ("terminal", "Terminal", "open -a Terminal"),
        ("ghostty", "Ghostty", "ghostty"),
    ]
    .into_iter()
    .map(|(id, name, command)| ExternalShell {
        id: id.into(),
        name: name.into(),
        command: command.into(),
    })
    .collect()
}

pub(crate) fn remote_repos() -> Vec<RemoteRepoInfo> {
    [
        (
            "R44VC0RP",
            "graft",
            "A Git client in the shape of GitHub Desktop.",
            false,
            "main",
        ),
        (
            "alexchen",
            "weekend-project",
            "Renames screenshots after what is in them. Started on a Saturday.",
            false,
            "main",
        ),
        (
            "alexchen",
            "new-dotfiles",
            "zsh, git and editor settings.",
            true,
            "main",
        ),
        (
            "alexchen",
            "old-dotfiles",
            "Archived. See new-dotfiles.",
            true,
            "main",
        ),
        (
            "alexchen",
            "advent-of-code-2026",
            "Solutions in Rust, one crate per day. Most days.",
            false,
            "main",
        ),
    ]
    .into_iter()
    .map(
        |(owner, name, description, private, branch)| RemoteRepoInfo {
            full_name: format!("{owner}/{name}"),
            owner: owner.into(),
            name: name.into(),
            description: Some(description.into()),
            clone_url: format!("https://github.com/{owner}/{name}.git"),
            ssh_url: format!("git@github.com:{owner}/{name}.git"),
            html_url: format!("https://github.com/{owner}/{name}"),
            is_private: private,
            is_fork: false,
            default_branch: branch.into(),
            updated_at: "2026-12-01T09:00:00Z".into(),
            is_enterprise: false,
            account_id: "8412093".into(),
            forge: ForgeKind::GitHub,
            mirror_status: None,
        },
    )
    .collect()
}

pub(crate) fn autocomplete() -> Vec<AutocompleteItem> {
    let mut items: Vec<AutocompleteItem> = [&SAM, &PRIYA, &JONAS]
        .into_iter()
        .map(|p| AutocompleteItem {
            key: format!("@{}", p.login),
            label: format!("@{}", p.login),
            subtitle: p.name.into(),
            insert_text: format!("@{}", p.login),
            is_issue: false,
        })
        .collect();
    items.extend(
        [
            (37, "Diff gutter forgets the selection when you look away"),
            (
                35,
                "Split view scrolls one side a little further than the other",
            ),
            (
                31,
                "Locked worktrees are hidden, which is one way to lock them",
            ),
        ]
        .into_iter()
        .map(|(n, title)| AutocompleteItem {
            key: format!("#{n}"),
            label: format!("#{n}"),
            subtitle: title.into(),
            insert_text: format!("#{n}"),
            is_issue: true,
        }),
    );
    items
}

const ICONS: &str = "//! The Octicons the toolbar and lists draw, as Rune icons.\n\npub use rune_theme_opencode::icons::{ARROW_UP, GIT_BRANCH, REPO, SYNC, WORKTREE};\n";

const README_STATUS: &str =
    "Early. Changes, History and the branch list work; push and pull shell out to `git`.\n";
const README_STATUS_BETA: &str = "Preview (0.2.0-beta.2). Changes, History, branches and diffs work; push, pull and fetch shell\nout to `git`.\n\n## Known issues\n\nNone known, which is not the same as none.\n\n## Keyboard\n\n- ⌘1 and ⌘2 switch between Changes and History\n- ⌘B opens the branch list, ⌘T the repository list\n- ⌘Enter commits\n";

const OLD_TOOLBAR_PATH: &str = "apps/desktop/src/old_toolbar.rs";
const OLD_TOOLBAR_DOC: &str = "//! The toolbar along the top of the window: the repository, the branch and the sync button.\n";
const OLD_TOOLBAR_RETIRED: &str = "//! The toolbar along the top of the window: the repository, the branch and the sync button.\n//!\n//! Replaced by toolbar.rs. Safe to delete.\n";

const DIFF_TODO: &str =
    "            // TODO: handle \"\\ No newline at end of file\" instead of skipping it.\n";
const DIFF_TODO_TODO: &str = "            // TODO: handle \"\\ No newline at end of file\" instead of skipping it.\n            // TODO: remove the TODO above once it is done.\n";
const MODEL_STATUS_ANCHOR: &str =
    "#[derive(Clone, Debug, Default)]\npub struct WorkingTreeStatus {";
const MODEL_BRANCH: &str = "#[derive(Clone, Copy, Debug, PartialEq, Eq)]\npub enum BranchKind {\n    Local,\n    Remote,\n}\n\n#[derive(Clone, Debug)]\npub struct Branch {\n    pub name: String,\n    pub short_name: String,\n    pub kind: BranchKind,\n    pub upstream: Option<String>,\n    pub tip_sha: String,\n    pub tip_timestamp: i64,\n    pub is_head: bool,\n    pub is_default: bool,\n}\n\n#[derive(Clone, Debug, Default)]\npub struct WorkingTreeStatus {";
const MODEL_SELECTION: &str = "/// Which of a file's diff lines the next commit takes, by flat index.\n#[derive(Clone, Debug, PartialEq, Eq)]\npub enum LineSelection {\n    All,\n    None,\n    Partial(std::collections::BTreeSet<usize>),\n}\n\nimpl LineSelection {\n    pub fn is_line_selected(&self, flat_index: usize) -> bool {\n        match self {\n            Self::All => true,\n            Self::None => false,\n            Self::Partial(lines) => lines.contains(&flat_index),\n        }\n    }\n}\n\n#[derive(Clone, Debug, Default)]\npub struct WorkingTreeStatus {";
const MODEL_STATUS_END: &str = "    pub files: Vec<FileChange>,\n    pub repo_path: PathBuf,\n}\n";
const MODEL_WORKTREE: &str = "    pub files: Vec<FileChange>,\n    pub repo_path: PathBuf,\n}\n\n/// One checkout of the repository: the main one, or a linked worktree.\n#[derive(Clone, Debug)]\npub struct WorktreeInfo {\n    pub path: PathBuf,\n    pub branch: Option<String>,\n    pub is_main: bool,\n    pub is_locked: bool,\n    pub lock_reason: Option<String>,\n}\n\nimpl WorktreeInfo {\n    pub fn new(path: PathBuf, is_main: bool) -> Self {\n        Self { path, branch: None, is_main, is_locked: false, lock_reason: None }\n    }\n}\n";

const THEME_DIFF_COLOURS: &[(&str, &str)] = &[
    (
        "    pub danger_bg: Color,\n}",
        "    pub danger_bg: Color,\n    pub diff_add_bg: Color,\n    pub diff_del_bg: Color,\n    pub diff_hunk_bg: Color,\n    pub diff_bg: Color,\n}",
    ),
    (
        "            danger_bg: Color::hex(0x25171c),\n",
        "            danger_bg: Color::hex(0x25171c),\n            diff_add_bg: Color::hex(0x0f2a1c),\n            diff_del_bg: Color::hex(0x2d1519),\n            diff_hunk_bg: Color::hex(0x131d2e),\n            diff_bg: Color::hex(0x0d1117),\n",
    ),
    (
        "            danger_bg: Color::hex(0xffebe9),\n",
        "            danger_bg: Color::hex(0xffebe9),\n            diff_add_bg: Color::hex(0xe6ffec),\n            diff_del_bg: Color::hex(0xffebe9),\n            diff_hunk_bg: Color::hex(0xddf4ff),\n            diff_bg: Color::hex(0xffffff),\n",
    ),
];
const THEME_STASH: &[(&str, &str)] = &[
    (
        "    pub diff_bg: Color,\n}",
        "    pub diff_bg: Color,\n    /// The band a gutter drag paints over the lines it will select. Third blue this week.\n    pub gutter_drag: Color,\n}",
    ),
    (
        "            diff_add_bg: Color::hex(0x0f2a1c),\n",
        "            diff_add_bg: Color::hex(0x103322),\n            gutter_drag: Color::hex(0x1f6feb).alpha(0.35),\n",
    ),
    (
        "            diff_add_bg: Color::hex(0xe6ffec),\n",
        "            diff_add_bg: Color::hex(0xdafbe1),\n            gutter_drag: Color::hex(0x0969da).alpha(0.2),\n",
    ),
];

const BRANCH_OPS_WORKTREES: &[(&str, &str)] = &[
    (
        "use crate::model::{Branch, BranchKind};",
        "use crate::model::{Branch, BranchKind, WorktreeInfo};",
    ),
    (
        "fn git(repo_path: &Path, args: &[&str]) -> std::io::Result<String> {",
        "/// `git worktree list --porcelain`: the main checkout first, then each linked worktree.\npub fn list_worktrees(repo_path: &Path) -> std::io::Result<Vec<WorktreeInfo>> {\n    let mut worktrees: Vec<WorktreeInfo> = Vec::new();\n    for line in git(repo_path, &[\"worktree\", \"list\", \"--porcelain\"])?.lines() {\n        if let Some(path) = line.strip_prefix(\"worktree \") {\n            let is_main = worktrees.is_empty();\n            worktrees.push(WorktreeInfo::new(path.into(), is_main));\n        } else if let Some(worktree) = worktrees.last_mut() {\n            if let Some(branch) = line.strip_prefix(\"branch refs/heads/\") {\n                worktree.branch = Some(branch.to_string());\n            } else if let Some(reason) = line.strip_prefix(\"locked\") {\n                worktree.is_locked = true;\n                worktree.lock_reason = Some(reason.trim().to_string()).filter(|r| !r.is_empty());\n            }\n        }\n    }\n    Ok(worktrees)\n}\n\nfn git(repo_path: &Path, args: &[&str]) -> std::io::Result<String> {",
    ),
];
const TOOLBAR_WORKTREE: &[(&str, &str)] = &[
    (
        "pub const BRANCH_BUTTON_W: f32 = 240.0;",
        "pub const WORKTREE_BUTTON_W: f32 = 185.0;\npub const BRANCH_BUTTON_W: f32 = 240.0;",
    ),
    (
        "        .child(segment(t, \"toolbar-branch\",",
        "        .child(segment(t, \"toolbar-worktree\", &icons::WORKTREE, \"Current worktree\", s.worktree_name(), WORKTREE_BUTTON_W))\n        .child(segment(t, \"toolbar-branch\",",
    ),
];
const DIFF_WORD_HIGHLIGHTS: &[(&str, &str)] = &[
    (
        "selects by.\n",
        "selects by.\n\nuse std::ops::Range;\n\nuse similar::{ChangeTag, TextDiff};\n",
    ),
    (
        "    pub text: String,\n    pub flat_index: usize,",
        "    pub text: String,\n    /// Byte ranges of the words that changed against the paired line.\n    pub word_highlights: Vec<Range<usize>>,\n    pub flat_index: usize,",
    ),
    (
        "text: text.to_string(), flat_index });",
        "text: text.to_string(), word_highlights: Vec::new(), flat_index });",
    ),
    (
        "        flat_index += 1;\n    }\n    hunks\n}",
        "        flat_index += 1;\n    }\n    apply_word_highlights(&mut hunks);\n    hunks\n}",
    ),
    (
        "/// Total added and removed lines across every hunk.",
        "/// Pairs each run of removed lines with the added lines after it and marks the words that\n/// changed in both.\nfn apply_word_highlights(hunks: &mut [DiffHunk]) {\n    for hunk in hunks {\n        let lines = &mut hunk.lines;\n        let mut i = 0;\n        while i < lines.len() {\n            let removed = i;\n            while i < lines.len() && lines[i].kind == DiffLineKind::Removed {\n                i += 1;\n            }\n            let added = i;\n            while i < lines.len() && lines[i].kind == DiffLineKind::Added {\n                i += 1;\n            }\n            for (r, a) in (removed..added).zip(added..i) {\n                let (old, new) = word_highlights(&lines[r].text, &lines[a].text);\n                lines[r].word_highlights = old;\n                lines[a].word_highlights = new;\n            }\n            i = i.max(removed + 1);\n        }\n    }\n}\n\nfn word_highlights(old: &str, new: &str) -> (Vec<Range<usize>>, Vec<Range<usize>>) {\n    let (mut old_ranges, mut new_ranges) = (Vec::new(), Vec::new());\n    let (mut old_at, mut new_at) = (0, 0);\n    for change in TextDiff::from_words(old, new).iter_all_changes() {\n        let len = change.value().len();\n        match change.tag() {\n            ChangeTag::Equal => {\n                old_at += len;\n                new_at += len;\n            }\n            ChangeTag::Delete => {\n                old_ranges.push(old_at..old_at + len);\n                old_at += len;\n            }\n            ChangeTag::Insert => {\n                new_ranges.push(new_at..new_at + len);\n                new_at += len;\n            }\n        }\n    }\n    (old_ranges, new_ranges)\n}\n\n/// Total added and removed lines across every hunk.",
    ),
];
const DIFF_VIEW_SPANS: &[(&str, &str)] = &[
    (
        "use rune::{El, col, row, text};",
        "use rune::{El, Span, col, row, text};",
    ),
    (
        "pub fn render_diff_row(",
        "/// The spans a diff line draws with: its changed words on a stronger fill than the row's.\npub fn highlight_diff_line(t: &GitTheme, text: &str, words: &[std::ops::Range<usize>]) -> Vec<Span> {\n    let strong = t.accent.alpha(0.3);\n    words\n        .iter()\n        .filter(|range| range.end <= text.len())\n        .map(|range| Span::new(range.start, range.end).fill(strong))\n        .collect()\n}\n\npub fn render_diff_row(",
    ),
];
const DIFF_VIEW_GUTTER: &[(&str, &str)] = &[
    (
        "use git_core::diff::{DiffHunk, DiffLine, DiffLineKind};",
        "use git_core::diff::{DiffHunk, DiffLine, DiffLineKind};\nuse git_core::model::LineSelection;",
    ),
    (
        "use rune::{El, Span, col, row, text};",
        "use rune::{Drag, El, Phase, Span, col, row, text};\n\nuse crate::AppState;",
    ),
    (
        "pub fn pane(hunks: &[DiffHunk], t: &GitTheme) -> El {",
        "pub fn pane(hunks: &[DiffHunk], selection: &LineSelection, t: &GitTheme) -> El {",
    ),
    (
        "            rows = rows.child(render_diff_row(t, line, false));",
        "            let selected = selection.is_line_selected(line.flat_index);\n            rows = rows.child(render_diff_row(t, line, selected));",
    ),
    (
        "    let gutter = row()\n",
        "    let gutter = row()\n        .on_drag(gutter_drag(line.flat_index))\n",
    ),
    (
        "/// The spans a diff line draws with",
        "/// Dragging down the gutter sets every line it crosses to the state of the first one. It is\n/// the first thing everyone tries, so it had better work.\nfn gutter_drag(flat_index: usize) -> impl Fn(&mut AppState, &mut Drag) + 'static {\n    move |s: &mut AppState, drag: &mut Drag| match drag.phase {\n        Phase::Down => s.begin_gutter_drag(flat_index),\n        Phase::Move => s.extend_gutter_drag(drag.y),\n        Phase::Up => s.end_gutter_drag(),\n    }\n}\n\n/// The spans a diff line draws with",
    ),
];
const DIFF_VIEW_WORK: &[(&str, &str)] = &[
    (
        "use rune::{Drag, El, Phase, Span, col, row, text};",
        "use rune::{Drag, El, Phase, Span, col, rich, row, text};",
    ),
    (
        "const GUTTER_W: f32 = 48.0;\n",
        "const GUTTER_W: f32 = 48.0;\n/// Every diff row is this tall, so the list can be virtual: row i starts at i times it.\npub const DIFF_LINE_HEIGHT: f32 = 20.0;\n",
    ),
    (
        "        .h(20.0)\n        .px(8.0)\n        .fill(t.box_bg)",
        "        .h(DIFF_LINE_HEIGHT)\n        .px(8.0)\n        .fill(t.diff_hunk_bg)",
    ),
    (
        "        DiffLineKind::Added => t.success_bg,\n        DiffLineKind::Removed => t.danger_bg,\n        _ => t.bg,",
        "        DiffLineKind::Added => t.diff_add_bg,\n        DiffLineKind::Removed => t.diff_del_bg,\n        DiffLineKind::HunkHeader => t.diff_hunk_bg,\n        DiffLineKind::Context => t.diff_bg,",
    ),
    (
        "        .child(row().h(20.0).fill(bg).child(text(&line.text)))",
        "        .child(\n            row()\n                .h(DIFF_LINE_HEIGHT)\n                .fill(bg)\n                .child(rich(&line.text, highlight_diff_line(t, &line.text, &line.word_highlights))),\n        )",
    ),
];
const DIFF_WORK: &[(&str, &str)] = &[
    // The editor trimmed trailing spaces on save: a change only whitespace shows.
    (
        "        let Some(hunk) = hunks.last_mut() else { continue };    \n",
        "        let Some(hunk) = hunks.last_mut() else { continue };\n",
    ),
    (
        "    pub new_start: u32,\n    pub lines: Vec<DiffLine>,\n}",
        "    pub new_start: u32,\n    pub lines: Vec<DiffLine>,\n    /// Hidden lines above or below the hunk that Expand can bring in.\n    pub can_expand_up: bool,\n    pub can_expand_down: bool,\n}",
    ),
    (
        "            hunks.push(DiffHunk { header: raw_line.to_string(), old_start, new_start, lines: Vec::new() });",
        "            hunks.push(DiffHunk {\n                header: raw_line.to_string(),\n                old_start,\n                new_start,\n                lines: Vec::new(),\n                can_expand_up: old_start > 1,\n                can_expand_down: false,\n            });",
    ),
    (
        "    stats\n}\n",
        "    stats\n}\n\n/// The widest line number in the diff, which sizes the gutter.\npub fn max_line_number(hunks: &[DiffHunk]) -> u32 {\n    hunks\n        .iter()\n        .flat_map(|hunk| &hunk.lines)\n        .flat_map(|line| [line.old_line, line.new_line])\n        .flatten()\n        .max()\n        .unwrap_or(0)\n}\n",
    ),
    (
        "                old_ranges.push(old_at..old_at + len);",
        "                push_highlight(&mut old_ranges, old_at..old_at + len);",
    ),
    (
        "                new_ranges.push(new_at..new_at + len);",
        "                push_highlight(&mut new_ranges, new_at..new_at + len);",
    ),
    (
        "/// Total added and removed lines across every hunk.",
        "/// Adds `range`, joined to the last one when they touch, so a run of words reads as one mark.\nfn push_highlight(ranges: &mut Vec<Range<usize>>, range: Range<usize>) {\n    match ranges.last_mut() {\n        Some(last) if range.start <= last.end => last.end = last.end.max(range.end),\n        _ => ranges.push(range),\n    }\n}\n\n/// Total added and removed lines across every hunk.",
    ),
];
const DIFF_CRLF: &[(&str, &str)] = &[(
    "pub fn parse_unified_diff(raw: &str) -> Vec<DiffHunk> {\n",
    "pub fn parse_unified_diff(raw: &str) -> Vec<DiffHunk> {\n    // Windows checkouts with core.autocrlf hand back CRLF patches.\n    let raw = raw.replace(\"\\r\\n\", \"\\n\");\n",
)];
const FOLDOUTS_RENAME: &[(&str, &str)] = &[
    (
        "//! The popovers that hang from the toolbar: the branch list with its filter.",
        "//! The foldouts that hang from the toolbar: the branch list with its filter. They were\n//! popovers until we looked up what they are called.",
    ),
    (
        "pub const POPOVER_W: f32 = 365.0;",
        "pub const FOLDOUT_W: f32 = 365.0;",
    ),
    ("pub fn branch_popover(", "pub fn branch_foldout("),
    (
        "        .key(\"branch-popover\")\n        .w(POPOVER_W)",
        "        .key(\"branch-foldout\")\n        .w(FOLDOUT_W)",
    ),
];
const IMAGE_DIFF_MODES: &[(&str, &str)] = &[
    (
        "    TwoUp,\n    Swipe,\n}",
        "    TwoUp,\n    Swipe,\n    OnionSkin,\n    Difference,\n}",
    ),
    (
        "            .child(el().w_frac(swipe).clip().child(image(current))),\n",
        "            .child(el().w_frac(swipe).clip().child(image(current))),\n        ImageDiffMode::OnionSkin => el().child(image(previous)).child(image(current).opacity(swipe)),\n        ImageDiffMode::Difference => image(&difference(previous, current)),\n",
    ),
    (
        "fn labelled(",
        "/// Each pixel's absolute difference, so unchanged areas go black.\nfn difference(previous: &Pixels, current: &Pixels) -> Pixels {\n    let bytes = previous.rgba().iter().zip(current.rgba()).map(|(a, b)| a.abs_diff(*b)).collect();\n    Pixels::new(current.width(), current.height(), bytes)\n}\n\nfn labelled(",
    ),
];

const WEEKEND_README: &str = "# weekend-project\n\nRenames screenshots after what is in them. Started on a Saturday.\n\n## Status\n\nNearly done.\n";
const WEEKEND_CARGO: &str = "[package]\nname = \"weekend-project\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\n";
const WEEKEND_MAIN: &str = "//! Renames screenshots after what is in them.\n\nuse std::path::Path;\n\nfn main() {\n    let dir = std::env::args().nth(1).unwrap_or_else(|| \".\".into());\n    for entry in std::fs::read_dir(&dir).expect(\"a folder of screenshots\") {\n        let path = entry.expect(\"a readable entry\").path();\n        if is_screenshot(&path) {\n            println!(\"would rename {}\", path.display());\n        }\n    }\n}\n\nfn is_screenshot(path: &Path) -> bool {\n    path.extension().is_some_and(|ext| ext == \"png\")\n}\n";
const WEEKEND_CONFIG: &str = "# The one setting.\ndry_run = true\n";
const WEEKEND_PLUGINS: &str = "//! Plugins, so the config file can be extended.\n\npub trait Plugin {\n    fn name(&self) -> &str;\n    fn rename(&self, file_name: &str) -> Option<String>;\n}\n\npub fn load_all() -> Vec<Box<dyn Plugin>> {\n    Vec::new()\n}\n";
const ZSHRC: &str = "export EDITOR=\"code --wait\"\nexport PATH=\"$HOME/.cargo/bin:$PATH\"\n\nalias gs='git status -sb'\nalias gl='git log --oneline --graph -20'\n\nsetopt autocd histignoredups\n";
const GITCONFIG: &str = "[user]\n\tname = Alex Chen\n\temail = alex@example.com\n[init]\n\tdefaultBranch = main\n[pull]\n\trebase = false\n[push]\n\tautoSetupRemote = true\n";
const PRACTICE_NOTES: &str = "# Rebase practice\n\nTry it here first. Then try it there.\n\n- [x] cherry-pick a commit onto another branch\n- [ ] interactive rebase: reorder two commits\n";
const PRACTICE_MAIN: &str = "fn main() {\n    println!(\"hello\");\n}\n";
const PRACTICE_SCRATCH: &str = "// Three commits to squash, once I feel brave.\nconst STEPS: [&str; 3] = [\"one\", \"two\", \"three\"];\n";
