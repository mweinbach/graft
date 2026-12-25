//! Fast working-tree status parser (`git status --porcelain=v2 -z --branch --untracked-files=all`)
//! and `.git/` operation state detector (merge, rebase, cherry-pick, revert, bisect).

use std::fs;
use std::io::Read;
use std::path::Path;

use crate::git::git_exec;
use crate::git::model::{
    AheadBehind, ConflictFile, FileChange, FileStatusKind, LineSelection, RepoOperationState,
    Result, StashEntry, WorkingTreeStatus,
};

/// Maximum bytes of a conflicted file scanned for `<<<<<<<` markers.
const MAX_CONFLICT_SCAN_BYTES: u64 = 2 * 1024 * 1024;

/// Read complete working tree status, branch/ahead-behind, conflicts, and stash presence.
pub fn read_status(repo_path: &Path) -> Result<WorkingTreeStatus> {
    let output = git_exec::run_git(
        repo_path,
        &[
            "status",
            "--porcelain=v2",
            "-z",
            "--branch",
            "--untracked-files=all",
        ],
        git_exec::DEFAULT_TIMEOUT,
    )?;
    let mut status = parse_porcelain_v2_z(&output.stdout, repo_path);

    let mut conflicts = Vec::new();
    for file in status.files.iter_mut() {
        if file.status != FileStatusKind::Conflicted {
            continue;
        }
        let conflict_markers = count_conflict_markers(repo_path, &file.path);
        file.conflict_markers = conflict_markers;
        conflicts.push(ConflictFile {
            path: file.path.clone(),
            conflict_markers,
            our_status: file.staged_status.map(String::from).unwrap_or_default(),
            their_status: file.unstaged_status.map(String::from).unwrap_or_default(),
        });
    }
    status.operation = detect_operation_state(repo_path, conflicts);

    status.stashes = crate::git::commit_ops::list_stashes(repo_path).unwrap_or_default();
    status.has_stash_for_branch =
        stash_on_branch(&status.stashes, status.current_branch.as_deref());

    Ok(status)
}

/// Pure parser for `git status --porcelain=v2 -z --branch --untracked-files=all` bytes.
pub fn parse_porcelain_v2_z(bytes: &[u8], repo_path: &Path) -> WorkingTreeStatus {
    let mut status = WorkingTreeStatus {
        repo_path: repo_path.to_path_buf(),
        ..WorkingTreeStatus::default()
    };

    let mut records = bytes.split(|byte| *byte == 0);
    while let Some(record) = records.next() {
        if record.is_empty() {
            continue;
        }
        let line = String::from_utf8_lossy(record);
        if let Some(header) = line.strip_prefix("# ") {
            apply_branch_header(&mut status, header);
        } else if let Some(entry) = line.strip_prefix("1 ") {
            if let Some(file) = parse_ordinary_entry(entry) {
                status.files.push(file);
            }
        } else if let Some(entry) = line.strip_prefix("2 ") {
            // In `-z` output the original path follows as its own NUL-terminated record.
            let old_path = records
                .next()
                .map(|path| String::from_utf8_lossy(path).into_owned());
            if let Some(file) = parse_rename_entry(entry, old_path) {
                status.files.push(file);
            }
        } else if let Some(entry) = line.strip_prefix("u ") {
            if let Some(file) = parse_unmerged_entry(entry) {
                status.files.push(file);
            }
        } else if let Some(path) = line.strip_prefix("? ") {
            status.files.push(FileChange {
                path: path.to_string(),
                old_path: None,
                status: FileStatusKind::Untracked,
                staged_status: None,
                unstaged_status: None,
                is_submodule: false,
                conflict_markers: 0,
                additions: 0,
                deletions: 0,
                selection: LineSelection::All,
            });
        }
    }

    status.files.sort_by(|a, b| a.path.cmp(&b.path));
    status
}

