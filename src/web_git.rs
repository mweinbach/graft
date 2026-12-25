//! The Git engine's worker in the browser, where there are no threads, processes, files or
//! network: the same `BgCommand`s, answered on the UI thread (`worker::drain_events`) from the
//! in-memory demo repositories (`demo.rs`) with the same `BgEvent`s the native worker sends.
//!
//! What a repository on disk can do works on the demo: staging lines and committing, undo,
//! amend, branches (create, switch, rename, delete, merge, rebase), stashes, discarding, revert,
//! reset, cherry-pick, squash and reorder, tags, worktrees, ignoring files, and creating a new
//! repository. Changes merge whole files at a time, as git does when the same file changed on
//! one side only; where both sides changed a file, the operation stops with a message instead of
//! writing conflict markers. What needs the network or the machine (push, pull, fetch, clone,
//! publish, sign-in, adding a folder from disk) says so in a toast and changes nothing.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};

use crate::git::*;

use crate::demo::{
    self, ALEX, Demo, DemoCommit, DemoRepo, DemoStash, DemoWorktree, Head, Tree, demo_sha,
};
use crate::state::{BgCommand, BgEvent, BgReply, BgRequest};

/// Why push, pull and fetch do nothing here.
const NO_REMOTE: &str = "the live demo's repository lives in this page";

struct Twin {
    demo: Demo,
    commands: Receiver<BgRequest>,
    events: Sender<BgReply>,
    /// Commits made in the page, for their SHAs.
    serial: u64,
    /// Worktrees that were renamed or removed, and their repository: a refresh can still ask for
    /// them once.
    gone: Vec<(PathBuf, usize)>,
}

thread_local! {
    static ADOPTED: RefCell<Option<Demo>> = const { RefCell::new(None) };
    static TWIN: RefCell<Option<Twin>> = const { RefCell::new(None) };
}

/// The model the first frame was drawn from (`demo::web`), for the worker to carry on with.
pub fn adopt(demo: Demo) {
    ADOPTED.with(|slot| *slot.borrow_mut() = Some(demo));
}

/// `worker::start_worker`'s channels.
pub fn attach(commands: Receiver<BgRequest>, events: Sender<BgReply>) {
    let demo = ADOPTED
        .with(|slot| slot.borrow_mut().take())
        .unwrap_or_else(|| Demo::new(now()));
    TWIN.with(|twin| {
        *twin.borrow_mut() = Some(Twin {
            demo,
            commands,
            events,
            serial: 0,
            gone: Vec::new(),
        })
    });
}

/// Answers every command waiting; true if there were any.
pub fn answer() -> bool {
    TWIN.with(|twin| {
        let mut twin = twin.borrow_mut();
        let Some(twin) = twin.as_mut() else {
            return false;
        };
        let mut any = false;
        while let Ok(request) = twin.commands.try_recv() {
            any = true;
            let BgRequest {
                generation,
                seq,
                cmd,
            } = request;
            for event in twin.run(cmd) {
                // The UI holds the receiver for as long as it runs.
                _ = twin.events.send(BgReply {
                    generation,
                    seq,
                    event,
                });
            }
        }
        any
    })
}

fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

fn done(message: impl Into<String>) -> Vec<BgEvent> {
    vec![BgEvent::ActionSucceeded {
        message: message.into(),
        refresh: true,
    }]
}

/// Said, with nothing changed.
fn notice(message: impl Into<String>) -> Vec<BgEvent> {
    vec![BgEvent::ActionSucceeded {
        message: message.into(),
        refresh: false,
    }]
}

/// What needs the network or the machine: said as the app says it couldn't do something, and
/// nothing changes.
fn unavailable(message: impl Into<String>) -> Vec<BgEvent> {
    failed(message)
}

fn failed(message: impl Into<String>) -> Vec<BgEvent> {
    vec![BgEvent::ActionFailed {
        message: message.into(),
        push_rejected: false,
    }]
}

fn conflict(what: &str, paths: &[String]) -> Vec<BgEvent> {
    let files = match paths {
        [one] => one.clone(),
        [first, rest @ ..] => format!("{first} and {} more", rest.len()),
        [] => "a file".into(),
    };
    failed(format!(
        "{what} would conflict in {files}. The live demo doesn't write conflict markers: resolve this one in Graft on your computer."
    ))
}

impl Twin {
    /// The repository and worktree checked out at `path`.
    fn at(&self, path: &Path) -> Option<(usize, usize)> {
        self.demo.repos.iter().enumerate().find_map(|(r, repo)| {
            repo.worktrees
                .iter()
                .position(|w| w.path == path)
                .map(|w| (r, w))
        })
    }

    fn sha(&mut self, seed: &str) -> String {
        self.serial += 1;
        demo_sha(&format!("{seed}\n{}", self.serial))
    }

