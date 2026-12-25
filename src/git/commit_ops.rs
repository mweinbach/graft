//! Commit creation (with partial line staging, co-authors, amend), undo, revert, reset,
//! checkout commit, cherry-pick, interactive squash/reorder, tags, discard, and stashing.

use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::git::diff;
use crate::git::git_exec;
use crate::git::model::{
    CoAuthor, CommitRequest, ConflictFile, FileChange, FileStatusKind, GitError, LineSelection,
    ReflogEntry, ResetMode, Result, StashEntry, TagInfo, UndoCommitInfo,
};

const PENDING_MESSAGE_FILE: &str = "graft-pending-msg";
const MAX_TEMP_CREATE_ATTEMPTS: usize = 16;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Stage selected files/lines (handling partial line selections!) and create or amend a commit.
pub fn create_commit(repo_path: &Path, req: &CommitRequest) -> Result<UndoCommitInfo> {
    let conflicts = conflicted_files(repo_path)?;
    if !conflicts.is_empty() {
        return Err(GitError::Conflict {
            count: conflicts.len(),
            files: conflicts,
        });
    }

    if req.summary.trim().is_empty() && !req.co_authors.is_empty() {
        return Err(GitError::InvalidInput(
            "commit summary cannot be empty".into(),
        ));
    }

    let index_path = resolve_index_path(repo_path)?;
    let saved_index = read_index_bytes(&index_path)?;

    let commit_result = (|| -> Result<UndoCommitInfo> {
        if head_exists(repo_path)? {
            git_exec::run_git(
                repo_path,
                &["reset", "-q", "HEAD"],
                git_exec::DEFAULT_TIMEOUT,
            )?;
        } else {
            git_exec::run_git(
                repo_path,
                &["read-tree", "--empty"],
                git_exec::DEFAULT_TIMEOUT,
            )?;
        }

        for file in &req.files {
            stage_file(repo_path, file)?;
        }

        let message = format_message(&req.summary, &req.description, &req.co_authors);
        let mut args = vec!["commit"];
        if req.amend {
            args.push("--amend");
        }
        args.extend_from_slice(&["-F", "-"]);
        let output = git_exec::run_git_with_stdin_env(
            repo_path,
            &args,
            Some(message.as_bytes()),
            &[],
            git_exec::DEFAULT_TIMEOUT,
        )?;
        ensure_success(repo_path, &args, output)?;

        let output = git_exec::run_git(
            repo_path,
            &["log", "-1", "--format=%H%x1f%h%x1f%at"],
            git_exec::DEFAULT_TIMEOUT,
        )?;
        let stdout = output.stdout_str();
        let mut fields = stdout.trim().split('\x1f');
        let (Some(sha), Some(short_sha), Some(timestamp)) =
            (fields.next(), fields.next(), fields.next())
        else {
            return Err(GitError::InvalidInput(
                "missing commit metadata after commit".into(),
            ));
        };
        let timestamp = timestamp.parse::<i64>().map_err(|_| {
            GitError::InvalidInput(format!("invalid commit timestamp: {timestamp}"))
        })?;

        Ok(UndoCommitInfo {
            sha: sha.to_string(),
            short_sha: short_sha.to_string(),
            summary: req.summary.trim().to_string(),
            body: req.description.trim().to_string(),
            co_authors: req.co_authors.clone(),
            timestamp,
        })
    })();

    if commit_result.is_err()
        && let Err(restore_err) = restore_index_bytes(&index_path, saved_index.as_deref())
    {
        tracing::warn!(%restore_err, "failed to restore git index after failed commit");
    }

    commit_result
}

/// Undo the most recent local commit (`git reset --soft HEAD~1`), preserving working tree.
pub fn undo_last_commit(repo_path: &Path) -> Result<()> {
    let parent = git_exec::run_git_allow_fail(
        repo_path,
        &["rev-parse", "--verify", "HEAD~1"],
        git_exec::DEFAULT_TIMEOUT,
    )?;
    if parent.exit_code == 0 {
        git_exec::run_git(
            repo_path,
            &["reset", "--soft", "HEAD~1"],
            git_exec::DEFAULT_TIMEOUT,
        )?;
    } else {
        let sym = git_exec::run_git_allow_fail(
            repo_path,
            &["symbolic-ref", "-q", "HEAD"],
            git_exec::DEFAULT_TIMEOUT,
        )?;
        if sym.exit_code != 0 {
            return Err(GitError::InvalidInput(
                "Cannot undo the root commit on a detached HEAD".into(),
            ));
        }
        git_exec::run_git(
            repo_path,
            &["update-ref", "-d", "HEAD"],
            git_exec::DEFAULT_TIMEOUT,
        )?;
    }
    Ok(())
}

/// Revert a specific commit SHA (`git revert`).
pub fn revert_commit(repo_path: &Path, sha: &str) -> Result<()> {
    git_exec::validate_ref_name(sha)?;
    let parents = git_exec::run_git(
        repo_path,
        &["rev-list", "--parents", "-n", "1", sha],
        git_exec::DEFAULT_TIMEOUT,
    )?;
    let is_merge = parents.stdout_str().split_whitespace().count() > 2;
    let mut args = vec!["revert", "--no-edit"];
    if is_merge {
        args.extend_from_slice(&["-m", "1"]);
    }
    args.push(sha);
    let output = git_exec::run_git_allow_fail(repo_path, &args, git_exec::DEFAULT_TIMEOUT)?;
    ensure_success(repo_path, &args, output)
}

/// Reset current branch to a target commit SHA with soft/mixed/hard mode.
pub fn reset_to_commit(repo_path: &Path, sha: &str, mode: ResetMode) -> Result<()> {
    git_exec::validate_ref_name(sha)?;
    let flag = match mode {
        ResetMode::Soft => "--soft",
        ResetMode::Mixed => "--mixed",
        ResetMode::Hard => "--hard",
    };
    git_exec::run_git(repo_path, &["reset", flag, sha], git_exec::DEFAULT_TIMEOUT)?;
    Ok(())
}

/// Check out a specific commit SHA in detached HEAD mode.
pub fn checkout_commit(repo_path: &Path, sha: &str) -> Result<()> {
    git_exec::validate_ref_name(sha)?;
    git_exec::run_git(
        repo_path,
        &["checkout", "--detach", sha],
        git_exec::DEFAULT_TIMEOUT,
    )?;
    Ok(())
}

/// Cherry-pick one or more commits onto `target_branch` (switches to target branch first if needed).
pub fn cherry_pick_commits(repo_path: &Path, target_branch: &str, shas: &[String]) -> Result<()> {
    if shas.is_empty() {
        return Err(GitError::InvalidInput(
            "no commits selected to cherry-pick".into(),
        ));
    }
    git_exec::validate_ref_name(target_branch)?;
    for sha in shas {
        git_exec::validate_ref_name(sha)?;
    }

    // The selection arrives in display order (newest first); apply oldest first.
    let ordered = sort_oldest_first(repo_path, shas)?;

    let current = git_exec::run_git(
        repo_path,
        &["rev-parse", "--abbrev-ref", "HEAD"],
        git_exec::DEFAULT_TIMEOUT,
    )?;
    if current.stdout_str().trim() != target_branch {
        git_exec::run_git(
            repo_path,
            &["checkout", target_branch],
            git_exec::DEFAULT_TIMEOUT,
        )?;
    }

    for sha in &ordered {
        let parents = git_exec::run_git(
            repo_path,
            &["rev-list", "--parents", "-n", "1", sha],
            git_exec::DEFAULT_TIMEOUT,
        )?;
        let is_merge = parents.stdout_str().split_whitespace().count() > 2;
        let mut args = vec!["cherry-pick", "--empty=keep"];
        if is_merge {
            args.extend_from_slice(&["-m", "1"]);
        }
        args.push(sha);
        let output = git_exec::run_git_allow_fail(repo_path, &args, git_exec::DEFAULT_TIMEOUT)?;
        ensure_success(repo_path, &args, output)?;
    }
    Ok(())
}