/// Detect active merge/rebase/cherry-pick/revert/bisect state from `.git/`.
pub fn detect_operation_state(
    repo_path: &Path,
    conflicts: Vec<ConflictFile>,
) -> RepoOperationState {
    let Ok(git_dir) = git_exec::resolve_git_dir(repo_path) else {
        return RepoOperationState::None;
    };

    let rebase_merge = git_dir.join("rebase-merge");
    let rebase_apply = git_dir.join("rebase-apply");
    if rebase_merge.exists() || rebase_apply.exists() {
        let rebase_dir = if rebase_merge.exists() {
            &rebase_merge
        } else {
            &rebase_apply
        };
        let onto_branch = read_trimmed(rebase_dir, "head-name")
            .or_else(|| read_trimmed(rebase_dir, "onto"))
            .map(|name| match name.strip_prefix("refs/heads/") {
                Some(branch) => branch.to_string(),
                None => name,
            });
        return RepoOperationState::Rebasing {
            onto_branch,
            current_step: read_rebase_step(rebase_dir, &["msgnum", "next"]),
            total_steps: read_rebase_step(rebase_dir, &["end", "last"]),
            conflicts,
        };
    }

    if git_dir.join("MERGE_HEAD").exists() {
        let source_branch =
            read_trimmed(&git_dir, "MERGE_MSG").and_then(|message| merge_source_branch(&message));
        return RepoOperationState::Merging {
            source_branch,
            conflicts,
        };
    }

    if git_dir.join("CHERRY_PICK_HEAD").exists() {
        // `sequencer/todo` keeps the pick in progress plus the ones still queued.
        return RepoOperationState::CherryPicking {
            commits_remaining: pending_picks(&git_dir).max(1),
            conflicts,
        };
    }

    if git_dir.join("REVERT_HEAD").exists() {
        return RepoOperationState::Reverting { conflicts };
    }

    if git_dir.join("BISECT_LOG").exists() {
        return RepoOperationState::Bisecting;
    }

    RepoOperationState::None
}

/// Count `<<<<<<<` conflict markers in a conflicted file on disk.
pub fn count_conflict_markers(repo_path: &Path, rel_path: &str) -> usize {
    let Ok(clean_rel) = crate::git::commit_ops::validate_relative_path(rel_path) else {
        return 0;
    };
    let full_path = repo_path.join(clean_rel);
    let Ok(meta) = fs::symlink_metadata(&full_path) else {
        return 0;
    };
    if !meta.file_type().is_file() {
        return 0;
    }
    let (Ok(canon_repo), Ok(canon_full)) =
        (fs::canonicalize(repo_path), fs::canonicalize(full_path))
    else {
        return 0;
    };
    if !canon_full.starts_with(canon_repo) {
        return 0;
    }
    let Ok(file) = fs::File::open(canon_full) else {
        return 0;
    };
    let mut bytes = Vec::new();
    if file
        .take(MAX_CONFLICT_SCAN_BYTES)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return 0;
    }
    bytes
        .split(|byte| *byte == b'\n')
        .filter(|line| line.starts_with(b"<<<<<<<"))
        .count()
}

fn apply_branch_header(status: &mut WorkingTreeStatus, header: &str) {
    if let Some(oid) = header.strip_prefix("branch.oid ") {
        if oid == "(initial)" {
            status.is_unborn = true;
        } else {
            status.head_sha = Some(oid.to_string());
        }
    } else if let Some(head) = header.strip_prefix("branch.head ") {
        if head == "(detached)" {
            status.is_detached = true;
        } else {
            status.current_branch = Some(head.to_string());
        }
    } else if let Some(upstream) = header.strip_prefix("branch.upstream ") {
        status.upstream = Some(upstream.to_string());
    } else if let Some(ahead_behind) = header.strip_prefix("branch.ab ") {
        status.ahead_behind = parse_ahead_behind(ahead_behind);
    }
}

fn parse_ahead_behind(value: &str) -> AheadBehind {
    let mut ahead_behind = AheadBehind::default();
    for part in value.split(' ') {
        if let Some(ahead) = part.strip_prefix('+') {
            ahead_behind.ahead = ahead.parse().unwrap_or(0);
        } else if let Some(behind) = part.strip_prefix('-') {
            ahead_behind.behind = behind.parse().unwrap_or(0);
        }
    }
    ahead_behind
}