    fn run(&mut self, command: BgCommand) -> Vec<BgEvent> {
        use BgCommand::*;
        match command {
            BootstrapApp { .. } | WatchRepo { .. } => Vec::new(),
            DiscoverGitHubAccount => unavailable("Importing from the gh CLI needs Graft on your computer: the live demo can't run gh."),
            RefreshRepo { repo_path, .. } => self.refresh(&repo_path),
            LoadWorkingDiff { repo_path, file, hide_whitespace, context_lines, .. } => self.with(&repo_path, |repo, wt| {
                let diff = repo.working_diff(wt, &file, hide_whitespace, context_lines);
                vec![BgEvent::WorkingDiffLoaded { path: file.path.clone(), diff }]
            }),
            LoadCommitDetails { repo_path, commits } => self.with(&repo_path, |repo, wt| {
                let shas: Vec<String> = commits.iter().map(|c| c.sha.clone()).collect();
                vec![BgEvent::CommitDetailsLoaded { details: repo.commit_details(wt, &shas) }]
            }),
            LoadCommitFileDiff { repo_path, commit_shas, file, hide_whitespace, context_lines, .. } => self.with(&repo_path, |repo, _| {
                let diff = repo.commit_file_diff(&commit_shas, &file, hide_whitespace, context_lines);
                vec![BgEvent::CommitFileDiffLoaded { path: file.path.clone(), diff }]
            }),
            LoadStashFileDiff { repo_path, stash_ref, file, hide_whitespace } => self.with(&repo_path, |repo, _| {
                let Some(stash) = stash_index(&stash_ref).and_then(|index| repo.stashes.get(index)) else {
                    return Vec::new();
                };
                let old = repo.tree_at(Some(&stash.base));
                let before = old.get(file.old_path.as_deref().unwrap_or(&file.path)).map_or("", |c| c.as_ref());
                let after = stash.tree.get(&file.path).map_or("", |c| c.as_ref());
                vec![BgEvent::StashFileDiffLoaded { path: file.path.clone(), diff: demo::text_diff(&file, before, after, hide_whitespace, 3) }]
            }),
            // History's first page is the whole history.
            LoadMoreCommits { .. } => vec![BgEvent::MoreCommitsLoaded { commits: Vec::new(), has_more: false }],
            SearchCommits { repo_path, query } => self.with(&repo_path, |repo, wt| {
                let query = query.to_lowercase();
                let commits = repo
                    .log(repo.head_sha(wt).as_deref(), &repo.unpushed(wt))
                    .into_iter()
                    .filter(|c| c.summary.to_lowercase().contains(&query) || c.body.to_lowercase().contains(&query) || c.author_name.to_lowercase().contains(&query) || c.sha.starts_with(&query))
                    .collect();
                vec![BgEvent::SearchCommitsLoaded { commits }]
            }),
            CompareBranch { repo_path, base_branch } => self.with(&repo_path, |repo, wt| {
                let (Some(head), Some(base)) = (repo.head_sha(wt), repo.rev(&base_branch)) else { return failed(format!("There's no branch named {base_branch}.")) };
                let unpushed = repo.unpushed(wt);
                let mut ahead = repo.log(Some(&head), &unpushed);
                let mut behind = repo.log(Some(&base), &unpushed);
                let (ours, theirs) = (repo.ancestors(&head), repo.ancestors(&base));
                ahead.retain(|c| !theirs.contains(&c.sha));
                behind.retain(|c| !ours.contains(&c.sha));
                vec![BgEvent::BranchCompareLoaded { compare: BranchCompare { base_branch, ahead, behind } }]
            }),
            CreateCommit { repo_path, req } => self.commit(&repo_path, req),
            UndoLastCommit { repo_path } => self.with_mut(&repo_path, |repo, wt, _| {
                let Some(head) = repo.head_sha(wt) else {
                    return failed("There is no commit to undo.");
                };
                match repo.commits[&head].parents.first().cloned() {
                    Some(parent) => {
                        repo.move_head(wt, parent);
                        done("")
                    }
                    None => failed("The first commit can't be undone."),
                }
            }),
            RevertCommit { repo_path, sha } => self.revert(&repo_path, &sha),
            ResetToCommit { repo_path, sha, mode } => self.with_mut(&repo_path, |repo, wt, _| {
                if !repo.commits.contains_key(&sha) {
                    return failed("That commit is gone.");
                }
                let untracked = repo.untracked(wt);
                repo.move_head(wt, sha.clone());
                if mode == ResetMode::Hard {
                    let mut work = repo.tree_at(Some(&sha));
                    work.extend(untracked);
                    repo.worktrees[wt].work = work;
                }
                done("Reset to commit")
            }),
            CheckoutCommit { repo_path, sha } => self.with_mut(&repo_path, |repo, wt, _| {
                if !repo.commits.contains_key(&sha) {
                    return failed("That commit is gone.");
                }
                match repo.switch_tree(wt, &sha) {
                    Ok(()) => {
                        repo.worktrees[wt].head = Head::Detached(sha.clone());
                        done("Checked out commit")
                    }
                    Err(paths) => conflict("Checking out that commit", &paths),
                }
            }),
            CherryPick { repo_path, target_branch, shas } => self.cherry_pick(&repo_path, &target_branch, &shas),
            SquashCommits { repo_path, target_sha, source_shas, summary, description } => {
                let mut involved = vec![target_sha];
                involved.extend(source_shas);
                self.rewrite(&repo_path, "Squashed commits", "Squashing", |order, repo| {
                    if !involved.iter().all(|s| order.contains(s)) {
                        return None;
                    }
                    let mut picked: Vec<String> = order.iter().filter(|sha| involved.contains(sha)).cloned().collect();
                    if picked.len() < 2 {
                        return None;
                    }
                    let first = picked.remove(0);
                    order.retain(|sha| !picked.contains(sha));
                    let at = order.iter().position(|sha| *sha == first).unwrap_or(0);
                    // The oldest involved commit takes the others in, with the dialog's message.
                    Some(vec![(at, picked, summary.clone(), description.clone(), repo.commits[&first].author.clone())])
                })
            }
            ReorderCommits { repo_path, moved_shas, before_sha } => self.rewrite(&repo_path, "Reordered commits", "Reordering", |order, _| {
                let moved: Vec<String> = order.iter().filter(|sha| moved_shas.contains(sha)).cloned().collect();
                order.retain(|sha| !moved.contains(sha));
                let at = match &before_sha {
                    Some(before) => order.iter().position(|sha| sha == before)?,
                    None => order.len(),
                };
                for (i, sha) in moved.into_iter().enumerate() {
                    order.insert(at + i, sha);
                }
                Some(Vec::new())
            }),
            CreateBranch { repo_path, name, start_point } => self.with_mut(&repo_path, |repo, wt, _| {
                let name = branch_ops::sanitize_branch_name(&name);
                if name.is_empty() {
                    return failed("A branch needs a name.");
                }
                if repo.branches.contains_key(&name) {
                    return failed(format!("A branch named {name} already exists."));
                }
                let Some(start) = start_point.as_deref().map_or_else(|| repo.head_sha(wt), |point| repo.rev(point)) else {
                    return failed("There's nothing to start the branch from.");
                };
                if let Err(paths) = repo.switch_tree(wt, &start) {
                    return conflict("Switching to the new branch", &paths);
                }
                repo.branches.insert(name.clone(), start);
                repo.worktrees[wt].head = Head::Branch(name);
                done("Created branch")
            }),
            SwitchBranch { repo_path, name, is_remote, stash_first } => self.with_mut(&repo_path, |repo, wt, now| repo.switch(wt, &name, is_remote, stash_first, now)),
            RenameBranch { repo_path, old_name, new_name } => self.with_mut(&repo_path, |repo, _, _| {
                let new_name = branch_ops::sanitize_branch_name(&new_name);
                if new_name.is_empty() {
                    return failed("A branch needs a name.");
                }
                if repo.branches.contains_key(&new_name) {
                    return failed(format!("A branch named {new_name} already exists."));
                }
                let Some(tip) = repo.branches.remove(&old_name) else { return failed(format!("There's no branch named {old_name}.")) };
                repo.branches.insert(new_name.clone(), tip);
                if let Some(upstream) = repo.upstreams.remove(&old_name) {
                    repo.upstreams.insert(new_name.clone(), upstream);
                }
                for worktree in &mut repo.worktrees {
                    if worktree.head == Head::Branch(old_name.clone()) {
                        worktree.head = Head::Branch(new_name.clone());
                    }
                }
                for stash in &mut repo.stashes {
                    if stash.branch == old_name {
                        stash.branch = new_name.clone();
                    }
                }
                done("Renamed branch")
            }),
            DeleteBranch { repo_path, name, delete_remote, .. } => self.with_mut(&repo_path, |repo, _, _| {
                if let Some(worktree) = repo.worktrees.iter().find(|w| w.head == Head::Branch(name.clone())) {
                    return failed(format!("{name} is checked out at {}, so it can't be deleted.", worktree.path.display()));
                }
                if repo.branches.remove(&name).is_none() {
                    return failed(format!("There's no branch named {name}."));
                }
                let had_upstream = repo.upstreams.remove(&name).is_some();
                if delete_remote && had_upstream {
                    done(format!("Deleted {name}. Its remote branch stays: {NO_REMOTE}."))
                } else {
                    done("Deleted branch")
                }
            }),
            PreviewMerge { repo_path, source_branch } => self.with(&repo_path, |repo, wt| {
                let target_branch = repo.branch_name(wt).unwrap_or_else(|| "HEAD".into());
                let (Some(head), Some(source)) = (repo.head_sha(wt), repo.rev(&source_branch)) else { return Vec::new() };
                let ours = repo.ancestors(&head);
                let commits_to_merge = repo.ancestors(&source).iter().filter(|sha| !ours.contains(*sha)).count() as u32;
                let conflicting_files = match repo.merged_tree(&head, &source) {
                    Err(paths) if commits_to_merge > 0 => paths,
                    _ => Vec::new(),
                };
                vec![BgEvent::MergePreviewLoaded {
                    preview: MergeTreePreview { target_branch, source_branch, commits_to_merge, conflicting_files, is_already_up_to_date: commits_to_merge == 0 },
                }]
            }),
            MergeBranch { repo_path, source_branch, squash } => self.merge(&repo_path, &source_branch, squash),
            RebaseBranch { repo_path, base_branch } => self.rebase(&repo_path, &base_branch),
            // Nothing here ever stops part-way, so there is no operation to continue or abort.
            ContinueOp { .. } | AbortOp { .. } | ResolveConflict { .. } => done(""),
            DiscardFiles { repo_path, files, .. } => self.with_mut(&repo_path, |repo, wt, _| {
                let head = repo.tree_at(repo.head_sha(wt).as_deref());
                let work = &mut repo.worktrees[wt].work;
                for file in &files {
                    restore(work, &head, &file.path);
                    if let Some(old) = &file.old_path {
                        restore(work, &head, old);
                    }
                }
                done("Discarded changes")
            }),
            DiscardSelectedLines { repo_path, file, selection } => self.with_mut(&repo_path, |repo, wt, _| {
                let head = repo.tree_at(repo.head_sha(wt).as_deref());
                let old = head.get(file.old_path.as_deref().unwrap_or(&file.path)).map_or("", |c| c.as_ref()).to_string();
                let new = repo.worktrees[wt].work.get(&file.path).map_or("", |c| c.as_ref()).to_string();
                let kept = with_selection(&file, &old, &new, &selection, true);
                if kept.is_empty() && !head.contains_key(&file.path) {
                    repo.worktrees[wt].work.remove(&file.path);
                } else {
                    repo.worktrees[wt].work.insert(file.path.clone(), kept.into());
                }
                done("Discarded selected lines")
            }),
            DiscardAll { repo_path } => self.with_mut(&repo_path, |repo, wt, _| {
                repo.worktrees[wt].work = repo.tree_at(repo.head_sha(wt).as_deref());
                done("Discarded all changes")
            }),
            CheckoutPullRequest { repo_path, head_ref, .. } => self.with_mut(&repo_path, |repo, wt, now| {
                if repo.branch_name(wt).as_deref() == Some(head_ref.as_str()) {
                    return notice(format!("Already on {head_ref}"));
                }
                let local = repo.branches.contains_key(&head_ref);
                let name = if local { head_ref.clone() } else { format!("origin/{head_ref}") };
                let events = repo.switch(wt, &name, !local, false, now);
                match events.first() {
                    Some(BgEvent::ActionSucceeded { .. }) => done("Checked out pull request"),
                    _ => events,
                }
            }),
            IgnorePattern { repo_path, pattern } => self.with_mut(&repo_path, |repo, wt, _| {
                let work = &mut repo.worktrees[wt].work;
                let mut gitignore = work.get(".gitignore").map(|c| c.to_string()).unwrap_or_default();
                if !gitignore.is_empty() && !gitignore.ends_with('\n') {
                    gitignore.push('\n');
                }
                gitignore.push_str(&pattern);
                gitignore.push('\n');
                work.insert(".gitignore".into(), gitignore.into());
                done("Updated .gitignore")
            }),
            StashAll { repo_path, branch_name } => self.with_mut(&repo_path, |repo, wt, now| {
                if repo.stash(wt, &branch_name, now) {
                    done("Stashed changes")
                } else {
                    failed("No local changes to save.")
                }
            }),
            RestoreStash { repo_path, index, drop_after } => self.with_mut(&repo_path, |repo, wt, _| {
                let Some(stash) = repo.stashes.get(index) else { return failed("That stash is gone.") };
                let base = repo.tree_at(Some(&stash.base));
                match three_way(&base, &repo.worktrees[wt].work, &stash.tree) {
                    Ok(work) => {
                        repo.worktrees[wt].work = work;
                        if drop_after {
                            repo.stashes.remove(index);
                        }
                        done("Restored stash")
                    }
                    Err(paths) => failed(format!("Restoring the stash would overwrite your changes to {}. Commit or discard them first.", paths.join(", "))),
                }
            }),
            DropStash { repo_path, index } => self.with_mut(&repo_path, |repo, _, _| {
                if index < repo.stashes.len() {
                    repo.stashes.remove(index);
                }
                done("Deleted stash")
            }),
            CreateTag { repo_path, name, target_sha, .. } => self.with_mut(&repo_path, |repo, _, _| {
                let name = name.trim().to_string();
                if name.is_empty() {
                    return failed("A tag needs a name.");
                }
                if repo.tags.iter().any(|(tag, _)| *tag == name) {
                    return failed(format!("A tag named {name} already exists."));
                }
                repo.tags.push((name, target_sha.clone()));
                done("Created tag")
            }),
            DeleteTag { repo_path, name, .. } => self.with_mut(&repo_path, |repo, _, _| {
                repo.tags.retain(|(tag, _)| *tag != name);
                done("Deleted tag")
            }),
            CreateWorktree { repo_path, target_path, branch_name, create_new_branch, start_point } => self.with_mut(&repo_path, |repo, wt, _| {
                if repo.worktrees.iter().any(|w| w.path == target_path) {
                    return failed(format!("{} is already a worktree.", target_path.display()));
                }
                let mut branch = branch_ops::sanitize_branch_name(&branch_name);
                if branch.is_empty() {
                    return failed("A branch needs a name.");
                }
                if create_new_branch {
                    if repo.branches.contains_key(&branch) {
                        return failed(format!("A branch named {branch} already exists."));
                    }
                    let Some(start) = start_point.as_deref().map_or_else(|| repo.head_sha(wt), |point| repo.rev(point)) else {
                        return failed("There's nothing to start the branch from.");
                    };
                    repo.branches.insert(branch.clone(), start);
                } else {
                    let remote = if !repo.branches.contains_key(&branch) {
                        if repo.remotes.contains_key(&branch) {
                            let remote = branch;
                            branch = remote
                                .split_once('/')
                                .map_or(remote.as_str(), |(_, short)| short)
                                .to_string();
                            Some(remote)
                        } else {
                            let candidate = format!("origin/{branch}");
                            repo.remotes.contains_key(&candidate).then_some(candidate)
                        }
                    } else {
                        None
                    };
                    if remote.is_some() && repo.branches.contains_key(&branch) {
                        return failed(format!("A branch named {branch} already exists."));
                    }
                    if let Some(worktree) = repo.worktrees.iter().find(|w| w.head == Head::Branch(branch.clone())) {
                        return failed(format!("{branch} is already checked out at {}.", worktree.path.display()));
                    }
                    if !repo.branches.contains_key(&branch) {
                        let Some(remote) = remote else {
                            return failed(format!("There's no branch named {branch}."));
                        };
                        let tip = repo.remotes[&remote].clone();
                        repo.branches.insert(branch.clone(), tip);
                        repo.upstreams.insert(branch.clone(), remote);
                    }
                }
                let work = repo.tree_at(repo.branches.get(&branch).map(String::as_str));
                repo.worktrees.push(DemoWorktree { path: target_path.clone(), head: Head::Branch(branch), work, lock: None });
                done("Created worktree")
            }),
            RenameWorktree { old_path, new_name, .. } => {
                let Some((r, w)) = self.at(&old_path) else { return failed("That worktree is gone.") };
                if w == 0 {
                    return failed("The main worktree can't be renamed.");
                }
                let new_name = new_name.trim();
                if new_name.is_empty() {
                    return failed("A worktree needs a name.");
                }
                if new_name.contains(['/', '\\']) || matches!(new_name, "." | "..") {
                    return failed(format!("Invalid worktree name: {new_name}."));
                }
                let new_path = old_path.with_file_name(new_name);
                if self.demo.repos[r].worktrees.iter().any(|worktree| worktree.path == new_path) {
                    return failed(format!("{} is already a worktree.", new_path.display()));
                }
                self.demo.repos[r].worktrees[w].path = new_path;
                self.gone.push((old_path, r));
                done("Renamed worktree")
            }
            DeleteWorktree { path, force, .. } => {
                let Some((r, w)) = self.at(&path) else { return failed("That worktree is gone.") };
                let repo = &mut self.demo.repos[r];
                if w == 0 {
                    return failed("The main worktree can't be removed.");
                }
                if !force && !repo.status(w).files.is_empty() {
                    return failed(format!("{} has changes. Remove it with Force to lose them.", path.display()));
                }
                repo.worktrees.remove(w);
                self.gone.push((path, r));
                done("Removed worktree")
            }
            ToggleLockWorktree { path, lock, .. } => {
                let Some((r, w)) = self.at(&path) else { return failed("That worktree is gone.") };
                self.demo.repos[r].worktrees[w].lock = lock.then_some(None);
                done(if lock { "Locked worktree" } else { "Unlocked worktree" })
            }
            Fetch { .. } => unavailable(format!("Fetch needs a real remote: {NO_REMOTE}.")),
            Pull { .. } => unavailable(format!("Pull needs a real remote: {NO_REMOTE}.")),
            Push { .. } => unavailable(format!("Push needs a real remote: {NO_REMOTE}.")),
            CloneRepo { .. } => unavailable("Cloning needs Graft on your computer: the live demo has no network or disk."),
            AddLocalRepo { .. } => unavailable("Adding a folder needs Graft on your computer: the live demo can't see your disk."),
            PublishRepo { .. } => unavailable("Publishing needs Graft on your computer: the live demo never reaches GitHub."),
            AuthenticateAccount { .. } => unavailable("Signing in needs Graft on your computer: the live demo never reaches GitHub."),
            RerunWorkflow { .. } => unavailable("Re-running checks needs GitHub: the live demo's checks are made up."),
            InitRepo { opts } => self.init(opts),
            SaveRepoSettings { repo_path, remote_url, gitignore, user_name, user_email } => self.with_mut(&repo_path, |repo, wt, _| {
                let trimmed = remote_url.trim();
                repo.meta.remote_url = (!trimmed.is_empty()).then(|| trimmed.to_string());
                repo.meta.host = repo
                    .meta
                    .remote_url
                    .as_deref()
                    .map_or(RepoHost::Other, crate::git::git_exec::parse_github_remote);
                if !gitignore.is_empty() || repo.worktrees[wt].work.contains_key(".gitignore") {
                    repo.worktrees[wt].work.insert(".gitignore".into(), gitignore.as_str().into());
                }
                repo.user.0 = user_name.trim().to_string();
                repo.user.1 = user_email.trim().to_string();
                done("")
            }),
            FetchRemoteRepos { .. } => vec![BgEvent::RemoteReposLoaded(demo::remote_repos())],
            FetchPullRequests { owner, repo, .. } => {
                let id = RepoId(format!("{owner}/{repo}"));
                let pulls = self.demo.repos.iter().find(|r| r.meta.id == id).map(|r| r.pulls.clone()).unwrap_or_default();
                vec![BgEvent::PullRequestsLoaded(pulls)]
            }
            FetchCheckRuns { sha, .. } => {
                let runs = self.demo.repos.iter().flat_map(|r| &r.pulls).find(|pull| pull.head_sha == sha).map(|pull| pull.checks.clone()).unwrap_or_default();
                vec![BgEvent::CheckRunsLoaded { sha, runs }]
            }
            FetchAutocomplete { .. } => vec![BgEvent::AutocompleteLoaded(demo::autocomplete())],
            LoadStashFiles { repo_path, stash_ref } => self.with(&repo_path, |repo, _| {
                let files = repo
                    .stash_entries()
                    .into_iter()
                    .find(|stash| stash.ref_name == stash_ref)
                    .map(|stash| stash.files)
                    .unwrap_or_default();
                vec![BgEvent::StashFilesLoaded { stash_ref, files }]
            }),
            PreviewRebase { repo_path, base_branch } => self.with(&repo_path, |repo, wt| {
                let target_branch = repo.branch_name(wt).unwrap_or_else(|| "HEAD".into());
                let (Some(head), Some(base)) = (repo.head_sha(wt), repo.rev(&base_branch)) else { return Vec::new() };
                let ours = repo.ancestors(&head);
                let theirs = repo.ancestors(&base);
                let commits_to_merge = ours.iter().filter(|sha| !theirs.contains(*sha)).count() as u32;
                let is_already_up_to_date = ours.contains(&base);
                let conflicting_files = if !is_already_up_to_date && commits_to_merge > 0 {
                    repo.merged_tree(&head, &base).err().unwrap_or_default()
                } else {
                    Vec::new()
                };
                vec![BgEvent::MergePreviewLoaded {
                    preview: MergeTreePreview {
                        target_branch,
                        source_branch: base_branch,
                        commits_to_merge,
                        conflicting_files,
                        is_already_up_to_date,
                    },
                }]
            }),
            ResolveConflictWith { .. } => done(""),
            PruneWorktrees { .. } => notice("No prunable worktrees found."),
            RewordCommit { .. } | DropCommit { .. } | FixupCommit { .. } => {
                unavailable("Rewriting commits in the live demo isn't supported; try it in Graft on your computer.")
            }
            LoadReflog { .. } => vec![BgEvent::ReflogLoaded(Vec::new())],
            LoadFileHistory { repo_path, path } => self.with(&repo_path, |repo, wt| {
                let commits = repo
                    .log(repo.head_sha(wt).as_deref(), &repo.unpushed(wt))
                    .into_iter()
                    .filter(|c| {
                        let Some(dc) = repo.commits.get(&c.sha) else { return false };
                        let parent = repo.tree_at(dc.parents.first().map(String::as_str));
                        dc.tree.get(&path) != parent.get(&path)
                    })
                    .collect();
                vec![BgEvent::FileHistoryLoaded { path, commits }]
            }),
            LoadConflictPreview { path, .. } => vec![BgEvent::ConflictPreviewLoaded { path, preview: String::new() }],
            ListRemotes { repo_path } => self.with(&repo_path, |repo, _| {
                vec![BgEvent::RemotesLoaded(repo_remotes(repo))]
            }),
            AddRemote { .. } | SetRemoteUrl { .. } | RemoveRemote { .. } => {
                unavailable(format!("Managing remotes needs a real repository: {NO_REMOTE}."))
            }
            PushTag { .. } => unavailable(format!("Pushing tags needs a real remote: {NO_REMOTE}.")),
            CreatePullRequest { .. } => {
                unavailable("Creating pull requests needs GitHub: the live demo never reaches GitHub.")
            }
            LoadCommandLogs | ClearCommandLogs => vec![BgEvent::CommandLogsLoaded(Vec::new())],
            DiscoverOriginAccount => unavailable("Importing from the origin CLI needs Graft on your computer: the live demo can't run origin."),
            LoginOriginBrowser { .. } => unavailable("Signing in to Origin needs Graft on your computer: the live demo never reaches Origin."),
            RerunCheckRun { .. } => unavailable("Re-requesting checks needs Origin: the live demo's checks are made up."),
            FetchOriginRepoMeta { .. } => Vec::new(),
            OriginSyncMirror { .. } => unavailable("Syncing Origin mirrors needs Graft on your computer."),
            OriginPushLocal { .. } => unavailable("Pushing to Origin /local needs Graft on your computer."),
            OriginRepoDoctor { .. } => unavailable("Running origin repo doctor needs Graft on your computer."),
            OriginStackAction { .. } => unavailable("Running origin stack commands needs Graft on your computer."),
            FetchOpenCodeModels { .. } => vec![BgEvent::OpenCodeModelsFailed(
                "OpenCode commit generation needs Graft on your computer.".into(),
            )],
            GenerateCommitMessage { .. } => vec![BgEvent::CommitMessageFailed(
                "OpenCode commit generation needs Graft on your computer.".into(),
            )],
        }
    }