/// Squash `source_shas` onto `target_sha` with a combined `summary` and `description`
/// using non-interactive rebase (`GIT_SEQUENCE_EDITOR` + `GIT_EDITOR`).
pub fn squash_commits(
    repo_path: &Path,
    target_sha: &str,
    source_shas: &[String],
    summary: &str,
    description: &str,
) -> Result<()> {
    if source_shas.is_empty() {
        return Err(GitError::InvalidInput(
            "no commits selected to squash".into(),
        ));
    }
    if summary.trim().is_empty() {
        return Err(GitError::InvalidInput(
            "commit summary cannot be empty".into(),
        ));
    }

    git_exec::validate_ref_name(target_sha)?;
    for sha in source_shas {
        git_exec::validate_ref_name(sha)?;
    }
    let mut involved = vec![resolve_commit(repo_path, target_sha)?];
    involved.extend(
        source_shas
            .iter()
            .map(|sha| resolve_commit(repo_path, sha))
            .collect::<Result<Vec<_>>>()?,
    );
    // The oldest involved commit is picked and every later one folds into it.
    let involved = sort_oldest_first(repo_path, &involved)?;
    let base = rebase_base(repo_path, &involved)?;
    ensure_no_merges_in_range(repo_path, base.as_deref())?;

    let mut temp = TempFiles::new();
    let message = format_message(summary, description, &[]);
    let pending_path = pending_message_path(repo_path)?;
    let editor = write_pending_message_editor(&mut temp, &pending_path)?;

    let sequence_script = r#"#!/bin/sh
set -e
todo="$1"
tmp="$todo.graft"
awk -v involved='__INVOLVED__' '
BEGIN {
    n = split(involved, list, " ");
    for (i = 1; i <= n; i++) wanted[list[i]] = i;
}
{
    line[NR] = $0;
    action = $1;
    sha = $2;
    if (action ~ /^(pick|p|reword|r|edit|e|squash|s|fixup|f|drop|d)$/ && length(sha) > 0) {
        for (full in wanted) {
            if (index(sha, full) == 1 || index(full, sha) == 1) {
                involved_line[wanted[full]] = NR;
                skip[NR] = 1;
                break;
            }
        }
    }
}
END {
    for (j = 1; j <= n; j++) if (involved_line[j] == 0) exit 1;
    for (i = 1; i <= NR; i++) {
        if (i == involved_line[1]) {
            picked = line[i];
            sub(/^[^ \t]+/, "pick", picked);
            print picked;
            for (j = 2; j <= n; j++) {
                squashed = line[involved_line[j]];
                sub(/^[^ \t]+/, "squash", squashed);
                print squashed;
            }
            continue;
        }
        if (skip[i]) continue;
        print line[i];
    }
}
' "$todo" > "$tmp"
mv "$tmp" "$todo"
"#
    .replace("__INVOLVED__", &involved.join(" "));
    let sequence_path = temp.write("sequence-editor.sh", &sequence_script, true)?;

    let sequence_editor = shell_quote(&shell_path(&sequence_path));
    let env = [
        ("GIT_SEQUENCE_EDITOR", sequence_editor.as_str()),
        ("GIT_EDITOR", editor.as_str()),
    ];
    let mut args = vec!["rebase", "-i"];
    match base.as_deref() {
        Some(base) => args.push(base),
        None => args.push("--root"),
    }
    run_rebase_with_pending_message(repo_path, &args, &env, &pending_path, &message)
}

/// Reorder commits by moving `moved_shas` immediately before `before_sha` (or after if None)
/// using non-interactive rebase (`GIT_SEQUENCE_EDITOR`).
pub fn reorder_commits(
    repo_path: &Path,
    moved_shas: &[String],
    before_sha: Option<&str>,
) -> Result<()> {
    if moved_shas.is_empty() {
        return Err(GitError::InvalidInput("no commits selected to move".into()));
    }

    for sha in moved_shas {
        git_exec::validate_ref_name(sha)?;
    }
    if let Some(sha) = before_sha {
        git_exec::validate_ref_name(sha)?;
    }
    let moved = moved_shas
        .iter()
        .map(|sha| resolve_commit(repo_path, sha))
        .collect::<Result<Vec<_>>>()?;
    let moved = sort_oldest_first(repo_path, &moved)?;
    let before = match before_sha {
        Some(sha) => Some(resolve_commit(repo_path, sha)?),
        None => None,
    };
    if let Some(before) = &before
        && moved.iter().any(|s| s == before)
    {
        return Err(GitError::InvalidInput(
            "cannot reorder commits relative to a moved commit".into(),
        ));
    }
    let mut involved = moved.clone();
    if let Some(before) = &before {
        involved.push(before.clone());
    }
    let base = rebase_base(repo_path, &involved)?;
    ensure_no_merges_in_range(repo_path, base.as_deref())?;

    let mut temp = TempFiles::new();
    let sequence_script = r#"#!/bin/sh
set -e
todo="$1"
tmp="$todo.graft"
awk -v moved='__MOVED__' -v before='__BEFORE__' '
BEGIN {
    n = split(moved, list, " ");
    for (i = 1; i <= n; i++) wanted[list[i]] = i;
}
{
    line[NR] = $0;
    action = $1;
    sha = $2;
    if (action ~ /^(pick|p|reword|r|edit|e|squash|s|fixup|f|drop|d)$/ && length(sha) > 0) {
        matched = 0;
        for (full in wanted) {
            if (index(sha, full) == 1 || index(full, sha) == 1) {
                moved_line[wanted[full]] = NR;
                skip[NR] = 1;
                matched = 1;
                break;
            }
        }
        if (!matched && length(before) > 0 && (index(sha, before) == 1 || index(before, sha) == 1)) {
            before_line = NR;
        }
    }
}
END {
    for (j = 1; j <= n; j++) if (moved_line[j] == 0) exit 1;
    if (length(before) > 0 && before_line == 0) exit 1;
    for (i = 1; i <= NR; i++) {
        if (skip[i]) continue;
        if (i == before_line) {
            for (j = 1; j <= n; j++) print line[moved_line[j]];
        }
        print line[i];
    }
    if (length(before) == 0) {
        for (j = 1; j <= n; j++) print line[moved_line[j]];
    }
}
' "$todo" > "$tmp"
mv "$tmp" "$todo"
"#
    .replace("__MOVED__", &moved.join(" "))
    .replace("__BEFORE__", before.as_deref().unwrap_or(""));
    let sequence_path = temp.write("sequence-editor.sh", &sequence_script, true)?;

    let sequence_editor = shell_quote(&shell_path(&sequence_path));
    let env = [("GIT_SEQUENCE_EDITOR", sequence_editor.as_str())];
    let mut args = vec!["rebase", "-i"];
    match base.as_deref() {
        Some(base) => args.push(base),
        None => args.push("--root"),
    }
    run_rebase(repo_path, &args, &env)
}

