//! Branch management (list, create, switch, rename, delete, merge, squash-merge, rebase,
//! merge-tree conflict preview) and full Git Worktree management.

use std::path::{Component, Path, PathBuf};

use crate::git::git_exec::{self, DEFAULT_TIMEOUT, GitOutput, NETWORK_TIMEOUT};
use crate::git::model::{
    AheadBehind, Branch, BranchKind, ConflictFile, ConflictResolution, FileStatusKind, GitError,
    MergeTreePreview, Result, WorktreeInfo,
};

/// Upper bound on conflicted file size read into memory for `ConflictResolution::Both`.
const MAX_CONFLICT_MERGE_BYTES: u64 = 16 * 1024 * 1024;

/// List all local and remote branches sorted by recency with ahead/behind counts.
pub fn list_branches(repo_path: &Path, default_branch: &str) -> Result<Vec<Branch>> {
    let output = git_exec::run_git(
        repo_path,
        &[
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname)%1f%(refname:short)%1f%(objectname:short)%1f%(committerdate:unix)%1f%(authorname)%1f%(upstream:short)%1f%(HEAD)%1f%(upstream:track)%1f%(symref)",
            "refs/heads",
            "refs/remotes",
        ],
        DEFAULT_TIMEOUT,
    )?;

    let mut branches = Vec::new();
    for line in output.stdout_str().lines() {
        let fields: Vec<&str> = line.split('\u{1f}').collect();
        if fields.len() < 9 {
            continue;
        }
        let refname = fields[0];
        let kind = if refname.starts_with("refs/heads/") {
            BranchKind::Local
        } else if refname.starts_with("refs/remotes/") {
            BranchKind::Remote
        } else {
            continue;
        };
        let symref = fields[8].trim();
        // `origin/HEAD` is a symbolic ref pointing at the remote's default branch.
        if kind == BranchKind::Remote && refname.ends_with("/HEAD") && !symref.is_empty() {
            continue;
        }

        let name = fields[1].to_string();
        let short_name = match kind {
            BranchKind::Local => name.clone(),
            BranchKind::Remote => name
                .split_once('/')
                .map(|(_, short)| short)
                .unwrap_or(name.as_str())
                .to_string(),
        };
        let is_default = kind == BranchKind::Local && short_name == default_branch;
        let upstream = match fields[5].trim() {
            "" => None,
            upstream => Some(upstream.to_string()),
        };

        branches.push(Branch {
            name,
            short_name,
            kind,
            upstream,
            tip_sha: fields[2].trim().to_string(),
            tip_timestamp: fields[3].trim().parse().unwrap_or(0),
            tip_author: fields[4].to_string(),
            is_head: fields[6].trim() == "*",
            is_default,
            ahead_behind: parse_ahead_behind(fields[7]),
        });
    }
    Ok(branches)
}

/// Create a new branch starting at `start_point` (branch name or SHA) and check it out.
pub fn create_branch(repo_path: &Path, name: &str, start_point: Option<&str>) -> Result<()> {
    let name = sanitize_branch_name(name);
    if name.is_empty() {
        return Err(GitError::InvalidInput(
            "branch name cannot be empty".to_string(),
        ));
    }
    git_exec::validate_ref_name(&name)?;
    let mut args = vec!["checkout", "-b", name.as_str()];
    if let Some(start_point) = start_point {
        git_exec::validate_ref_name(start_point)?;
        args.push(start_point);
    }
    git_exec::run_git(repo_path, &args, DEFAULT_TIMEOUT)?;
    Ok(())
}

/// Switch to an existing local or remote branch. If `stash_first` is true, stashes changes
/// tagged for the leaving branch before checkout; if false, brings uncommitted changes along.
pub fn switch_branch(
    repo_path: &Path,
    branch_name: &str,
    is_remote: bool,
    stash_first: bool,
) -> Result<()> {
    git_exec::validate_ref_name(branch_name)?;
    let remote_target = if is_remote {
        let (remote, local) = split_remote_branch(repo_path, branch_name)?;
        git_exec::validate_ref_name(&local)?;
        let local_ref = format!("refs/heads/{local}");
        let existing = git_exec::run_git_allow_fail(
            repo_path,
            &["show-ref", "--verify", "--quiet", &local_ref],
            DEFAULT_TIMEOUT,
        )?;
        let has_local = existing.exit_code == 0;
        if has_local
            && let Some(expected_remote) = remote.as_deref()
            && let Some(tracked_remote) =
                git_exec::get_config(Some(repo_path), &format!("branch.{local}.remote"))
            && !tracked_remote.is_empty()
            && tracked_remote != expected_remote
        {
            return Err(GitError::InvalidInput(format!(
                "local branch '{local}' tracks remote '{tracked_remote}', not '{expected_remote}'"
            )));
        }
        Some((local, has_local))
    } else {
        None
    };

    let prior_stash = if stash_first {
        let before = stash_top_sha(repo_path)?;
        let current = current_branch(repo_path).unwrap_or_else(|_| "HEAD".to_string());
        crate::git::commit_ops::stash_all_changes(repo_path, &current)?;
        Some(before)
    } else {
        None
    };

    let checkout_result = match remote_target {
        None => git_exec::run_git(repo_path, &["checkout", branch_name], DEFAULT_TIMEOUT),
        Some((local_name, true)) => {
            git_exec::run_git(repo_path, &["checkout", &local_name], DEFAULT_TIMEOUT)
        }
        Some((local_name, false)) => git_exec::run_git(
            repo_path,
            &["checkout", "-b", &local_name, "--track", branch_name],
            DEFAULT_TIMEOUT,
        ),
    };

    if let Err(err) = checkout_result {
        if let Some(before) = prior_stash
            && let Ok(Some(after)) = stash_top_sha(repo_path)
            && before.as_deref() != Some(after.as_str())
        {
            drop(crate::git::commit_ops::restore_stash(repo_path, 0, true));
        }
        return Err(err);
    }
    Ok(())
}