    fn with(
        &self,
        path: &Path,
        answer: impl FnOnce(&DemoRepo, usize) -> Vec<BgEvent>,
    ) -> Vec<BgEvent> {
        match self.at(path) {
            Some((r, w)) => answer(&self.demo.repos[r], w),
            None => Vec::new(),
        }
    }

    fn with_mut(
        &mut self,
        path: &Path,
        change: impl FnOnce(&mut DemoRepo, usize, i64) -> Vec<BgEvent>,
    ) -> Vec<BgEvent> {
        match self.at(path) {
            Some((r, w)) => change(&mut self.demo.repos[r], w, now()),
            None => failed("That repository is gone."),
        }
    }

    /// `git status`, branches, worktrees, history and tags for the checkout at `path`. A worktree
    /// just renamed or removed answers with its repository's main worktree, so the UI notices and
    /// goes back to it.
    fn refresh(&self, path: &Path) -> Vec<BgEvent> {
        let found = self.at(path).or_else(|| {
            self.gone
                .iter()
                .rev()
                .find(|(gone, _)| gone == path)
                .map(|(_, r)| (*r, 0))
        });
        let Some((r, w)) = found else {
            return Vec::new();
        };
        let repo = &self.demo.repos[r];
        let mut status = repo.status(w);
        status.repo_path = path.to_path_buf();
        vec![BgEvent::RepoRefreshed {
            repo_path: path.to_path_buf(),
            status,
            branches: repo.branch_list(w),
            worktrees: repo.worktree_infos(),
            commits: repo.log(repo.head_sha(w).as_deref(), &repo.unpushed(w)),
            tags: repo.tag_infos(),
            remotes: repo_remotes(repo),
            gitignore: repo.worktrees[w]
                .work
                .get(".gitignore")
                .map(|c| c.to_string())
                .unwrap_or_default(),
            repo_user_name: repo.user.0.clone(),
            repo_user_email: repo.user.1.clone(),
            last_fetched_epoch: repo.meta.last_fetched_epoch,
        }]
    }