/// Reword a commit's summary and description (amends HEAD directly, otherwise uses rebase).
pub fn reword_commit(repo_path: &Path, sha: &str, summary: &str, description: &str) -> Result<()> {
    git_exec::validate_ref_name(sha)?;
    if summary.trim().is_empty() {
        return Err(GitError::InvalidInput(
            "commit summary cannot be empty".into(),
        ));
    }
    let resolved = resolve_commit(repo_path, sha)?;
    let message = format_message(summary, description, &[]);
    let head = resolve_commit(repo_path, "HEAD")?;
    if resolved == head {
        let args = ["commit", "--amend", "--only", "-F", "-"];
        let output = git_exec::run_git_with_stdin_env(
            repo_path,
            &args,
            Some(message.as_bytes()),
            &[],
            git_exec::DEFAULT_TIMEOUT,
        )?;
        return ensure_success(repo_path, &args, output);
    }

    let base = rebase_base(repo_path, std::slice::from_ref(&resolved))?;
    ensure_no_merges_in_range(repo_path, base.as_deref())?;
    let mut temp = TempFiles::new();
    let pending_path = pending_message_path(repo_path)?;
    let editor = write_pending_message_editor(&mut temp, &pending_path)?;
    let sequence_script = r#"#!/bin/sh
set -e
todo="$1"
tmp="$todo.graft"
awk -v target='__TARGET__' '
{
    line = $0;
    action = $1;
    sha = $2;
    if (action ~ /^(pick|p|reword|r|edit|e|squash|s|fixup|f|drop|d)$/ && length(sha) > 0 && (index(sha, target) == 1 || index(target, sha) == 1)) {
        sub(/^[^ \t]+/, "reword", line);
        found = 1;
    }
    print line;
}
END {
    if (!found) exit 1;
}
' "$todo" > "$tmp"
mv "$tmp" "$todo"
"#
    .replace("__TARGET__", &resolved);
    let sequence_path = temp.write("reword-sequence.sh", &sequence_script, true)?;

    let sequence_editor = shell_quote(&shell_path(&sequence_path));
    let env = [
        ("GIT_SEQUENCE_EDITOR", sequence_editor.as_str()),
        ("GIT_EDITOR", editor.as_str()),
    ];
    let mut args = vec!["rebase", "-i"];
    match base.as_deref() {
        Some(base) => args.push(base),
        None => args.push("--root"),
    }
    run_rebase_with_pending_message(repo_path, &args, &env, &pending_path, &message)
}

/// Drop a commit from current branch history via non-interactive rebase.
pub fn drop_commit(repo_path: &Path, sha: &str) -> Result<()> {
    git_exec::validate_ref_name(sha)?;
    let resolved = resolve_commit(repo_path, sha)?;
    let Some(base) = rebase_base(repo_path, std::slice::from_ref(&resolved))? else {
        return Err(GitError::InvalidInput("cannot drop the root commit".into()));
    };
    ensure_no_merges_in_range(repo_path, Some(&base))?;

    let mut temp = TempFiles::new();
    let sequence_script = r#"#!/bin/sh
set -e
todo="$1"
tmp="$todo.graft"
awk -v target='__TARGET__' '
{
    line = $0;
    action = $1;
    sha = $2;
    if (action ~ /^(pick|p|reword|r|edit|e|squash|s|fixup|f|drop|d)$/ && length(sha) > 0 && (index(sha, target) == 1 || index(target, sha) == 1)) {
        sub(/^[^ \t]+/, "drop", line);
        found = 1;
    }
    print line;
}
END {
    if (!found) exit 1;
}
' "$todo" > "$tmp"
mv "$tmp" "$todo"
"#
    .replace("__TARGET__", &resolved);
    let sequence_path = temp.write("drop-sequence.sh", &sequence_script, true)?;
    let sequence_editor = shell_quote(&shell_path(&sequence_path));
    let env = [("GIT_SEQUENCE_EDITOR", sequence_editor.as_str())];
    run_rebase(repo_path, &["rebase", "-i", &base], &env)
}

/// Fold `source_sha` into `target_sha`, preserving `target_sha`'s commit message.
pub fn fixup_commit(repo_path: &Path, source_sha: &str, target_sha: &str) -> Result<()> {
    git_exec::validate_ref_name(source_sha)?;
    git_exec::validate_ref_name(target_sha)?;
    let output = git_exec::run_git(
        repo_path,
        &["show", "-s", "--format=%s%n%x1f%b", target_sha],
        git_exec::DEFAULT_TIMEOUT,
    )?;
    let stdout = output.stdout_str();
    let (summary, body) = stdout.split_once('\x1f').unwrap_or((stdout.as_ref(), ""));
    squash_commits(
        repo_path,
        target_sha,
        &[source_sha.to_string()],
        summary.trim(),
        body.trim(),
    )
}

/// Read recent Git reflog entries for history inspection and recovery.
pub fn read_reflog(repo_path: &Path, limit: usize) -> Result<Vec<ReflogEntry>> {
    let limit_arg = limit.to_string();
    let output = git_exec::run_git_allow_fail(
        repo_path,
        &[
            "reflog",
            "-n",
            &limit_arg,
            "--format=%gd%x1f%H%x1f%h%x1f%gs%x1f%ct%x1e",
        ],
        git_exec::DEFAULT_TIMEOUT,
    )?;
    if output.exit_code != 0 {
        return Ok(Vec::new());
    }
    let stdout = output.stdout_str();
    let mut entries = Vec::new();
    for record in stdout.split('\x1e') {
        let record = record.trim_matches(['\r', '\n']);
        if record.is_empty() {
            continue;
        }
        let mut fields = record.splitn(5, '\x1f');
        let (Some(selector), Some(sha), Some(short_sha), Some(subject), Some(timestamp)) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            continue;
        };
        let (action, message) = match subject.split_once(": ") {
            Some((action, message)) => (action.to_string(), message.to_string()),
            None => (subject.to_string(), String::new()),
        };
        let timestamp = timestamp.trim().parse::<i64>().unwrap_or(0);
        entries.push(ReflogEntry {
            selector: selector.to_string(),
            sha: sha.to_string(),
            short_sha: short_sha.to_string(),
            action,
            message,
            timestamp,
        });
    }
    Ok(entries)
}

/// Discard working tree changes for specific files (untracked files moved to Trash if possible).
pub fn discard_files(repo_path: &Path, files: &[FileChange], permanently: bool) -> Result<()> {
    let mut checkout_paths: Vec<&str> = Vec::new();
    for file in files {
        match file.status {
            FileStatusKind::Untracked => {
                remove_working_path(repo_path, &file.path, permanently)?;
            }
            FileStatusKind::New | FileStatusKind::Copied => {
                unstage_path(repo_path, &file.path)?;
                remove_working_path(repo_path, &file.path, permanently)?;
            }
            FileStatusKind::Renamed => {
                if let Some(old_path) = file.old_path.as_deref() {
                    unstage_path(repo_path, &file.path)?;
                    remove_working_path(repo_path, &file.path, permanently)?;
                    checkout_paths.push(old_path);
                } else {
                    checkout_paths.push(&file.path);
                }
            }
            _ => checkout_paths.push(&file.path),
        }
    }

    if !checkout_paths.is_empty() {
        let mut args = vec!["checkout", "HEAD", "--"];
        args.extend(checkout_paths);
        git_exec::run_git(repo_path, &args, git_exec::DEFAULT_TIMEOUT)?;
    }
    Ok(())
}