/// Rename a local branch.
pub fn rename_branch(repo_path: &Path, old_name: &str, new_name: &str) -> Result<()> {
    git_exec::validate_ref_name(old_name)?;
    git_exec::validate_ref_name(new_name)?;
    git_exec::run_git(
        repo_path,
        &["branch", "-m", old_name, new_name],
        DEFAULT_TIMEOUT,
    )?;
    Ok(())
}

/// Delete a local branch (and optionally its remote tracking branch).
pub fn delete_branch(
    repo_path: &Path,
    branch_name: &str,
    force: bool,
    delete_remote: bool,
) -> Result<()> {
    git_exec::validate_ref_name(branch_name)?;
    let remote_target = if delete_remote {
        let remote = git_exec::get_config(Some(repo_path), &format!("branch.{branch_name}.remote"))
            .filter(|remote| !remote.is_empty() && remote != ".");
        let merge = git_exec::get_config(Some(repo_path), &format!("branch.{branch_name}.merge"));
        let remote_branch = merge
            .as_deref()
            .and_then(|merge_ref| merge_ref.strip_prefix("refs/heads/"))
            .filter(|branch| !branch.is_empty());
        let (Some(remote), Some(remote_branch)) = (remote, remote_branch) else {
            return Err(GitError::InvalidInput(format!(
                "branch '{branch_name}' does not track a remote branch"
            )));
        };
        let remote_branch = remote_branch.to_string();
        git_exec::validate_ref_name(&remote)?;
        git_exec::validate_ref_name(&remote_branch)?;
        if is_checked_out_branch(repo_path, branch_name)? {
            return Err(GitError::InvalidInput(
                "cannot delete the currently checked-out branch".to_string(),
            ));
        }
        Some((remote, remote_branch))
    } else {
        None
    };
    // Delete the remote branch first so a failed network call preserves local branch and config.
    if let Some((remote, remote_branch)) = remote_target {
        let local_ref = format!("refs/heads/{branch_name}");
        if let Some(worktree) = list_worktrees(repo_path)?.into_iter().find(|wt| {
            wt.branch.as_deref() == Some(branch_name)
                || wt.branch.as_deref() == Some(local_ref.as_str())
        }) {
            return Err(GitError::InvalidInput(format!(
                "cannot delete branch '{branch_name}' because it is checked out in worktree '{}'",
                worktree.path.display()
            )));
        }
        if !force {
            let upstream_ref = format!("refs/remotes/{remote}/{remote_branch}");
            let is_ancestor = |target: &str| -> Result<bool> {
                Ok(git_exec::run_git_allow_fail(
                    repo_path,
                    &["merge-base", "--is-ancestor", &local_ref, target],
                    DEFAULT_TIMEOUT,
                )?
                .exit_code
                    == 0)
            };
            if !is_ancestor("HEAD")? && !is_ancestor(&upstream_ref)? {
                return Err(GitError::InvalidInput(format!(
                    "branch '{branch_name}' is not fully merged; force delete to proceed"
                )));
            }
        }
        git_exec::run_git(
            repo_path,
            &["push", &remote, "--delete", "--", &remote_branch],
            NETWORK_TIMEOUT,
        )?;
    }
    let flag = if force { "-D" } else { "-d" };
    git_exec::run_git(
        repo_path,
        &["branch", flag, "--", branch_name],
        DEFAULT_TIMEOUT,
    )?;
    Ok(())
}

/// Preview merging `source_branch` into current HEAD using `git merge-tree --write-tree`.
pub fn preview_merge(repo_path: &Path, source_branch: &str) -> Result<MergeTreePreview> {
    git_exec::validate_ref_name(source_branch)?;
    let target_branch = current_branch(repo_path)?;
    let range = format!("HEAD..{source_branch}");
    let commits_to_merge = count_commits(repo_path, &range)?;
    if commits_to_merge == 0 {
        return Ok(MergeTreePreview {
            target_branch,
            source_branch: source_branch.to_string(),
            commits_to_merge,
            conflicting_files: Vec::new(),
            is_already_up_to_date: true,
        });
    }

    let conflicting_files = merge_tree_conflicts(repo_path, "HEAD", source_branch)?;
    Ok(MergeTreePreview {
        target_branch,
        source_branch: source_branch.to_string(),
        commits_to_merge,
        conflicting_files,
        is_already_up_to_date: false,
    })
}

/// Preview rebasing the current branch onto `base_branch` using `git merge-tree --write-tree`.
pub fn preview_rebase(repo_path: &Path, base_branch: &str) -> Result<MergeTreePreview> {
    git_exec::validate_ref_name(base_branch)?;
    let target_branch = current_branch(repo_path)?;
    let range = format!("{base_branch}..HEAD");
    let commits_to_merge = count_commits(repo_path, &range)?;
    if commits_to_merge == 0 {
        return Ok(MergeTreePreview {
            target_branch,
            source_branch: base_branch.to_string(),
            commits_to_merge,
            conflicting_files: Vec::new(),
            is_already_up_to_date: true,
        });
    }

    let conflicting_files = merge_tree_conflicts(repo_path, base_branch, "HEAD")?;
    Ok(MergeTreePreview {
        target_branch,
        source_branch: base_branch.to_string(),
        commits_to_merge,
        conflicting_files,
        is_already_up_to_date: false,
    })
}