    fn commit(&mut self, path: &Path, req: CommitRequest) -> Vec<BgEvent> {
        let Some((r, w)) = self.at(path) else {
            return failed("That repository is gone.");
        };
        let head = self.demo.repos[r].head_sha(w);
        let sha = self.sha(&format!(
            "{}\n{}",
            head.as_deref().unwrap_or(""),
            req.summary
        ));
        let repo = &mut self.demo.repos[r];
        let head_tree = repo.tree_at(head.as_deref());
        let mut tree = head_tree.clone();
        let work = &repo.worktrees[w].work;
        for file in &req.files {
            let old_path = file.old_path.as_deref().unwrap_or(&file.path);
            match &file.selection {
                LineSelection::None => continue,
                LineSelection::All => match work.get(&file.path) {
                    Some(content) => {
                        tree.insert(file.path.clone(), content.clone());
                    }
                    None => {
                        tree.remove(&file.path);
                    }
                },
                LineSelection::Partial(_) => {
                    let old = head_tree.get(old_path).map_or("", |c| c.as_ref());
                    let new = work.get(&file.path).map_or("", |c| c.as_ref());
                    let content = with_selection(file, old, new, &file.selection, false);
                    if content.is_empty() && !head_tree.contains_key(old_path) {
                        continue;
                    }
                    if content.is_empty() && !work.contains_key(&file.path) {
                        tree.remove(&file.path);
                    } else {
                        tree.insert(file.path.clone(), content.into());
                    }
                }
            }
            if file.old_path.is_some() {
                tree.remove(old_path);
            }
        }
        let parents = match (&head, req.amend) {
            (Some(head), true) => repo.commits[head].parents.clone(),
            (Some(head), false) => vec![head.clone()],
            (None, _) => Vec::new(),
        };
        let time = now();
        let summary = req.summary.trim().to_string();
        let body = req.description.trim().to_string();
        repo.commits.insert(
            sha.clone(),
            DemoCommit {
                sha: sha.clone(),
                parents,
                tree,
                summary: summary.clone(),
                body: body.clone(),
                author: repo.user.clone(),
                time,
                co_authors: req.co_authors.clone(),
            },
        );
        repo.move_head(w, sha.clone());
        vec![
            BgEvent::CommitCreated {
                undo: UndoCommitInfo {
                    short_sha: sha[..7].to_string(),
                    sha,
                    summary,
                    body,
                    co_authors: req.co_authors,
                    timestamp: time,
                },
            },
            BgEvent::ActionSucceeded {
                message: "Committed changes".into(),
                refresh: true,
            },
        ]
    }