/// Discard only selected lines of a single file using reverse patch application.
pub fn discard_selected_lines(
    repo_path: &Path,
    file: &FileChange,
    selection: &LineSelection,
) -> Result<()> {
    let file_diff = diff::read_working_tree_diff(repo_path, file, false, 3, true)?;
    let Some(patch) = diff::build_partial_patch(&file_diff, selection, true) else {
        return Ok(());
    };
    let args = ["apply", "--unidiff-zero", "--whitespace=nowarn", "-"];
    let output = git_exec::run_git_with_stdin_env(
        repo_path,
        &args,
        Some(patch.as_bytes()),
        &[],
        git_exec::DEFAULT_TIMEOUT,
    )?;
    ensure_success(repo_path, &args, output)
}

/// Discard ALL uncommitted changes (tracked + untracked) in the working tree.
pub fn discard_all_changes(repo_path: &Path) -> Result<()> {
    if !head_exists(repo_path)? {
        let index_path = resolve_index_path(repo_path)?;
        let saved_index = read_index_bytes(&index_path)?;
        let result = (|| -> Result<()> {
            if saved_index.is_some() {
                git_exec::run_git(
                    repo_path,
                    &["read-tree", "--empty"],
                    git_exec::DEFAULT_TIMEOUT,
                )?;
            }
            let status = crate::git::status::read_status(repo_path)?;
            discard_files(repo_path, &status.files, false)
        })();
        if result.is_err()
            && let Err(restore_err) = restore_index_bytes(&index_path, saved_index.as_deref())
        {
            tracing::warn!(%restore_err, "failed to restore git index after failed discard");
        }
        return result;
    }

    let status = crate::git::status::read_status(repo_path)?;
    let untracked: Vec<FileChange> = status
        .files
        .into_iter()
        .filter(|file| file.status == FileStatusKind::Untracked)
        .collect();
    discard_files(repo_path, &untracked, false)?;
    git_exec::run_git(
        repo_path,
        &["reset", "--hard", "HEAD"],
        git_exec::DEFAULT_TIMEOUT,
    )?;
    Ok(())
}

/// Append a pattern (file path or `*.ext`) to the repository's `.gitignore`.
pub fn ignore_pattern(repo_path: &Path, pattern: &str) -> Result<()> {
    let path = repo_path.join(".gitignore");
    let mut content = match std::fs::read(&path) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(err) => return Err(err.into()),
    };
    if !content.is_empty() && !content.ends_with(b"\n") {
        content.push(b'\n');
    }
    content.extend_from_slice(pattern.as_bytes());
    content.push(b'\n');
    std::fs::write(&path, content)?;
    Ok(())
}