/// Merge `source_branch` into current branch (normal or squash-and-merge).
pub fn merge_branch(repo_path: &Path, source_branch: &str, squash: bool) -> Result<()> {
    git_exec::validate_ref_name(source_branch)?;
    let mut args = vec!["merge"];
    if squash {
        args.push("--squash");
    }
    args.push(source_branch);
    let output = git_exec::run_git_allow_fail(repo_path, &args, DEFAULT_TIMEOUT)?;
    if output.exit_code != 0 {
        return Err(git_failure(repo_path, &args, &output));
    }
    if squash {
        // `--squash` only stages the merged changes, and an already up-to-date branch stages
        // nothing, so commit only when the merge actually staged something.
        let staged = git_exec::run_git_allow_fail(
            repo_path,
            &["diff", "--cached", "--quiet"],
            DEFAULT_TIMEOUT,
        )?;
        if staged.exit_code != 0 {
            git_exec::run_git_with_stdin_env(
                repo_path,
                &["commit", "--no-edit"],
                None,
                &[("GIT_EDITOR", "true")],
                DEFAULT_TIMEOUT,
            )?;
        }
    }
    Ok(())
}

/// Rebase current branch onto `base_branch`.
pub fn rebase_branch(repo_path: &Path, base_branch: &str) -> Result<()> {
    git_exec::validate_ref_name(base_branch)?;
    let args = ["rebase", base_branch];
    let output = git_exec::run_git_allow_fail(repo_path, &args, DEFAULT_TIMEOUT)?;
    if output.exit_code == 0 {
        return Ok(());
    }
    Err(git_failure(repo_path, &args, &output))
}

/// Continue or abort an in-progress merge, rebase, cherry-pick, or revert.
pub fn continue_operation(
    repo_path: &Path,
    op: &crate::git::model::RepoOperationState,
) -> Result<()> {
    let Some(args) = operation_command(op, "--continue") else {
        return Err(GitError::InvalidInput(
            "no operation in progress to continue".to_string(),
        ));
    };
    let is_rebase = matches!(op, crate::git::model::RepoOperationState::Rebasing { .. });
    let pending_editor = if is_rebase {
        crate::git::commit_ops::pending_message_editor(repo_path)?
    } else {
        None
    };
    let editor = pending_editor.as_ref().map_or(
        "true",
        crate::git::commit_ops::PendingMessageEditor::env_value,
    );
    let output = git_exec::run_git_with_stdin_env_allow_fail(
        repo_path,
        &args,
        None,
        &[("GIT_EDITOR", editor)],
        DEFAULT_TIMEOUT,
    )?;
    if output.exit_code == 0 {
        if is_rebase {
            crate::git::commit_ops::clear_pending_message(repo_path);
        }
        return Ok(());
    }
    Err(git_failure(repo_path, &args, &output))
}

pub fn abort_operation(repo_path: &Path, op: &crate::git::model::RepoOperationState) -> Result<()> {
    let Some(args) = operation_command(op, "--abort") else {
        return Err(GitError::InvalidInput(
            "no operation in progress to abort".to_string(),
        ));
    };
    let is_rebase = matches!(op, crate::git::model::RepoOperationState::Rebasing { .. });
    let output = git_exec::run_git_with_stdin_env_allow_fail(
        repo_path,
        &args,
        None,
        &[("GIT_EDITOR", "true")],
        DEFAULT_TIMEOUT,
    )?;
    if output.exit_code == 0 {
        if is_rebase {
            crate::git::commit_ops::clear_pending_message(repo_path);
        }
        return Ok(());
    }
    Err(git_failure(repo_path, &args, &output))
}

/// Resolve a conflicted file using the chosen strategy and stage the result.
pub fn resolve_conflict_with(repo_path: &Path, path: &str, mode: ConflictResolution) -> Result<()> {
    match mode {
        ConflictResolution::Ours => resolve_conflict_side(repo_path, path, false),
        ConflictResolution::Theirs => resolve_conflict_side(repo_path, path, true),
        ConflictResolution::Both => {
            let rel_path = crate::git::commit_ops::validate_relative_path(path)?;
            let full_path = repo_path.join(&rel_path);
            let metadata = std::fs::symlink_metadata(&full_path)?;
            if !metadata.file_type().is_file() {
                return Err(GitError::InvalidInput(format!(
                    "refusing to resolve conflict on non-regular file: {path}"
                )));
            }
            if metadata.len() > MAX_CONFLICT_MERGE_BYTES {
                return Err(GitError::InvalidInput(
                    "conflict file is too large to auto-merge".to_string(),
                ));
            }
            let canon_repo = std::fs::canonicalize(repo_path)?;
            let canon_full = std::fs::canonicalize(&full_path)?;
            if !canon_full.starts_with(&canon_repo) {
                return Err(GitError::InvalidInput(format!(
                    "path escapes repository: {path}"
                )));
            }
            let content = std::fs::read_to_string(&canon_full)?;
            let merged = merge_conflict_both(&content);
            std::fs::write(&canon_full, merged)?;
            git_exec::run_git(repo_path, &["add", "--", path], DEFAULT_TIMEOUT)?;
            Ok(())
        }
        ConflictResolution::MarkResolved => {
            git_exec::run_git(repo_path, &["add", "--", path], DEFAULT_TIMEOUT)?;
            Ok(())
        }
    }
}