    fn revert(&mut self, path: &Path, sha: &str) -> Vec<BgEvent> {
        let Some((r, w)) = self.at(path) else {
            return failed("That repository is gone.");
        };
        let new_sha = self.sha(&format!("revert {sha}"));
        let repo = &mut self.demo.repos[r];
        let (Some(head), Some(commit)) = (repo.head_sha(w), repo.commits.get(sha)) else {
            return failed("That commit is gone.");
        };
        let parent = repo.tree_at(commit.parents.first().map(String::as_str));
        let (summary, short) = (
            format!("Revert \"{}\"", commit.summary),
            sha[..7].to_string(),
        );
        let reverted = match three_way(&commit.tree, &repo.tree_at(Some(&head)), &parent) {
            Ok(tree) => tree,
            Err(paths) => return conflict(&format!("Reverting {short}"), &paths),
        };
        if let Err(paths) = repo.switch_to_tree(w, &reverted) {
            return conflict(&format!("Reverting {short}"), &paths);
        }
        let author = repo.user.clone();
        repo.commits.insert(
            new_sha.clone(),
            DemoCommit {
                sha: new_sha.clone(),
                parents: vec![head],
                tree: reverted,
                summary,
                body: format!("This reverts commit {sha}."),
                author,
                time: now(),
                co_authors: Vec::new(),
            },
        );
        repo.move_head(w, new_sha);
        done("Reverted commit")
    }