/// List all git stashes with parsed branch name; files are loaded lazily via `load_stash_files`.
pub fn list_stashes(repo_path: &Path) -> Result<Vec<StashEntry>> {
    let output = git_exec::run_git(
        repo_path,
        &["stash", "list", "--format=%gd%x1f%at%x1f%gs"],
        git_exec::DEFAULT_TIMEOUT,
    )?;
    let stdout = output.stdout_str();
    let mut stashes = Vec::new();
    for (position, line) in stdout.lines().enumerate() {
        let mut fields = line.splitn(3, '\x1f');
        let (Some(ref_name), Some(timestamp), Some(subject)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let index = ref_name
            .strip_prefix("stash@{")
            .and_then(|rest| rest.strip_suffix('}'))
            .and_then(|index| index.parse().ok())
            .unwrap_or(position);
        let timestamp = timestamp
            .parse::<i64>()
            .map_err(|_| GitError::InvalidInput(format!("invalid stash timestamp: {timestamp}")))?;
        let (branch_name, message) = parse_stash_subject(subject);
        stashes.push(StashEntry {
            index,
            ref_name: ref_name.to_string(),
            branch_name,
            message,
            timestamp,
            files: Vec::new(),
            files_loaded: false,
        });
    }
    Ok(stashes)
}

/// Lazily load the changed file list for a single stash ref (e.g. `stash@{0}`).
pub fn load_stash_files(repo_path: &Path, stash_ref: &str) -> Result<Vec<FileChange>> {
    let Some(inner) = stash_ref
        .strip_prefix("stash@{")
        .and_then(|rest| rest.strip_suffix('}'))
    else {
        return Err(GitError::InvalidInput(format!(
            "invalid stash ref: {stash_ref}"
        )));
    };
    if inner.is_empty() || !inner.bytes().all(|b| b.is_ascii_digit()) {
        return Err(GitError::InvalidInput(format!(
            "invalid stash ref: {stash_ref}"
        )));
    }
    stash_files(repo_path, stash_ref)
}

/// Stash all uncommitted changes (including untracked) tagged for `branch_name`.
pub fn stash_all_changes(repo_path: &Path, branch_name: &str) -> Result<()> {
    let status = git_exec::run_git(
        repo_path,
        &["status", "--porcelain", "--untracked-files=normal"],
        git_exec::DEFAULT_TIMEOUT,
    )?;
    if status.stdout_str().trim().is_empty() {
        return Ok(());
    }

    let message = format!("!!Graft<{branch_name}>");
    git_exec::run_git(
        repo_path,
        &["stash", "push", "-u", "-m", &message],
        git_exec::DEFAULT_TIMEOUT,
    )?;
    Ok(())
}

/// Restore (pop or apply) a stash entry by index.
pub fn restore_stash(repo_path: &Path, index: usize, drop_after: bool) -> Result<()> {
    let stash_ref = format!("stash@{{{index}}}");
    let action = if drop_after { "pop" } else { "apply" };
    let args = ["stash", action, &stash_ref];
    let output = git_exec::run_git_allow_fail(repo_path, &args, git_exec::DEFAULT_TIMEOUT)?;
    ensure_success(repo_path, &args, output)
}

/// Discard (drop) a stash entry by index.
pub fn drop_stash(repo_path: &Path, index: usize) -> Result<()> {
    let stash_ref = format!("stash@{{{index}}}");
    git_exec::run_git(
        repo_path,
        &["stash", "drop", &stash_ref],
        git_exec::DEFAULT_TIMEOUT,
    )?;
    Ok(())
}

/// List tags in the repository.
pub fn list_tags(repo_path: &Path) -> Result<Vec<TagInfo>> {
    let output = git_exec::run_git(
        repo_path,
        &[
            "tag",
            "--sort=-creatordate",
            "--format=%(refname)\t%(objecttype)\t%(objectname)\t%(*objectname)",
        ],
        git_exec::DEFAULT_TIMEOUT,
    )?;
    // Keep local tag listing strictly offline so repo refreshes stay <20ms.
    let stdout = output.stdout_str();
    let mut tags = Vec::new();
    for line in stdout.lines() {
        let mut fields = line.splitn(4, '\t');
        let (Some(ref_name), Some(object_type), Some(object_sha)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let Some(name) = ref_name.strip_prefix("refs/tags/") else {
            continue;
        };
        let peeled = fields.next().unwrap_or("");
        let is_annotated = object_type == "tag";
        let target_sha = if is_annotated && !peeled.is_empty() {
            peeled
        } else {
            object_sha
        };
        tags.push(TagInfo {
            name: name.to_string(),
            target_sha: target_sha.to_string(),
            is_annotated,
            is_pushed: false,
        });
    }
    Ok(tags)
}

/// Create a lightweight or annotated tag at `target_sha`.
pub fn create_tag(
    repo_path: &Path,
    name: &str,
    target_sha: &str,
    message: Option<&str>,
) -> Result<()> {
    git_exec::validate_ref_name(name)?;
    git_exec::validate_ref_name(target_sha)?;
    let mut args = vec!["tag"];
    if let Some(message) = message {
        args.extend_from_slice(&["-a", "-m", message]);
    }
    args.push(name);
    args.push(target_sha);
    git_exec::run_git(repo_path, &args, git_exec::DEFAULT_TIMEOUT)?;
    Ok(())
}

/// Delete a local tag (and optionally push deletion to origin).
pub fn delete_tag(repo_path: &Path, name: &str, delete_remote: bool) -> Result<()> {
    git_exec::validate_ref_name(name)?;
    git_exec::run_git(repo_path, &["tag", "-d", name], git_exec::DEFAULT_TIMEOUT)?;
    if delete_remote {
        let refspec = format!(":refs/tags/{name}");
        git_exec::run_git(
            repo_path,
            &["push", "origin", &refspec],
            git_exec::NETWORK_TIMEOUT,
        )?;
    }
    Ok(())
}

fn resolve_index_path(repo_path: &Path) -> Result<PathBuf> {
    if let Ok(output) = git_exec::run_git_allow_fail(
        repo_path,
        &["rev-parse", "--git-path", "index"],
        git_exec::DEFAULT_TIMEOUT,
    ) && output.exit_code == 0
    {
        let stdout = output.stdout_str();
        let trimmed = stdout.trim();
        if !trimmed.is_empty() {
            let path = Path::new(trimmed);
            return Ok(if path.is_absolute() {
                path.to_path_buf()
            } else {
                repo_path.join(path)
            });
        }
    }
    Ok(git_exec::resolve_git_dir(repo_path)?.join("index"))
}

fn read_index_bytes(index_path: &Path) -> Result<Option<Vec<u8>>> {
    match std::fs::read(index_path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

fn restore_index_bytes(index_path: &Path, saved_index: Option<&[u8]>) -> std::io::Result<()> {
    match saved_index {
        Some(bytes) => {
            let (tmp_path, mut file) = create_new_file_with_retry(
                || {
                    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
                    let tmp_name = format!("index.graft-restore.{}.{seq}.tmp", std::process::id());
                    match index_path.parent() {
                        Some(parent) => parent.join(tmp_name),
                        None => PathBuf::from(tmp_name),
                    }
                },
                0o600,
            )?;
            let write_result = file.write_all(bytes);
            drop(file);
            if let Err(err) = write_result.and_then(|()| std::fs::rename(&tmp_path, index_path)) {
                drop(std::fs::remove_file(&tmp_path));
                return Err(err);
            }
            Ok(())
        }
        None => match std::fs::remove_file(index_path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        },
    }
}

fn head_exists(repo_path: &Path) -> Result<bool> {
    let output = git_exec::run_git_allow_fail(
        repo_path,
        &["rev-parse", "--verify", "HEAD"],
        git_exec::DEFAULT_TIMEOUT,
    )?;
    Ok(output.exit_code == 0)
}

fn stage_file(repo_path: &Path, file: &FileChange) -> Result<()> {
    match &file.selection {
        LineSelection::None => Ok(()),
        LineSelection::All => stage_file_paths(repo_path, file),
        LineSelection::Partial(_) => stage_file_lines(repo_path, file),
    }
}

fn stage_file_paths(repo_path: &Path, file: &FileChange) -> Result<()> {
    match file.status {
        FileStatusKind::Deleted => {
            git_exec::run_git(
                repo_path,
                &["rm", "--cached", "--ignore-unmatch", "--", &file.path],
                git_exec::DEFAULT_TIMEOUT,
            )?;
        }
        FileStatusKind::Renamed => {
            let mut args = vec!["add", "-A", "--"];
            if let Some(old_path) = file.old_path.as_deref() {
                args.push(old_path);
            }
            args.push(&file.path);
            git_exec::run_git(repo_path, &args, git_exec::DEFAULT_TIMEOUT)?;
        }
        _ => {
            git_exec::run_git(
                repo_path,
                &["add", "--", &file.path],
                git_exec::DEFAULT_TIMEOUT,
            )?;
        }
    }
    Ok(())
}

fn stage_file_lines(repo_path: &Path, file: &FileChange) -> Result<()> {
    let (old_path, remove_old) = match (file.status, file.old_path.as_deref()) {
        (FileStatusKind::Renamed, Some(old_path)) => (Some(old_path), true),
        (FileStatusKind::Copied, Some(old_path)) => (Some(old_path), false),
        _ => (None, false),
    };
    // A rename or copy has to be in the index before the diff is read, or git treats
    // the new name as untracked and `git apply --cached` has no base blob to patch.
    if let Some(old_path) = old_path {
        prepare_moved_index_entry(repo_path, old_path, &file.path, remove_old)?;
    }
    // `create_commit` resets the index before staging, turning previously staged
    // `New` files into untracked working-tree files.
    let file_diff = if file.status == FileStatusKind::New {
        let mut untracked = file.clone();
        untracked.status = FileStatusKind::Untracked;
        diff::read_working_tree_diff(repo_path, &untracked, false, 3, true)?
    } else {
        diff::read_working_tree_diff(repo_path, file, false, 3, true)?
    };
    let Some(patch) = diff::build_partial_patch(&file_diff, &file.selection, false) else {
        if let Some(old_path) = old_path {
            if remove_old {
                unstage_path(repo_path, old_path)?;
            }
            unstage_path(repo_path, &file.path)?;
        }
        return Ok(());
    };
    let args = [
        "apply",
        "--cached",
        "--unidiff-zero",
        "--whitespace=nowarn",
        "-",
    ];
    let output = git_exec::run_git_with_stdin_env(
        repo_path,
        &args,
        Some(patch.as_bytes()),
        &[],
        git_exec::DEFAULT_TIMEOUT,
    )?;
    ensure_success(repo_path, &args, output)
}

/// Point the renamed or copied path at the blob the old name had in HEAD so the partial
/// patch, which is written against the new name, applies on top of it.
fn prepare_moved_index_entry(
    repo_path: &Path,
    old_path: &str,
    new_path: &str,
    remove_old: bool,
) -> Result<()> {
    if remove_old {
        git_exec::run_git(
            repo_path,
            &["rm", "--cached", "--ignore-unmatch", "--", old_path],
            git_exec::DEFAULT_TIMEOUT,
        )?;
    }
    let output = git_exec::run_git(
        repo_path,
        &["ls-tree", "HEAD", "--", old_path],
        git_exec::DEFAULT_TIMEOUT,
    )?;
    let stdout = output.stdout_str();
    let mut fields = stdout.split_whitespace();
    let (Some(mode), Some(_), Some(oid)) = (fields.next(), fields.next(), fields.next()) else {
        let kind = if remove_old { "renamed" } else { "copied" };
        return Err(GitError::InvalidInput(format!(
            "{kind} file {new_path} has no {old_path} entry in HEAD"
        )));
    };
    let cacheinfo = format!("{mode},{oid},{new_path}");
    git_exec::run_git(
        repo_path,
        &["update-index", "--add", "--cacheinfo", &cacheinfo],
        git_exec::DEFAULT_TIMEOUT,
    )?;
    Ok(())
}

fn format_message(summary: &str, description: &str, co_authors: &[CoAuthor]) -> String {
    let mut message = summary.trim().to_string();
    let description = description.trim();
    if !description.is_empty() {
        message.push_str("\n\n");
        message.push_str(description);
    }
    let trailers: Vec<String> = co_authors
        .iter()
        .filter_map(|co_author| {
            let name = co_author.name.trim();
            let email = co_author.email.trim();
            if name.is_empty()
                || email.is_empty()
                || name
                    .chars()
                    .any(|c| c.is_ascii_control() || matches!(c, '<' | '>'))
                || email
                    .chars()
                    .any(|c| c.is_ascii_control() || matches!(c, '<' | '>'))
            {
                return None;
            }
            Some(format!("Co-authored-by: {name} <{email}>"))
        })
        .collect();
    if !trailers.is_empty() {
        message.push_str("\n\n");
        message.push_str(&trailers.join("\n"));
    }
    message.push('\n');
    message
}

fn resolve_commit(repo_path: &Path, sha: &str) -> Result<String> {
    let output = git_exec::run_git(
        repo_path,
        &["rev-parse", "--verify", &format!("{sha}^{{commit}}")],
        git_exec::DEFAULT_TIMEOUT,
    )?;
    Ok(output.stdout_str().trim().to_string())
}

/// Commits ordered by `git rev-list --topo-order --reverse` across the selected
/// commits (oldest first, deduplicated), including commits not reachable from HEAD.
fn sort_oldest_first(repo_path: &Path, commits: &[String]) -> Result<Vec<String>> {
    if commits.is_empty() {
        return Ok(Vec::new());
    }
    let mut resolved = Vec::with_capacity(commits.len());
    let mut selected = HashSet::with_capacity(commits.len());
    for commit in commits {
        let sha = resolve_commit(repo_path, commit)?;
        if selected.insert(sha.clone()) {
            resolved.push(sha);
        }
    }
    let mut args = Vec::with_capacity(resolved.len() + 4);
    args.extend_from_slice(&["rev-list", "--topo-order", "--reverse"]);
    args.extend(resolved.iter().map(String::as_str));
    args.push("--");
    let output = git_exec::run_git(repo_path, &args, git_exec::DEFAULT_TIMEOUT)?;
    let mut ordered = Vec::with_capacity(resolved.len());
    for line in output.stdout_str().lines() {
        if selected.remove(line) {
            ordered.push(line.to_string());
        }
    }
    Ok(ordered)
}

/// Parent of the oldest commit in `commits`, or `None` when it is a root commit.
fn rebase_base(repo_path: &Path, commits: &[String]) -> Result<Option<String>> {
    let output = git_exec::run_git(
        repo_path,
        &["rev-list", "--topo-order", "HEAD"],
        git_exec::DEFAULT_TIMEOUT,
    )?;
    let history = output.stdout_str();
    let mut oldest: Option<(usize, &str)> = None;
    for commit in commits {
        let position = history
            .lines()
            .position(|line| line == commit.as_str())
            .ok_or_else(|| {
                GitError::InvalidInput(format!("commit {commit} is not reachable from HEAD"))
            })?;
        if oldest.is_none_or(|(oldest_position, _)| position > oldest_position) {
            oldest = Some((position, commit.as_str()));
        }
    }
    let Some((_, oldest)) = oldest else {
        return Ok(None);
    };

    let parent = git_exec::run_git_allow_fail(
        repo_path,
        &["rev-parse", "--verify", &format!("{oldest}^")],
        git_exec::DEFAULT_TIMEOUT,
    )?;
    if parent.exit_code == 0 {
        Ok(Some(parent.stdout_str().trim().to_string()))
    } else {
        Ok(None)
    }
}

fn ensure_no_merges_in_range(repo_path: &Path, base: Option<&str>) -> Result<()> {
    let range = match base {
        Some(base) => format!("{base}..HEAD"),
        None => "HEAD".to_string(),
    };
    let output = git_exec::run_git(
        repo_path,
        &["rev-list", "--merges", "-n", "1", &range, "--"],
        git_exec::DEFAULT_TIMEOUT,
    )?;
    if !output.stdout_str().trim().is_empty() {
        return Err(GitError::InvalidInput(
            "cannot rewrite history across a merge commit".into(),
        ));
    }
    Ok(())
}

/// Guard holding a temporary `GIT_EDITOR` script that applies a pending squash/reword message.
pub(crate) struct PendingMessageEditor {
    _temp: TempFiles,
    editor: String,
}

impl PendingMessageEditor {
    pub(crate) fn env_value(&self) -> &str {
        &self.editor
    }
}

/// Build a temporary `GIT_EDITOR` script when a paused squash/reword left a saved message.
pub(crate) fn pending_message_editor(repo_path: &Path) -> Result<Option<PendingMessageEditor>> {
    let path = pending_message_path(repo_path)?;
    if !path.is_file() {
        return Ok(None);
    }
    let mut temp = TempFiles::new();
    let editor = write_pending_message_editor(&mut temp, &path)?;
    Ok(Some(PendingMessageEditor {
        _temp: temp,
        editor,
    }))
}

/// Remove any saved pending squash/reword message from the repository's git directory.
pub(crate) fn clear_pending_message(repo_path: &Path) {
    if let Ok(path) = pending_message_path(repo_path) {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    %err,
                    "failed to remove pending rebase message"
                );
            }
        }
    }
}

fn pending_message_path(repo_path: &Path) -> Result<PathBuf> {
    let git_dir = git_exec::resolve_git_dir(repo_path)?;
    let git_dir = std::path::absolute(&git_dir)?;
    Ok(git_dir.join(PENDING_MESSAGE_FILE))
}

fn write_pending_message_editor(temp: &mut TempFiles, message_path: &Path) -> Result<String> {
    let quoted_msg = shell_quote(&shell_path(message_path));
    let done_path = message_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("rebase-merge")
        .join("done");
    let quoted_done = shell_quote(&shell_path(&done_path));
    // Only apply once and only on a reword/squash step (or when rebase-merge/done is absent)
    // so an earlier or later conflicted pick preserves its own commit message.
    let script = format!(
        "#!/bin/sh\n\
         set -e\n\
         msg={quoted_msg}\n\
         done_file={quoted_done}\n\
         if [ -f \"$msg\" ]; then\n\
         \tapply=0\n\
         \tif [ ! -f \"$done_file\" ]; then\n\
         \t\tapply=1\n\
         \telse\n\
         \t\tlast=\"$(awk 'NF {{ last = $0 }} END {{ print last }}' < \"$done_file\")\"\n\
         \t\tcase \"$last\" in\n\
         \t\t\t'reword '*|'r '*|'squash '*|'s '*) apply=1 ;;\n\
         \t\tesac\n\
         \tfi\n\
         \tif [ \"$apply\" = 1 ]; then\n\
         \t\tcat \"$msg\" > \"$1\"\n\
         \t\trm -f \"$msg\"\n\
         \tfi\n\
         fi\n"
    );
    let editor_path = temp.write("message-editor.sh", &script, true)?;
    Ok(shell_quote(&shell_path(&editor_path)))
}

fn run_rebase_with_pending_message(
    repo_path: &Path,
    args: &[&str],
    env: &[(&str, &str)],
    pending_path: &Path,
    message: &str,
) -> Result<()> {
    std::fs::write(pending_path, message)?;
    let result = run_rebase(repo_path, args, env);
    if !matches!(result, Err(GitError::Conflict { .. })) {
        clear_pending_message(repo_path);
    }
    result
}

fn run_rebase(repo_path: &Path, args: &[&str], env: &[(&str, &str)]) -> Result<()> {
    match git_exec::run_git_with_stdin_env(repo_path, args, None, env, git_exec::DEFAULT_TIMEOUT) {
        Ok(output) => ensure_success(repo_path, args, output),
        Err(GitError::CommandFailed { code, stderr, .. }) => failure(repo_path, args, code, stderr),
        Err(err) => Err(err),
    }
}

fn ensure_success(repo_path: &Path, args: &[&str], output: git_exec::GitOutput) -> Result<()> {
    if output.exit_code == 0 {
        return Ok(());
    }
    failure(repo_path, args, output.exit_code, output.stderr)
}

/// Map a failed git invocation to `Conflict` when unmerged paths remain.
fn failure(repo_path: &Path, args: &[&str], code: i32, stderr: String) -> Result<()> {
    let conflicts = conflicted_files(repo_path)?;
    if conflicts.is_empty() {
        Err(GitError::CommandFailed {
            args: git_exec::arg_list(args),
            code,
            stderr: git_exec::redact_text(&stderr).into_owned(),
        })
    } else {
        Err(GitError::Conflict {
            count: conflicts.len(),
            files: conflicts,
        })
    }
}

fn conflicted_files(repo_path: &Path) -> Result<Vec<ConflictFile>> {
    let output = git_exec::run_git(
        repo_path,
        &["status", "--porcelain=v1", "-z", "--untracked-files=no"],
        git_exec::DEFAULT_TIMEOUT,
    )?;
    let mut conflicts = Vec::new();
    let mut entries = output.stdout.split(|byte| *byte == 0);
    while let Some(entry) = entries.next() {
        if entry.len() < 4 || entry[2] != b' ' {
            continue;
        }
        if matches!(entry[0], b'R' | b'C') || matches!(entry[1], b'R' | b'C') {
            let _ = entries.next();
        }
        let our_status = entry[0] as char;
        let their_status = entry[1] as char;
        if !is_unmerged(our_status, their_status) {
            continue;
        }
        let path = String::from_utf8_lossy(&entry[3..]).into_owned();
        conflicts.push(ConflictFile {
            conflict_markers: crate::git::status::count_conflict_markers(repo_path, &path),
            path,
            our_status: our_status.to_string(),
            their_status: their_status.to_string(),
        });
    }
    Ok(conflicts)
}

fn is_unmerged(our_status: char, their_status: char) -> bool {
    matches!(
        (our_status, their_status),
        ('D', 'D') | ('A', 'U') | ('U', 'D') | ('U', 'A') | ('D', 'U') | ('A', 'A') | ('U', 'U')
    )
}

fn unstage_path(repo_path: &Path, path: &str) -> Result<()> {
    if head_exists(repo_path)? {
        git_exec::run_git(
            repo_path,
            &["reset", "-q", "HEAD", "--", path],
            git_exec::DEFAULT_TIMEOUT,
        )?;
    } else {
        git_exec::run_git(
            repo_path,
            &["rm", "--cached", "--ignore-unmatch", "-f", "--", path],
            git_exec::DEFAULT_TIMEOUT,
        )?;
    }
    Ok(())
}

/// Validate that `rel_path` is a non-empty relative path without `..`, root, or prefix
/// components, returning its sequence of `Normal` segments.
pub(crate) fn validate_relative_path(rel_path: &str) -> Result<PathBuf> {
    if rel_path.is_empty() {
        return Err(GitError::InvalidInput("path cannot be empty".into()));
    }
    let mut normalized = PathBuf::new();
    for component in Path::new(rel_path).components() {
        match component {
            Component::Normal(part) => normalized.push(part),
            Component::CurDir => {}
            Component::RootDir | Component::Prefix(_) | Component::ParentDir => {
                return Err(GitError::InvalidInput(format!(
                    "invalid repository path: {rel_path}"
                )));
            }
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err(GitError::InvalidInput(format!(
            "invalid repository path: {rel_path}"
        )));
    }
    Ok(normalized)
}

fn remove_working_path(repo_path: &Path, rel_path: &str, permanently: bool) -> Result<()> {
    let clean_rel = validate_relative_path(rel_path)?;
    let canon_repo = std::fs::canonicalize(repo_path)?;
    let check_path = canon_repo.join(&clean_rel);
    // Verify the nearest existing ancestor (without following the final component, so
    // discarding a symlink inside the repo removes the symlink itself).
    let mut cursor = check_path.parent();
    let canon_ancestor = loop {
        let Some(dir) = cursor else {
            return Err(GitError::InvalidInput(format!(
                "path escapes repository: {rel_path}"
            )));
        };
        match std::fs::canonicalize(dir) {
            Ok(canon_dir) => break canon_dir,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                if std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.file_type().is_symlink()) {
                    return Err(GitError::InvalidInput(format!(
                        "path traverses dangling symlink: {rel_path}"
                    )));
                }
                cursor = dir.parent();
            }
            Err(err) => return Err(err.into()),
        }
    };
    if !canon_ancestor.starts_with(&canon_repo) {
        return Err(GitError::InvalidInput(format!(
            "path escapes repository: {rel_path}"
        )));
    }

    let path = repo_path.join(&clean_rel);
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err.into()),
    };

    #[cfg(target_os = "macos")]
    if !permanently && let Some(home) = dirs::home_dir() {
        return move_to_trash(&path, &home.join(".Trash"), None);
    }

    #[cfg(target_os = "linux")]
    if !permanently && let Some(data_dir) = dirs::data_dir() {
        let trash_root = data_dir.join("Trash");
        return move_to_trash(
            &path,
            &trash_root.join("files"),
            Some(&trash_root.join("info")),
        );
    }

    #[cfg(target_os = "windows")]
    if !permanently {
        return move_to_recycle_bin_windows(&path);
    }

    // The browser build never reaches this function (it has no disk).
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    let _ = permanently;

    if metadata.file_type().is_dir() {
        std::fs::remove_dir_all(&path)?;
    } else {
        std::fs::remove_file(&path)?;
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn move_to_recycle_bin_windows(path: &Path) -> Result<()> {
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let script = concat!(
        "Add-Type -AssemblyName Microsoft.VisualBasic; ",
        "$p = $env:GRAFT_TRASH_PATH; ",
        "if (Test-Path -LiteralPath $p -PathType Container) { ",
        "[Microsoft.VisualBasic.FileIO.FileSystem]::DeleteDirectory($p, 'OnlyErrorDialogs', 'SendToRecycleBin') ",
        "} else { ",
        "[Microsoft.VisualBasic.FileIO.FileSystem]::DeleteFile($p, 'OnlyErrorDialogs', 'SendToRecycleBin') ",
        "}"
    );
    let output = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("GRAFT_TRASH_PATH", path)
        .creation_flags(CREATE_NO_WINDOW)
        .output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(GitError::InvalidInput(if stderr.is_empty() {
            format!("failed to move {} to Recycle Bin", path.display())
        } else {
            format!("failed to move {} to Recycle Bin: {stderr}", path.display())
        }));
    }
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn move_to_trash(path: &Path, trash_dir: &Path, info_dir: Option<&Path>) -> Result<()> {
    std::fs::create_dir_all(trash_dir)?;
    if let Some(info_dir) = info_dir {
        std::fs::create_dir_all(info_dir)?;
    }
    let file_name = path
        .file_name()
        .ok_or_else(|| GitError::InvalidInput(format!("invalid path: {}", path.display())))?;
    let mut target = trash_dir.join(file_name);
    if target.symlink_metadata().is_ok() {
        let stem = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| file_name.to_string_lossy().into_owned());
        let extension = path
            .extension()
            .map(|extension| format!(".{}", extension.to_string_lossy()))
            .unwrap_or_default();
        let mut suffix = 2;
        while target.symlink_metadata().is_ok() {
            target = trash_dir.join(format!("{stem} {suffix}{extension}"));
            suffix += 1;
        }
    }
    if std::fs::rename(path, &target).is_err() {
        let meta = std::fs::symlink_metadata(path)?;
        if meta.file_type().is_dir() {
            copy_dir_all(path, &target)?;
            std::fs::remove_dir_all(path)?;
        } else if meta.file_type().is_symlink() {
            let link_target = std::fs::read_link(path)?;
            std::os::unix::fs::symlink(link_target, &target)?;
            std::fs::remove_file(path)?;
        } else {
            std::fs::copy(path, &target)?;
            std::fs::remove_file(path)?;
        }
    }
    if let Some(info_dir) = info_dir
        && let Some(target_name) = target.file_name()
    {
        let info_path = info_dir.join(format!("{}.trashinfo", target_name.to_string_lossy()));
        let abs_path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        let encoded_path = percent_encode_path(&abs_path.to_string_lossy());
        let deletion_date = jiff::Timestamp::now().strftime("%Y-%m-%dT%H:%M:%S");
        let info_content =
            format!("[Trash Info]\nPath={encoded_path}\nDeletionDate={deletion_date}\n");
        if let Err(err) = std::fs::write(&info_path, info_content) {
            drop(std::fs::remove_file(&info_path));
            tracing::warn!(
                path = %info_path.display(),
                %err,
                "failed to write trashinfo after moving file to trash"
            );
            return Err(err.into());
        }
    }
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn copy_dir_all(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_all(&src_path, &dst_path)?;
        } else if file_type.is_symlink() {
            let link_target = std::fs::read_link(&src_path)?;
            std::os::unix::fs::symlink(link_target, &dst_path)?;
        } else {
            std::fs::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn percent_encode_path(path: &str) -> String {
    let mut encoded = String::with_capacity(path.len());
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn stash_files(repo_path: &Path, stash_ref: &str) -> Result<Vec<FileChange>> {
    let output = git_exec::run_git(
        repo_path,
        &["stash", "show", "--name-status", "-u", "-z", stash_ref],
        git_exec::DEFAULT_TIMEOUT,
    )?;
    Ok(parse_name_status(&output.stdout))
}

fn parse_name_status(bytes: &[u8]) -> Vec<FileChange> {
    let mut fields = bytes.split(|byte| *byte == 0);
    let mut files = Vec::new();
    while let Some(status) = fields.next() {
        if status.is_empty() {
            continue;
        }
        let Some(code) = status.first().map(|byte| *byte as char) else {
            continue;
        };
        let Some(path) = fields.next() else {
            break;
        };
        let path = String::from_utf8_lossy(path).into_owned();
        let (path, old_path) = if matches!(code, 'R' | 'C') {
            let Some(new_path) = fields.next() else {
                break;
            };
            (String::from_utf8_lossy(new_path).into_owned(), Some(path))
        } else {
            (path, None)
        };
        files.push(FileChange {
            path,
            old_path,
            status: status_kind(code),
            staged_status: None,
            unstaged_status: None,
            is_submodule: false,
            conflict_markers: 0,
            additions: 0,
            deletions: 0,
            selection: LineSelection::All,
        });
    }
    files
}

fn status_kind(code: char) -> FileStatusKind {
    match code {
        'A' => FileStatusKind::New,
        'D' => FileStatusKind::Deleted,
        'R' => FileStatusKind::Renamed,
        'C' => FileStatusKind::Copied,
        'U' => FileStatusKind::Conflicted,
        _ => FileStatusKind::Modified,
    }
}

fn parse_stash_subject(subject: &str) -> (String, String) {
    let subject = subject.trim();
    let rest = subject
        .strip_prefix("WIP on ")
        .or_else(|| subject.strip_prefix("On "));
    if let Some(rest) = rest
        && let Some((branch, message)) = rest.split_once(": ")
    {
        if let Some(marked) = stash_marker_branch(message) {
            return (marked.to_string(), String::new());
        }
        return (branch.to_string(), message.to_string());
    }
    if let Some(marked) = stash_marker_branch(subject) {
        return (marked.to_string(), String::new());
    }
    (String::new(), subject.to_string())
}

fn stash_marker_branch(subject: &str) -> Option<&str> {
    let branch = subject
        .trim()
        .strip_prefix("!!Graft<")
        .or_else(|| subject.strip_prefix("!!GitRune<"))?
        .strip_suffix('>')?;
    (!branch.is_empty()).then_some(branch)
}

struct TempFiles {
    paths: Vec<PathBuf>,
}

impl TempFiles {
    fn new() -> Self {
        Self { paths: Vec::new() }
    }

    fn write(&mut self, name: &str, contents: &str, executable: bool) -> Result<PathBuf> {
        let mode = if executable { 0o700 } else { 0o600 };
        let (path, mut file) = create_new_file_with_retry(|| unique_temp_path(name), mode)?;
        self.paths.push(path.clone());
        file.write_all(contents.as_bytes())?;
        drop(file);
        if executable {
            make_executable(&path)?;
        }
        Ok(path)
    }
}

fn create_new_file_with_retry(
    mut make_path: impl FnMut() -> PathBuf,
    mode: u32,
) -> std::io::Result<(PathBuf, std::fs::File)> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(mode);
    #[cfg(not(unix))]
    let _ = mode;

    let mut last_err = None;
    for _ in 0..MAX_TEMP_CREATE_ATTEMPTS {
        let path = make_path();
        match options.open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                last_err = Some(err);
            }
            Err(err) => return Err(err),
        }
    }
    Err(last_err.unwrap_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "failed to create unique temporary file",
        )
    }))
}

/// Let Git run an editor script directly. Git for Windows runs it through its bundled `sh`,
/// which ignores mode bits.
#[cfg(unix)]
fn make_executable(path: &Path) -> Result<()> {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> Result<()> {
    Ok(())
}

impl Drop for TempFiles {
    fn drop(&mut self) {
        for path in &self.paths {
            if let Err(err) = std::fs::remove_file(path) {
                tracing::warn!(
                    path = %path.display(),
                    %err,
                    "failed to remove temporary git script"
                );
            }
        }
    }
}

fn unique_temp_path(name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("graft-{}-{nanos}-{seq}-{name}", std::process::id()))
}

/// Path as Git's POSIX shell sees it: Git for Windows runs `GIT_SEQUENCE_EDITOR` and
/// `GIT_EDITOR` through its bundled `sh`, which wants forward slashes.
fn shell_path(path: &Path) -> String {
    let path = path.to_string_lossy().into_owned();
    if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path
    }
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}