/// Resolve a conflicted file by taking `ours` or `theirs` and staging it.
pub fn resolve_conflict(repo_path: &Path, path: &str, use_theirs: bool) -> Result<()> {
    let mode = if use_theirs {
        ConflictResolution::Theirs
    } else {
        ConflictResolution::Ours
    };
    resolve_conflict_with(repo_path, path, mode)
}

/// Resolve a conflicted file by taking `ours` or `theirs` and staging it.
pub fn resolve_conflict_side(repo_path: &Path, rel_path: &str, use_theirs: bool) -> Result<()> {
    // A side that deleted the file has no blob to check out; honoring it removes the path.
    if chosen_side_deleted(repo_path, rel_path, use_theirs)? {
        git_exec::run_git(repo_path, &["rm", "--", rel_path], DEFAULT_TIMEOUT)?;
        return Ok(());
    }
    let side = if use_theirs { "--theirs" } else { "--ours" };
    git_exec::run_git(
        repo_path,
        &["checkout", side, "--", rel_path],
        DEFAULT_TIMEOUT,
    )?;
    git_exec::run_git(repo_path, &["add", "--", rel_path], DEFAULT_TIMEOUT)?;
    Ok(())
}

/// Sanitize a proposed branch name (spaces -> hyphens, strip invalid ref chars).
pub fn sanitize_branch_name(input: &str) -> String {
    let mut name = String::with_capacity(input.len());
    let mut last_was_dot = false;
    for ch in input.trim().chars() {
        let ch = if ch == ' ' || ch == '\t' { '-' } else { ch };
        if matches!(ch, '~' | '^' | ':' | '?' | '*' | '[' | '\\') {
            continue;
        }
        if ch == '.' {
            if last_was_dot {
                continue;
            }
            last_was_dot = true;
        } else {
            last_was_dot = false;
        }
        name.push(ch);
    }
    name.trim_matches(['/', '.', '-']).to_string()
}

/// List all Git worktrees via `git worktree list --porcelain`.
pub fn list_worktrees(repo_path: &Path) -> Result<Vec<WorktreeInfo>> {
    let output = git_exec::run_git(
        repo_path,
        &["worktree", "list", "--porcelain"],
        DEFAULT_TIMEOUT,
    )?;
    let mut worktrees: Vec<WorktreeInfo> = Vec::new();
    let mut current: Option<WorktreeInfo> = None;

    for line in output.stdout_str().lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            if let Some(worktree) = current.take() {
                worktrees.push(worktree);
            }
            let path = PathBuf::from(path.trim_end_matches(['\r', '\n']));
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            current = Some(WorktreeInfo {
                name,
                path,
                branch: None,
                head_sha: String::new(),
                is_main: worktrees.is_empty(),
                is_bare: false,
                is_detached: false,
                is_locked: false,
                lock_reason: None,
                is_prunable: false,
                missing: false,
            });
            continue;
        }

        let Some(worktree) = current.as_mut() else {
            continue;
        };
        if let Some(sha) = line.strip_prefix("HEAD ") {
            worktree.head_sha = sha.trim().to_string();
        } else if let Some(branch) = line.strip_prefix("branch ") {
            let branch = branch.trim();
            worktree.branch = Some(
                branch
                    .strip_prefix("refs/heads/")
                    .unwrap_or(branch)
                    .to_string(),
            );
        } else if line == "bare" {
            worktree.is_bare = true;
        } else if line == "detached" {
            worktree.is_detached = true;
        } else if let Some(reason) = line.strip_prefix("locked") {
            worktree.is_locked = true;
            let reason = reason.trim();
            worktree.lock_reason = if reason.is_empty() {
                None
            } else {
                Some(reason.to_string())
            };
        } else if line.starts_with("prunable") {
            worktree.is_prunable = true;
        }
    }
    if let Some(worktree) = current {
        worktrees.push(worktree);
    }
    for worktree in &mut worktrees {
        worktree.missing = !worktree.path.exists();
    }
    Ok(worktrees)
}

/// Create a new linked worktree at `target_path` on `branch_name` (creating branch if `create_branch`).
pub fn create_worktree(
    repo_path: &Path,
    target_path: &Path,
    branch_name: &str,
    create_new_branch: bool,
    start_point: Option<&str>,
) -> Result<WorktreeInfo> {
    git_exec::validate_ref_name(branch_name)?;
    let target = path_to_utf8(target_path)?;
    reject_leading_dash(target, "worktree path")?;
    let mut args: Vec<&str> = vec!["worktree", "add"];
    if create_new_branch {
        args.push("-b");
        args.push(branch_name);
    }
    args.push(target);
    if create_new_branch {
        if let Some(start_point) = start_point {
            git_exec::validate_ref_name(start_point)?;
            args.push(start_point);
        }
    } else {
        args.push(branch_name);
    }
    git_exec::run_git(repo_path, &args, DEFAULT_TIMEOUT)?;

    let resolved_target = repo_path.join(target_path);
    list_worktrees(repo_path)?
        .into_iter()
        .find(|worktree| paths_match(&worktree.path, &resolved_target))
        .ok_or_else(|| {
            GitError::InvalidInput(format!(
                "worktree not found after creation: {}",
                target_path.display()
            ))
        })
}