/// Parse an ordinary changed entry: `1 <XY> <sub> <mH> <mI> <mW> <hH> <hI> <path>`.
fn parse_ordinary_entry(entry: &str) -> Option<FileChange> {
    let mut fields = entry.splitn(8, ' ');
    let xy = fields.next()?;
    let sub = fields.next()?;
    let path = fields.nth(5)?;
    Some(file_change(xy, sub, path, None, kind_from_xy(xy)))
}

/// Parse a rename/copy entry: `2 <XY> <sub> <mH> <mI> <mW> <hH> <hI> <X><score> <path>`.
fn parse_rename_entry(entry: &str, old_path: Option<String>) -> Option<FileChange> {
    let mut fields = entry.splitn(9, ' ');
    let xy = fields.next()?;
    let sub = fields.next()?;
    let path = fields.nth(6)?;
    Some(file_change(xy, sub, path, old_path, kind_from_xy(xy)))
}

/// Parse an unmerged entry: `u <XY> <sub> <m1> <m2> <m3> <mW> <h1> <h2> <h3> <path>`.
fn parse_unmerged_entry(entry: &str) -> Option<FileChange> {
    let mut fields = entry.splitn(10, ' ');
    let xy = fields.next()?;
    let sub = fields.next()?;
    let path = fields.nth(7)?;
    Some(file_change(xy, sub, path, None, FileStatusKind::Conflicted))
}

fn file_change(
    xy: &str,
    sub: &str,
    path: &str,
    old_path: Option<String>,
    status: FileStatusKind,
) -> FileChange {
    let (staged_status, unstaged_status) = status_chars(xy);
    FileChange {
        path: path.to_string(),
        old_path,
        status,
        staged_status,
        unstaged_status,
        is_submodule: sub.starts_with('S'),
        conflict_markers: 0,
        additions: 0,
        deletions: 0,
        selection: LineSelection::All,
    }
}

fn status_chars(xy: &str) -> (Option<char>, Option<char>) {
    let mut chars = xy.chars();
    let staged = chars.next().filter(|status| *status != '.');
    let unstaged = chars.next().filter(|status| *status != '.');
    (staged, unstaged)
}

fn kind_from_xy(xy: &str) -> FileStatusKind {
    match xy.chars().find(|status| *status != '.') {
        Some('A') => FileStatusKind::New,
        Some('D') => FileStatusKind::Deleted,
        Some('R') => FileStatusKind::Renamed,
        Some('C') => FileStatusKind::Copied,
        _ => FileStatusKind::Modified,
    }
}

fn read_trimmed(dir: &Path, name: &str) -> Option<String> {
    fs::read_to_string(dir.join(name))
        .ok()
        .map(|text| text.trim().to_string())
}

/// Read a rebase step counter, defaulting to 0 when the file is missing or unparsable.
fn read_rebase_step(dir: &Path, names: &[&str]) -> u32 {
    names
        .iter()
        .find_map(|name| read_trimmed(dir, name))
        .and_then(|value| value.parse().ok())
        .unwrap_or(0)
}

/// Extract the quoted ref from the first `MERGE_MSG` line (`Merge branch 'feature'`).
fn merge_source_branch(merge_msg: &str) -> Option<String> {
    let first_line = merge_msg.lines().next()?;
    let name = first_line.split_once('\'')?.1.split_once('\'')?.0;
    Some(name.to_string())
}

/// Whether any stash entry was tagged for `branch`.
fn stash_on_branch(stashes: &[StashEntry], branch: Option<&str>) -> bool {
    match branch {
        Some(branch) => stashes.iter().any(|stash| stash.branch_name == branch),
        None => false,
    }
}

/// Count `pick` lines left in `.git/sequencer/todo` (0 when there is no sequencer state).
fn pending_picks(git_dir: &Path) -> u32 {
    fs::read_to_string(git_dir.join("sequencer").join("todo"))
        .map(|todo| {
            todo.lines()
                .filter(|line| line.starts_with("pick "))
                .count() as u32
        })
        .unwrap_or(0)
}