    fn cherry_pick(&mut self, path: &Path, target: &str, shas: &[String]) -> Vec<BgEvent> {
        let Some((r, _)) = self.at(path) else {
            return failed("That repository is gone.");
        };
        let mut picks: Vec<String> = shas.to_vec();
        picks.sort_by_key(|sha| self.demo.repos[r].commits.get(sha).map_or(0, |c| c.time));
        let new_shas: Vec<String> = picks
            .iter()
            .map(|sha| self.sha(&format!("pick {sha} onto {target}")))
            .collect();
        let repo = &mut self.demo.repos[r];
        let Some(mut tip) = repo.branches.get(target).cloned() else {
            return failed(format!("There's no branch named {target}."));
        };
        let before = repo.tree_at(Some(&tip));
        let mut tree = before.clone();
        let mut made = Vec::new();
        for (sha, new_sha) in picks.iter().zip(new_shas) {
            let Some(commit) = repo.commits.get(sha) else {
                continue;
            };
            tree = match three_way(
                &repo.tree_at(commit.parents.first().map(String::as_str)),
                &tree,
                &commit.tree,
            ) {
                Ok(tree) => tree,
                Err(paths) => return conflict("Cherry-picking", &paths),
            };
            made.push(DemoCommit {
                sha: new_sha.clone(),
                parents: vec![tip.clone()],
                tree: tree.clone(),
                summary: commit.summary.clone(),
                body: commit.body.clone(),
                author: commit.author.clone(),
                time: now(),
                co_authors: commit.co_authors.clone(),
            });
            tip = new_sha;
        }
        // A worktree with the target checked out takes the new files, keeping its own changes.
        if let Some(w) = repo
            .worktrees
            .iter()
            .position(|w| w.head == Head::Branch(target.to_string()))
            && let Err(paths) = repo.switch_trees(w, &before, &tree)
        {
            return conflict("Cherry-picking", &paths);
        }
        for commit in made {
            repo.commits.insert(commit.sha.clone(), commit);
        }
        repo.branches.insert(target.to_string(), tip);
        done("Cherry-picked commits")
    }

    /// Rewrites the current branch's recent history (squash, reorder): `plan` reorders the
    /// commits from the oldest one it needs, oldest first, and says which commit takes others in.
    #[allow(clippy::type_complexity)]
    fn rewrite(
        &mut self,
        path: &Path,
        message: &str,
        what: &str,
        plan: impl FnOnce(
            &mut Vec<String>,
            &DemoRepo,
        )
            -> Option<Vec<(usize, Vec<String>, String, String, (String, String))>>,
    ) -> Vec<BgEvent> {
        let Some((r, w)) = self.at(path) else {
            return failed("That repository is gone.");
        };
        let repo = &self.demo.repos[r];
        let Some(head) = repo.head_sha(w) else {
            return Vec::new();
        };
        // The branch's own line of commits, oldest first.
        let mut line = Vec::new();
        let mut at = Some(head.clone());
        while let Some(sha) = at {
            at = repo
                .commits
                .get(&sha)
                .and_then(|c| c.parents.first().cloned());
            line.push(sha);
        }
        line.reverse();
        let original = line.clone();
        let mut order = line.clone();
        let Some(folds) = plan(&mut order, repo) else {
            return failed(format!("{what} needs commits on this branch."));
        };
        // Keep the untouched start of the line as it is.
        let keep = original
            .iter()
            .zip(&order)
            .take_while(|(a, b)| a == b)
            .count();
        let keep = folds
            .iter()
            .map(|(at, ..)| *at)
            .min()
            .map_or(keep, |at| keep.min(at));
        if keep == order.len() && folds.is_empty() {
            return done("");
        }
        if original[keep..]
            .iter()
            .any(|sha| repo.commits.get(sha).is_some_and(|c| c.parents.len() > 1))
        {
            return failed("Can't rewrite across a merge commit.");
        }
        let seeds: Vec<String> = order[keep..]
            .iter()
            .map(|sha| format!("{what} {sha}"))
            .collect();
        let new_shas: Vec<String> = seeds.iter().map(|seed| self.sha(seed)).collect();
        let repo = &mut self.demo.repos[r];
        let mut tip = keep.checked_sub(1).map(|i| order[i].clone());
        let mut tree = repo.tree_at(tip.as_deref());
        let mut made = Vec::new();
        for (i, (sha, new_sha)) in order[keep..].iter().zip(new_shas).enumerate() {
            let commit = &repo.commits[sha];
            let mut steps = vec![sha.clone()];
            let mut text = (
                commit.summary.clone(),
                commit.body.clone(),
                commit.author.clone(),
                commit.co_authors.clone(),
            );
            if let Some((_, taken, summary, body, author)) =
                folds.iter().find(|(at, ..)| *at == keep + i)
            {
                steps.extend(taken.iter().cloned());
                let mut co_authors: Vec<CoAuthor> = Vec::new();
                for step in &steps {
                    for co in &repo.commits[step].co_authors {
                        if !co_authors.iter().any(|existing| {
                            existing == co
                                || (!co.email.is_empty()
                                    && existing.email.eq_ignore_ascii_case(&co.email))
                        }) {
                            co_authors.push(co.clone());
                        }
                    }
                }
                text = (summary.clone(), body.clone(), author.clone(), co_authors);
            }
            steps.sort_by_key(|step| repo.commits[step].time);
            for step in &steps {
                let step = &repo.commits[step];
                tree = match three_way(
                    &repo.tree_at(step.parents.first().map(String::as_str)),
                    &tree,
                    &step.tree,
                ) {
                    Ok(tree) => tree,
                    Err(paths) => return conflict(what, &paths),
                };
            }
            made.push(DemoCommit {
                sha: new_sha.clone(),
                parents: tip.iter().cloned().collect(),
                tree: tree.clone(),
                summary: text.0,
                body: text.1,
                author: text.2,
                time: commit.time,
                co_authors: text.3,
            });
            tip = Some(new_sha);
        }
        let old = repo.tree_at(Some(&head));
        if let Err(paths) = repo.switch_trees(w, &old, &tree) {
            return conflict(what, &paths);
        }
        for commit in made {
            repo.commits.insert(commit.sha.clone(), commit);
        }
        if let Some(tip) = tip {
            repo.move_head(w, tip);
        }
        done(message)
    }