/// Move / rename a linked worktree to a new folder path.
pub fn rename_worktree(repo_path: &Path, old_path: &Path, new_name: &str) -> Result<PathBuf> {
    let mut components = Path::new(new_name).components();
    let is_single_normal = !new_name.is_empty()
        && !new_name.contains(['/', '\\'])
        && matches!(components.next(), Some(Component::Normal(_)))
        && components.next().is_none();
    if !is_single_normal {
        return Err(GitError::InvalidInput(format!(
            "invalid worktree name: {new_name}"
        )));
    }
    reject_leading_dash(new_name, "worktree name")?;
    let parent = old_path.parent().ok_or_else(|| {
        GitError::InvalidInput(format!(
            "worktree path has no parent: {}",
            old_path.display()
        ))
    })?;
    let new_path = parent.join(new_name);
    let old = path_to_utf8(old_path)?;
    let new = path_to_utf8(&new_path)?;
    reject_leading_dash(old, "worktree path")?;
    reject_leading_dash(new, "worktree path")?;
    git_exec::run_git(repo_path, &["worktree", "move", old, new], DEFAULT_TIMEOUT)?;
    Ok(new_path)
}

/// Remove a linked worktree (including one whose directory is already missing).
pub fn delete_worktree(repo_path: &Path, worktree_path: &Path, force: bool) -> Result<()> {
    let path = path_to_utf8(worktree_path)?;
    reject_leading_dash(path, "worktree path")?;
    let resolved_path = repo_path.join(worktree_path);
    let entry = list_worktrees(repo_path)?
        .into_iter()
        .find(|worktree| paths_match(&worktree.path, &resolved_path));
    let is_missing = !resolved_path.exists() && resolved_path.symlink_metadata().is_err();
    if is_missing {
        let Some(entry) = entry.as_ref() else {
            return Err(GitError::InvalidInput(format!(
                "worktree not found: {}",
                worktree_path.display()
            )));
        };
        if entry.is_locked && !force {
            return Err(GitError::InvalidInput(
                "worktree is locked; force removal to delete it".to_string(),
            ));
        }
    }
    let mut args: Vec<&str> = vec!["worktree", "remove"];
    if force {
        if entry.as_ref().is_some_and(|worktree| worktree.is_locked) {
            args.push("-f");
            args.push("-f");
        } else {
            args.push("--force");
        }
    } else if is_missing {
        // Git refuses to remove a missing worktree without `--force`.
        args.push("--force");
    }
    args.push(path);
    git_exec::run_git(repo_path, &args, DEFAULT_TIMEOUT)?;
    Ok(())
}

/// Lock or unlock a linked worktree.
pub fn set_worktree_locked(
    repo_path: &Path,
    worktree_path: &Path,
    lock: bool,
    reason: Option<&str>,
) -> Result<()> {
    let path = path_to_utf8(worktree_path)?;
    reject_leading_dash(path, "worktree path")?;
    if !lock {
        git_exec::run_git(repo_path, &["worktree", "unlock", path], DEFAULT_TIMEOUT)?;
        return Ok(());
    }
    let mut args: Vec<&str> = vec!["worktree", "lock"];
    if let Some(reason) = reason.filter(|reason| !reason.trim().is_empty()) {
        reject_leading_dash(reason, "lock reason")?;
        args.push("--reason");
        args.push(reason);
    }
    args.push(path);
    git_exec::run_git(repo_path, &args, DEFAULT_TIMEOUT)?;
    Ok(())
}

/// Prune stale worktree administrative files and return verbose git output.
pub fn prune_worktrees(repo_path: &Path) -> Result<String> {
    let output = git_exec::run_git(repo_path, &["worktree", "prune", "-v"], DEFAULT_TIMEOUT)?;
    let stdout = output.stdout_str();
    let stdout = stdout.trim();
    let stderr = output.stderr.trim();
    let combined = match (stdout.is_empty(), stderr.is_empty()) {
        (true, true) => String::new(),
        (false, true) => stdout.to_string(),
        (true, false) => stderr.to_string(),
        (false, false) => format!("{stdout}\n{stderr}"),
    };
    if combined.is_empty() {
        Ok("No prunable worktrees found.".to_string())
    } else {
        Ok(combined)
    }
}

/// Parse `%(upstream:track)` output such as `[ahead 2, behind 1]` into counts.
fn parse_ahead_behind(track: &str) -> Option<AheadBehind> {
    let inner = track.trim().strip_prefix('[')?.strip_suffix(']')?;
    let mut ahead_behind = AheadBehind::default();
    let mut has_counts = false;
    for part in inner.split(',') {
        let part = part.trim();
        if let Some(ahead) = part.strip_prefix("ahead ")
            && let Ok(ahead) = ahead.trim().parse::<u32>()
        {
            ahead_behind.ahead = ahead;
            has_counts = true;
        } else if let Some(behind) = part.strip_prefix("behind ")
            && let Ok(behind) = behind.trim().parse::<u32>()
        {
            ahead_behind.behind = behind;
            has_counts = true;
        }
    }
    has_counts.then_some(ahead_behind)
}

/// Name of the currently checked out branch, or `HEAD` when detached.
fn current_branch(repo_path: &Path) -> Result<String> {
    let output = git_exec::run_git(
        repo_path,
        &["rev-parse", "--abbrev-ref", "HEAD"],
        DEFAULT_TIMEOUT,
    )?;
    Ok(output.stdout_str().trim().to_string())
}

/// Subcommand and flag (`--continue` / `--abort`) for an in-progress operation.
fn operation_command(
    op: &crate::git::model::RepoOperationState,
    flag: &'static str,
) -> Option<[&'static str; 2]> {
    let subcommand = match op {
        crate::git::model::RepoOperationState::Merging { .. } => "merge",
        crate::git::model::RepoOperationState::Rebasing { .. } => "rebase",
        crate::git::model::RepoOperationState::CherryPicking { .. } => "cherry-pick",
        crate::git::model::RepoOperationState::Reverting { .. } => "revert",
        crate::git::model::RepoOperationState::Bisecting
        | crate::git::model::RepoOperationState::None => {
            return None;
        }
    };
    Some([subcommand, flag])
}

/// Build the error for a failed merge/rebase: a `GitError::Conflict` while unmerged paths
/// remain in the index, otherwise the raw command failure.
fn git_failure(repo_path: &Path, args: &[&str], output: &GitOutput) -> GitError {
    let files = conflicted_files(repo_path);
    if files.is_empty() {
        return GitError::CommandFailed {
            args: git_exec::arg_list(args),
            code: output.exit_code,
            stderr: output.stderr.clone(),
        };
    }
    GitError::Conflict {
        count: files.len(),
        files,
    }
}

/// Conflicted files from the working tree status, or empty when the index is clean.
fn conflicted_files(repo_path: &Path) -> Vec<ConflictFile> {
    let Ok(status) = crate::git::status::read_status(repo_path) else {
        return Vec::new();
    };
    status
        .files
        .iter()
        .filter(|file| file.status == FileStatusKind::Conflicted)
        .map(|file| ConflictFile {
            path: file.path.clone(),
            conflict_markers: file.conflict_markers,
            our_status: file.staged_status.map(String::from).unwrap_or_default(),
            their_status: file.unstaged_status.map(String::from).unwrap_or_default(),
        })
        .collect()
}

/// Compare two paths after resolving symlinks (falling back to the parent when missing).
fn paths_match(a: &Path, b: &Path) -> bool {
    a == b || normalize_for_match(a) == normalize_for_match(b)
}

fn normalize_for_match(path: &Path) -> PathBuf {
    if let Ok(canon) = path.canonicalize() {
        return canon;
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name())
        && !parent.as_os_str().is_empty()
        && let Ok(canon_parent) = parent.canonicalize()
    {
        return canon_parent.join(name);
    }
    path.to_path_buf()
}

fn path_to_utf8(path: &Path) -> Result<&str> {
    path.to_str()
        .ok_or_else(|| GitError::InvalidInput("path is not valid UTF-8".to_string()))
}

/// Check out a GitHub Pull Request branch (handling fork PRs by fetching refs/pull/<n>/head into pr/<n>).
pub fn checkout_pull_request(
    repo_path: &Path,
    number: u64,
    head_ref: &str,
    head_sha: &str,
    head_repo_clone_url: Option<&str>,
) -> Result<()> {
    git_exec::validate_ref_name(head_ref)?;
    let origin_url = crate::git::remote_ops::get_origin_url(repo_path);
    let is_same_repo = match (head_repo_clone_url, origin_url.as_deref()) {
        (Some(head_url), Some(origin_url)) => {
            let head_key = normalize_git_url(head_url);
            !head_key.is_empty() && head_key == normalize_git_url(origin_url)
        }
        _ => false,
    };

    if is_same_repo {
        let refspec = format!("+refs/heads/{head_ref}:refs/remotes/origin/{head_ref}");
        git_exec::run_git(repo_path, &["fetch", "origin", &refspec], NETWORK_TIMEOUT)?;
        if local_branch_sha(repo_path, head_ref)?.is_some() {
            git_exec::run_git(repo_path, &["checkout", head_ref], DEFAULT_TIMEOUT)?;
        } else {
            let remote_ref = format!("origin/{head_ref}");
            git_exec::run_git(
                repo_path,
                &["checkout", "--track", &remote_ref],
                DEFAULT_TIMEOUT,
            )?;
        }
        return Ok(());
    }

    let branch = format!("pr/{number}");
    let current_sha = local_branch_sha(repo_path, &branch)?;
    let is_current = current_sha.is_some() && is_checked_out_branch(repo_path, &branch)?;
    // Skip the network when an earlier checkout already left the PR branch at this head.
    if current_sha.as_deref() != Some(head_sha) {
        let (remote, source) = match head_repo_clone_url {
            Some(url) => (
                validate_fork_remote_url(url)?,
                format!("refs/heads/{head_ref}"),
            ),
            // Deleted forks and PRs without a head repo URL still resolve via `refs/pull/<n>/head`.
            None => ("origin", format!("refs/pull/{number}/head")),
        };
        if is_current {
            let refspec = format!("+{source}");
            git_exec::run_git(
                repo_path,
                &["fetch", "--", remote, &refspec],
                NETWORK_TIMEOUT,
            )?;
            git_exec::run_git(
                repo_path,
                &["reset", "--keep", "FETCH_HEAD"],
                DEFAULT_TIMEOUT,
            )?;
            return Ok(());
        }
        let branch_ref = format!("refs/heads/{branch}");
        let refspec = format!("+{source}:{branch_ref}");
        git_exec::run_git(
            repo_path,
            &["fetch", "--", remote, &refspec],
            NETWORK_TIMEOUT,
        )?;
    }
    if !is_current {
        git_exec::run_git(repo_path, &["checkout", &branch], DEFAULT_TIMEOUT)?;
    }
    Ok(())
}