    fn merge(&mut self, path: &Path, source: &str, squash: bool) -> Vec<BgEvent> {
        let Some((r, w)) = self.at(path) else {
            return failed("That repository is gone.");
        };
        let seed = format!("merge {source}");
        let new_sha = self.sha(&seed);
        let repo = &mut self.demo.repos[r];
        let (Some(head), Some(theirs)) = (repo.head_sha(w), repo.rev(source)) else {
            return failed(format!("There's no branch named {source}."));
        };
        if repo.ancestors(&head).contains(&theirs) {
            return notice(format!("Already up to date with {source}"));
        }
        let merged = match repo.merged_tree(&head, &theirs) {
            Ok(tree) => tree,
            Err(paths) => return conflict(&format!("Merging {source}"), &paths),
        };
        let current = repo.tree_at(Some(&head));
        if let Err(paths) = repo.switch_trees(w, &current, &merged) {
            return conflict(&format!("Merging {source}"), &paths);
        }
        // A squash merge leaves the changes in the working tree for the next commit.
        if squash {
            return done("Merged branch");
        }
        if repo.ancestors(&theirs).contains(&head) {
            repo.move_head(w, theirs);
            return done("Merged branch");
        }
        let into = repo.branch_name(w).unwrap_or_else(|| "HEAD".into());
        let summary = if repo.remotes.contains_key(source) {
            format!("Merge remote-tracking branch '{source}' into {into}")
        } else {
            format!("Merge branch '{source}' into {into}")
        };
        let author = repo.user.clone();
        repo.commits.insert(
            new_sha.clone(),
            DemoCommit {
                sha: new_sha.clone(),
                parents: vec![head, theirs],
                tree: merged,
                summary,
                body: String::new(),
                author,
                time: now(),
                co_authors: Vec::new(),
            },
        );
        repo.move_head(w, new_sha);
        done("Merged branch")
    }

    fn rebase(&mut self, path: &Path, base: &str) -> Vec<BgEvent> {
        let Some((r, w)) = self.at(path) else {
            return failed("That repository is gone.");
        };
        let repo = &self.demo.repos[r];
        let (Some(head), Some(onto)) = (repo.head_sha(w), repo.rev(base)) else {
            return failed(format!("There's no branch named {base}."));
        };
        let theirs = repo.ancestors(&onto);
        if theirs.contains(&head) {
            return self.merge(path, base, false);
        }
        let mut mine: Vec<&DemoCommit> = repo
            .ancestors(&head)
            .iter()
            .filter(|sha| !theirs.contains(*sha))
            .map(|sha| &repo.commits[sha])
            .collect();
        mine.sort_by_key(|c| c.time);
        let picks: Vec<String> = mine.iter().map(|c| c.sha.clone()).collect();
        let new_shas: Vec<String> = picks
            .iter()
            .map(|sha| format!("rebase {sha} onto {onto}"))
            .collect::<Vec<_>>()
            .iter()
            .map(|seed| self.sha(seed))
            .collect();
        let repo = &mut self.demo.repos[r];
        let mut tip = onto.clone();
        let mut tree = repo.tree_at(Some(&onto));
        let mut made = Vec::new();
        for (sha, new_sha) in picks.iter().zip(new_shas) {
            let commit = &repo.commits[sha];
            if commit.parents.len() > 1 {
                continue;
            }
            tree = match three_way(
                &repo.tree_at(commit.parents.first().map(String::as_str)),
                &tree,
                &commit.tree,
            ) {
                Ok(tree) => tree,
                Err(paths) => return conflict(&format!("Rebasing onto {base}"), &paths),
            };
            made.push(DemoCommit {
                sha: new_sha.clone(),
                parents: vec![tip.clone()],
                tree: tree.clone(),
                summary: commit.summary.clone(),
                body: commit.body.clone(),
                author: commit.author.clone(),
                time: commit.time,
                co_authors: commit.co_authors.clone(),
            });
            tip = new_sha;
        }
        let old = repo.tree_at(Some(&head));
        if let Err(paths) = repo.switch_trees(w, &old, &tree) {
            return conflict(&format!("Rebasing onto {base}"), &paths);
        }
        for commit in made {
            repo.commits.insert(commit.sha.clone(), commit);
        }
        repo.move_head(w, tip);
        done("Rebased branch")
    }

    /// A new repository, as Create Repository makes it: README, .gitignore and LICENSE in one
    /// first commit.
    fn init(&mut self, opts: InitRepoOptions) -> Vec<BgEvent> {
        if self.at(&opts.path).is_some() {
            return failed(format!(
                "A repository already exists at {}.",
                opts.path.display()
            ));
        }
        let mut tree = Tree::new();
        if opts.init_readme {
            tree.insert(
                "README.md".into(),
                format!("# {}\n\n{}\n", opts.name, opts.description).into(),
            );
        }
        if let Some(content) =
            remote_ops::gitignore_template_content(opts.gitignore_template.as_deref())
        {
            tree.insert(".gitignore".into(), content.into());
        }
        if let Some(content) =
            remote_ops::license_template_content(opts.license_template.as_deref())
        {
            tree.insert("LICENSE".into(), content.into());
        }
        let time = now();
        let path = opts.path.to_string_lossy().into_owned();
        let mut meta = Repository {
            id: RepoId(path.clone()),
            path: opts.path.clone(),
            name: opts.name.clone(),
            alias: None,
            host: RepoHost::Other,
            remote_url: None,
            is_private: true,
            is_fork: false,
            parent_full_name: None,
            fork_behavior: ForkBehavior::default(),
            default_branch: opts.default_branch.clone(),
            missing: false,
            last_opened_epoch: time,
            last_fetched_epoch: None,
            cached_dirty: false,
            cached_branch: opts.default_branch.clone(),
            cached_ahead: 0,
            cached_behind: 0,
            origin_mirror_status: None,
        };
        let mut repo = DemoRepo::new(meta.clone(), &ALEX);
        repo.worktrees.push(DemoWorktree {
            path: opts.path.clone(),
            head: Head::Branch(opts.default_branch.clone()),
            work: tree.clone(),
            lock: None,
        });
        if !tree.is_empty() {
            let sha = self.sha(&format!("init {path}"));
            repo.commits.insert(
                sha.clone(),
                DemoCommit {
                    sha: sha.clone(),
                    parents: Vec::new(),
                    tree,
                    summary: "Initial commit".into(),
                    body: String::new(),
                    author: repo.user.clone(),
                    time,
                    co_authors: Vec::new(),
                },
            );
            repo.branches.insert(opts.default_branch.clone(), sha);
        }
        meta.cached_dirty = false;
        self.demo.repos.push(repo);
        vec![
            BgEvent::RepoAdded(meta),
            BgEvent::ActionSucceeded {
                message: "Created repository".into(),
                refresh: false,
            },
        ]
    }
}

impl DemoRepo {
    /// A commit named by a local branch, a remote branch, a tag or a (short) SHA.
    fn rev(&self, name: &str) -> Option<String> {
        self.branches
            .get(name)
            .or_else(|| self.remotes.get(name))
            .or_else(|| {
                self.tags
                    .iter()
                    .find(|(tag, _)| tag == name)
                    .map(|(_, sha)| sha)
            })
            .cloned()
            .or_else(|| {
                (name.len() >= 7)
                    .then(|| {
                        self.commits
                            .keys()
                            .find(|sha| sha.starts_with(name))
                            .cloned()
                    })
                    .flatten()
            })
    }

    fn branch_name(&self, wt: usize) -> Option<String> {
        match &self.worktrees[wt].head {
            Head::Branch(name) => Some(name.clone()),
            Head::Detached(_) => None,
        }
    }

    /// Points the worktree's branch (or detached HEAD) at `sha`; the files on disk stay.
    fn move_head(&mut self, wt: usize, sha: String) {
        match self.worktrees[wt].head.clone() {
            Head::Branch(name) => {
                self.branches.insert(name, sha);
            }
            Head::Detached(_) => self.worktrees[wt].head = Head::Detached(sha),
        }
    }