/// Allow only network URL schemes or SCP-like `user@host:path` URLs for fork PR fetches.
fn validate_fork_remote_url(url: &str) -> Result<&str> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err(GitError::InvalidInput(
            "pull request remote URL cannot be empty".to_string(),
        ));
    }
    reject_leading_dash(trimmed, "pull request remote URL")?;
    if trimmed.bytes().any(|b| b.is_ascii_control()) {
        return Err(GitError::InvalidInput(
            "pull request remote URL contains invalid control characters".to_string(),
        ));
    }
    if let Some((scheme, rest)) = trimmed.split_once("://") {
        let allowed = scheme.eq_ignore_ascii_case("https")
            || scheme.eq_ignore_ascii_case("http")
            || scheme.eq_ignore_ascii_case("ssh")
            || scheme.eq_ignore_ascii_case("git");
        if allowed && !rest.is_empty() {
            return Ok(trimmed);
        }
        return Err(GitError::InvalidInput(format!(
            "unsupported pull request remote URL scheme: {scheme}"
        )));
    }
    if let Some((user_host, path)) = git_exec::split_scp_remote_url(trimmed)
        && let Some((user, host)) = user_host.split_once('@')
        && !user.is_empty()
        && !host.is_empty()
        && !user_host.contains(['/', '\\'])
        && !user_host.bytes().any(|b| b.is_ascii_whitespace())
        && !path.is_empty()
        && !path.starts_with(':')
        && !host.starts_with('-')
    {
        return Ok(trimmed);
    }
    Err(GitError::InvalidInput(format!(
        "unsupported pull request remote URL: {trimmed}"
    )))
}

fn reject_leading_dash(value: &str, label: &str) -> Result<()> {
    if value.starts_with('-') {
        return Err(GitError::InvalidInput(format!(
            "{label} cannot start with '-'"
        )));
    }
    Ok(())
}

fn count_commits(repo_path: &Path, range: &str) -> Result<u32> {
    let count_output =
        git_exec::run_git(repo_path, &["rev-list", "--count", range], DEFAULT_TIMEOUT)?;
    let count_text = count_output.stdout_str();
    count_text.trim().parse::<u32>().map_err(|_| {
        GitError::InvalidInput(format!(
            "unexpected git rev-list --count output: {}",
            count_text.trim()
        ))
    })
}

fn merge_tree_conflicts(repo_path: &Path, ours: &str, theirs: &str) -> Result<Vec<String>> {
    let args = ["merge-tree", "--write-tree", "--name-only", ours, theirs];
    let output = git_exec::run_git_allow_fail(repo_path, &args, DEFAULT_TIMEOUT)?;
    let mut conflicting_files = Vec::new();
    match output.exit_code {
        0 => {}
        // Exit 1 means the merge has conflicts: stdout is the written tree OID, then one
        // conflicting path per line, then a blank line and informational messages.
        1 => {
            for line in output.stdout_str().lines().skip(1) {
                let path = line.trim();
                if path.is_empty() {
                    break;
                }
                conflicting_files.push(path.to_string());
            }
        }
        code => {
            return Err(GitError::CommandFailed {
                args: git_exec::arg_list(&args),
                code,
                stderr: git_exec::redact_text(&output.stderr).into_owned(),
            });
        }
    }
    Ok(conflicting_files)
}

/// Strip conflict marker lines (and diff3 base sections), keeping both ours and theirs lines.
fn merge_conflict_both(content: &str) -> String {
    enum Section {
        Normal,
        Ours,
        Base,
        Theirs,
    }

    fn is_marker(line: &str, marker: &str) -> bool {
        line.strip_prefix(marker)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
    }

    let mut section = Section::Normal;
    let mut out = String::with_capacity(content.len());
    for line in content.split_inclusive('\n') {
        let stripped = line.trim_end_matches(['\r', '\n']);
        match section {
            Section::Normal => {
                if is_marker(stripped, "<<<<<<<") {
                    section = Section::Ours;
                } else {
                    out.push_str(line);
                }
            }
            Section::Ours => {
                if is_marker(stripped, "|||||||") {
                    section = Section::Base;
                } else if stripped == "=======" {
                    section = Section::Theirs;
                } else {
                    out.push_str(line);
                }
            }
            Section::Base => {
                if stripped == "=======" {
                    section = Section::Theirs;
                }
            }
            Section::Theirs => {
                if is_marker(stripped, ">>>>>>>") {
                    section = Section::Normal;
                } else {
                    out.push_str(line);
                }
            }
        }
    }
    out
}

/// Normalize a Git remote URL to a canonical lowercase `host/path` key for same-repo comparison.
fn normalize_git_url(url: &str) -> String {
    let trimmed = url.trim().trim_end_matches('/');
    if let Some((scheme, rest)) = trimmed.split_once("://") {
        let scheme_lower = scheme.to_ascii_lowercase();
        if matches!(scheme_lower.as_str(), "https" | "http" | "ssh" | "git") {
            let (authority, path) = match rest.find('/') {
                Some(idx) => (&rest[..idx], &rest[idx + 1..]),
                None => (rest, ""),
            };
            let host = authority
                .rsplit_once('@')
                .map_or(authority, |(_, host)| host);
            let default_port = match scheme_lower.as_str() {
                "https" => Some("443"),
                "http" => Some("80"),
                "ssh" => Some("22"),
                _ => None,
            };
            let host = default_port.map_or(host, |port| strip_default_port(host, port));
            return canonical_host_path(host, path);
        }
        return trimmed
            .strip_suffix(".git")
            .unwrap_or(trimmed)
            .trim_end_matches('/')
            .to_string();
    }
    if let Some((user_host, path)) = trimmed.split_once(':')
        && !user_host.contains(['/', '\\'])
        && user_host.len() > 1
    {
        let host = user_host
            .rsplit_once('@')
            .map_or(user_host, |(_, host)| host);
        return canonical_host_path(host, path);
    }
    trimmed
        .strip_suffix(".git")
        .unwrap_or(trimmed)
        .trim_end_matches('/')
        .to_string()
}