    /// The worktree's untracked files.
    fn untracked(&self, wt: usize) -> Tree {
        let head = self.tree_at(self.head_sha(wt).as_deref());
        self.worktrees[wt]
            .work
            .iter()
            .filter(|(path, _)| !head.contains_key(*path))
            .map(|(p, c)| (p.clone(), c.clone()))
            .collect()
    }

    /// Moves the files on disk from HEAD's tree to `sha`'s, carrying local changes along as
    /// `git checkout` does; the paths that block it if a changed file differs between the two.
    fn switch_tree(&mut self, wt: usize, sha: &str) -> std::result::Result<(), Vec<String>> {
        let to = self.tree_at(Some(sha));
        self.switch_to_tree(wt, &to)
    }

    fn switch_to_tree(&mut self, wt: usize, to: &Tree) -> std::result::Result<(), Vec<String>> {
        let from = self.tree_at(self.head_sha(wt).as_deref());
        self.switch_trees(wt, &from, to)
    }

    fn switch_trees(
        &mut self,
        wt: usize,
        from: &Tree,
        to: &Tree,
    ) -> std::result::Result<(), Vec<String>> {
        let work = three_way(from, &self.worktrees[wt].work, to)?;
        self.worktrees[wt].work = work;
        Ok(())
    }

    /// HEAD and `theirs` merged over their merge base, a whole file at a time.
    fn merged_tree(&self, head: &str, theirs: &str) -> std::result::Result<Tree, Vec<String>> {
        let ours = self.ancestors(head);
        let base = self
            .ancestors(theirs)
            .into_iter()
            .filter(|sha| ours.contains(sha))
            .max_by_key(|sha| self.commits[sha].time);
        three_way(
            &self.tree_at(base.as_deref()),
            &self.tree_at(Some(head)),
            &self.tree_at(Some(theirs)),
        )
    }

    fn stash(&mut self, wt: usize, branch: &str, now: i64) -> bool {
        let Some(base) = self.head_sha(wt) else {
            return false;
        };
        let head = self.tree_at(Some(&base));
        let work = std::mem::replace(&mut self.worktrees[wt].work, head);
        if self.worktrees[wt].work == work {
            return false;
        }
        // `git stash push`: the newest is stash@{0}.
        self.stashes.insert(
            0,
            DemoStash {
                branch: branch.to_string(),
                message: String::new(),
                time: now,
                base,
                tree: work,
            },
        );
        true
    }

    fn switch(
        &mut self,
        wt: usize,
        name: &str,
        is_remote: bool,
        stash_first: bool,
        now: i64,
    ) -> Vec<BgEvent> {
        let local = if is_remote {
            name.split_once('/')
                .map_or(name, |(_, short)| short)
                .to_string()
        } else {
            name.to_string()
        };
        if let Some(worktree) = self
            .worktrees
            .iter()
            .enumerate()
            .find(|(i, w)| *i != wt && w.head == Head::Branch(local.clone()))
            .map(|(_, w)| w)
        {
            return failed(format!(
                "{local} is already checked out at {}.",
                worktree.path.display()
            ));
        }
        let (tip, create_tracking) = match self.branches.get(&local) {
            Some(tip) => (tip.clone(), false),
            None => {
                let Some(tip) = self.remotes.get(name).cloned() else {
                    return failed(format!("There's no branch named {name}."));
                };
                (tip, true)
            }
        };
        if stash_first {
            let current = self.branch_name(wt).unwrap_or_else(|| "HEAD".into());
            let _ = self.stash(wt, &current, now);
        }
        if let Err(paths) = self.switch_tree(wt, &tip) {
            return failed(format!(
                "Your changes to {} would be overwritten by switching to {local}. Commit or stash them first.",
                paths.join(", ")
            ));
        }
        if create_tracking {
            self.branches.insert(local.clone(), tip);
            self.upstreams.insert(local.clone(), name.to_string());
        }
        self.worktrees[wt].head = Head::Branch(local);
        done("Switched branch")
    }
}

/// `ours` with what changed from `base` to `theirs` applied, a whole file at a time; the paths
/// both sides changed differently, when there are any.
fn three_way(base: &Tree, ours: &Tree, theirs: &Tree) -> std::result::Result<Tree, Vec<String>> {
    let mut out = ours.clone();
    let mut conflicts = Vec::new();
    let paths: BTreeSet<&String> = base
        .keys()
        .chain(ours.keys())
        .chain(theirs.keys())
        .collect();
    for path in paths {
        let (b, o, t) = (base.get(path), ours.get(path), theirs.get(path));
        if o == t || b == t {
            continue;
        }
        if b == o {
            match t {
                Some(content) => {
                    out.insert(path.clone(), content.clone());
                }
                None => {
                    out.remove(path);
                }
            }
        } else {
            conflicts.push(path.clone());
        }
    }
    if conflicts.is_empty() {
        Ok(out)
    } else {
        Err(conflicts)
    }
}

fn restore(work: &mut Tree, head: &Tree, path: &str) {
    match head.get(path) {
        Some(content) => {
            work.insert(path.to_string(), content.clone());
        }
        None => {
            work.remove(path);
        }
    }
}

fn repo_remotes(repo: &DemoRepo) -> Vec<RemoteInfo> {
    match &repo.meta.remote_url {
        Some(url) => vec![RemoteInfo {
            name: "origin".into(),
            fetch_url: url.clone(),
            push_url: url.clone(),
        }],
        None => Vec::new(),
    }
}

fn stash_index(stash_ref: &str) -> Option<usize> {
    stash_ref
        .strip_prefix("stash@{")
        .and_then(|rest| rest.strip_suffix('}'))
        .and_then(|n| n.parse().ok())
}

/// The file with only the selected lines of its diff applied (`invert`: the working file with
/// the selected lines taken back out), read against the diff the native engine stages from
/// (three lines of context, whitespace shown), so the flat indices mean the same lines.
fn with_selection(
    file: &FileChange,
    old: &str,
    new: &str,
    selection: &LineSelection,
    invert: bool,
) -> String {
    let diff = demo::text_diff(file, old, new, false, 3);
    let FileDiffKind::Text { hunks, .. } = &diff.kind else {
        return if invert {
            new.to_string()
        } else {
            old.to_string()
        };
    };
    let base: Vec<&str> = if invert {
        new.lines().collect()
    } else {
        old.lines().collect()
    };
    let mut out: Vec<&str> = Vec::with_capacity(base.len());
    let mut at = 0usize;
    for line in hunks.iter().flat_map(|hunk| &hunk.lines) {
        let picked = selection.is_line_selected(line.flat_index);
        let number = if invert { line.new_line } else { line.old_line };
        if let Some(number) = number {
            let Some(index) = (number as usize).checked_sub(1) else {
                continue;
            };
            out.extend(base.get(at..index).unwrap_or_default());
            at = index + 1;
        }
        let keep = match (line.kind, invert) {
            (DiffLineKind::Context, _) => true,
            // Staging: a removed line stays unless picked, an added one comes in when picked.
            (DiffLineKind::Removed, false) | (DiffLineKind::Added, true) => !picked,
            (DiffLineKind::Added, false) | (DiffLineKind::Removed, true) => picked,
            (DiffLineKind::HunkHeader, _) => false,
        };
        if keep {
            out.push(&line.text);
        }
    }
    out.extend(base.get(at..).unwrap_or_default());
    let mut text = out.join("\n");
    if !text.is_empty() {
        text.push('\n');
    }
    text
}