fn strip_default_port<'a>(host: &'a str, default_port: &str) -> &'a str {
    if let Some(end) = host.strip_prefix('[').and_then(|s| s.find(']')) {
        let bracket_end = end + 2;
        if host[bracket_end..].strip_prefix(':') == Some(default_port) {
            return &host[..bracket_end];
        }
        return host;
    }
    if let Some((name, port)) = host.rsplit_once(':')
        && port == default_port
        && !name.contains(':')
    {
        return name;
    }
    host
}

fn canonical_host_path(host: &str, path: &str) -> String {
    let host = host.to_ascii_lowercase();
    let path = path.trim_matches('/').to_ascii_lowercase();
    let path = path.strip_suffix(".git").unwrap_or(&path);
    let path = path.trim_end_matches('/');
    format!("{host}/{path}")
}

/// Whether `branch` is the currently checked-out symbolic branch (false when detached).
fn is_checked_out_branch(repo_path: &Path, branch: &str) -> Result<bool> {
    let output = git_exec::run_git_allow_fail(
        repo_path,
        &["symbolic-ref", "--quiet", "--short", "HEAD"],
        DEFAULT_TIMEOUT,
    )?;
    Ok(output.exit_code == 0 && output.stdout_str().trim() == branch)
}

/// Tip SHA of a local branch, or `None` when the branch does not exist.
fn local_branch_sha(repo_path: &Path, branch: &str) -> Result<Option<String>> {
    let refname = format!("refs/heads/{branch}");
    let output = git_exec::run_git_allow_fail(
        repo_path,
        &["rev-parse", "--verify", "--quiet", &refname],
        DEFAULT_TIMEOUT,
    )?;
    if output.exit_code != 0 {
        return Ok(None);
    }
    let sha = output.stdout_str().trim().to_string();
    Ok((!sha.is_empty()).then_some(sha))
}

/// Split a remote-tracking branch name into `(remote, branch)` using the longest configured remote.
fn split_remote_branch(repo_path: &Path, branch_name: &str) -> Result<(Option<String>, String)> {
    let output = git_exec::run_git(repo_path, &["remote"], DEFAULT_TIMEOUT)?;
    let stdout = output.stdout_str();
    let mut remotes: Vec<&str> = stdout
        .lines()
        .map(str::trim)
        .filter(|remote| !remote.is_empty())
        .collect();
    remotes.sort_by_key(|remote| std::cmp::Reverse(remote.len()));
    for remote in remotes {
        if let Some(rest) = branch_name.strip_prefix(remote)
            && let Some(local) = rest.strip_prefix('/')
            && !local.is_empty()
        {
            return Ok((Some(remote.to_string()), local.to_string()));
        }
    }
    let (remote, local) = match branch_name.split_once('/') {
        Some((remote, local)) => (Some(remote.to_string()), local.to_string()),
        None => (None, branch_name.to_string()),
    };
    Ok((remote, local))
}

/// Tip SHA of `stash@{0}`, or `None` when no stash entry exists.
fn stash_top_sha(repo_path: &Path) -> Result<Option<String>> {
    let output = git_exec::run_git_allow_fail(
        repo_path,
        &["rev-parse", "--verify", "--quiet", "stash@{0}"],
        DEFAULT_TIMEOUT,
    )?;
    if output.exit_code != 0 {
        return Ok(None);
    }
    let sha = output.stdout_str().trim().to_string();
    Ok((!sha.is_empty()).then_some(sha))
}

/// Whether the side chosen for a conflict lacks the file, from its unmerged status code.
fn chosen_side_deleted(repo_path: &Path, rel_path: &str, use_theirs: bool) -> Result<bool> {
    let output = git_exec::run_git_allow_fail(
        repo_path,
        &["status", "--porcelain=v1", "-z", "--", rel_path],
        DEFAULT_TIMEOUT,
    )?;
    if output.exit_code != 0 {
        return Ok(false);
    }
    let record = output
        .stdout
        .split(|byte| *byte == 0)
        .next()
        .unwrap_or_default();
    let (Some(&x), Some(&y)) = (record.first(), record.get(1)) else {
        return Ok(false);
    };
    let is_unmerged = matches!(
        (x, y),
        (b'D', b'D')
            | (b'A', b'U')
            | (b'U', b'D')
            | (b'U', b'A')
            | (b'D', b'U')
            | (b'A', b'A')
            | (b'U', b'U')
    );
    if !is_unmerged {
        return Ok(false);
    }
    // Unmerged status has two columns (ours, theirs); `AU` is absent in theirs, `UA` in ours.
    if use_theirs {
        Ok(matches!((x, y), (_, b'D') | (b'A', b'U')))
    } else {
        Ok(matches!((x, y), (b'D', _) | (b'U', b'A')))
    }
}
