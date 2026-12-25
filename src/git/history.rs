//! Fast commit log streaming, commit detail inspection, unpushed detection,
//! search/filtering, and branch comparison (Ahead / Behind).

use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::path::{Component, Path};

use crate::git::git_exec::{self, DEFAULT_TIMEOUT};
use crate::git::model::{
    BranchCompare, Commit, CommitDetails, CommitGraphRow, FileChange, FileStatusKind,
    LineSelection, Result,
};

/// `git log` record format: fields separated by 0x1f, records by 0x1e.
const LOG_FORMAT: &str =
    "%H%x1f%h%x1f%P%x1f%an%x1f%ae%x1f%at%x1f%cn%x1f%ce%x1f%ct%x1f%s%x1f%b%x1f%D%x1e";

/// Git's empty tree object id, used as the base when a range starts at a root commit.
const EMPTY_TREE_SHA: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// Upper bound on bytes read from a conflicted file when generating a preview.
const MAX_CONFLICT_PREVIEW_BYTES: u64 = 256 * 1024;

const MINUTE: i64 = 60;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;
const WEEK: i64 = 7 * DAY;

/// Read paginated commits starting from `rev` (default `HEAD`), marking unpushed commits.
pub fn read_commits(
    repo_path: &Path,
    rev: Option<&str>,
    skip: usize,
    limit: usize,
    search_query: Option<&str>,
) -> Result<Vec<Commit>> {
    read_commits_with_options(repo_path, rev, skip, limit, search_query, false)
}

/// Read paginated commits starting from `rev` (default `HEAD`), optionally across `--all` branches.
pub fn read_commits_with_options(
    repo_path: &Path,
    rev: Option<&str>,
    skip: usize,
    limit: usize,
    search_query: Option<&str>,
    all_branches: bool,
) -> Result<Vec<Commit>> {
    if let Some(rev) = rev.map(str::trim).filter(|rev| !rev.is_empty()) {
        git_exec::validate_ref_name(rev)?;
    }
    read_commits_inner(repo_path, rev, skip, limit, search_query, all_branches)
}

fn read_commits_inner(
    repo_path: &Path,
    rev: Option<&str>,
    skip: usize,
    limit: usize,
    search_query: Option<&str>,
    all_branches: bool,
) -> Result<Vec<Commit>> {
    let unpushed = read_unpushed_shas(repo_path)?;

    let mut args = vec![
        "log".to_string(),
        format!("--format={LOG_FORMAT}"),
        format!("--skip={skip}"),
        "-n".to_string(),
        limit.to_string(),
    ];
    if all_branches {
        args.push("--all".to_string());
    }
    let query = search_query
        .map(str::trim)
        .filter(|query| !query.is_empty());
    if let Some(query) = query {
        args.push("--regexp-ignore-case".to_string());
        match query.strip_prefix("author:") {
            Some(author) if !author.trim().is_empty() => {
                args.push("--fixed-strings".to_string());
                args.push(format!("--author={}", author.trim()));
            }
            _ => {
                args.push("--fixed-strings".to_string());
                args.push(format!("--grep={query}"));
            }
        }
    }
    let rev = rev.map(str::trim).filter(|rev| !rev.is_empty());
    if let Some(rev) = rev {
        args.push(rev.to_string());
        args.push("--".to_string());
    }

    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = match git_exec::run_git(repo_path, &arg_refs, DEFAULT_TIMEOUT) {
        Ok(output) => output,
        Err(err) => {
            // An unborn repository has no history yet, which is an empty log, not an error.
            if rev.is_none() && is_unborn_repository(repo_path) {
                return Ok(Vec::new());
            }
            return Err(err);
        }
    };

    let mut commits = parse_commits(&output.stdout, &unpushed);
    if commits.is_empty()
        && skip == 0
        && limit > 0
        && let Some(query) = query
        && is_short_sha(query)
    {
        let scope = rev.or_else(|| (!all_branches).then_some("HEAD"));
        commits = lookup_sha_commit(repo_path, query, scope, &unpushed)?;
    }
    Ok(commits)
}

/// Read commit history for a single file path (following renames).
pub fn read_file_history(repo_path: &Path, path: &str, limit: usize) -> Result<Vec<Commit>> {
    let unpushed = read_unpushed_shas(repo_path)?;
    let format_arg = format!("--format={LOG_FORMAT}");
    let limit_arg = limit.to_string();
    let args = ["log", "--follow", &format_arg, "-n", &limit_arg, "--", path];
    let output = match git_exec::run_git(repo_path, &args, DEFAULT_TIMEOUT) {
        Ok(output) => output,
        Err(err) => {
            if is_unborn_repository(repo_path) {
                return Ok(Vec::new());
            }
            return Err(err);
        }
    };
    Ok(parse_commits(&output.stdout, &unpushed))
}

/// Read a bounded text preview of a conflicted file centered around the first conflict marker.
pub fn read_conflict_preview(repo_path: &Path, path: &str, max_lines: usize) -> Result<String> {
    let rel = Path::new(path);
    if path.is_empty()
        || rel.components().any(|component| {
            matches!(
                component,
                Component::Prefix(_) | Component::RootDir | Component::ParentDir
            )
        })
    {
        return Err(crate::git::model::GitError::InvalidInput(format!(
            "invalid conflict file path: {path}"
        )));
    }
    let full_path = repo_path.join(rel);
    let metadata = std::fs::symlink_metadata(&full_path)?;
    if !metadata.file_type().is_file() {
        return Err(crate::git::model::GitError::InvalidInput(format!(
            "conflict file path must be a regular file: {path}"
        )));
    }
    let canon_repo = std::fs::canonicalize(repo_path)?;
    let canon_full = std::fs::canonicalize(&full_path)?;
    if !canon_full.starts_with(&canon_repo) {
        return Err(crate::git::model::GitError::InvalidInput(format!(
            "conflict file path escapes repository: {path}"
        )));
    }
    let file = std::fs::File::open(&canon_full)?;
    let mut bytes = Vec::new();
    file.take(MAX_CONFLICT_PREVIEW_BYTES)
        .read_to_end(&mut bytes)?;
    if bytes[..bytes.len().min(8192)].contains(&0) {
        return Ok("(binary file)".to_string());
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() || max_lines == 0 {
        return Ok(String::new());
    }
    let marker_idx = lines.iter().position(|line| line.starts_with("<<<<<<<"));
    let start = match marker_idx {
        Some(idx) => {
            let half = max_lines / 2;
            idx.saturating_sub(half)
                .min(lines.len().saturating_sub(max_lines))
        }
        None => 0,
    };
    let end = (start + max_lines).min(lines.len());
    Ok(lines[start..end].join("\n"))
}

/// Compute multi-lane commit graph topology for a list of commits ordered newest first.
pub fn compute_commit_graph(commits: &[Commit]) -> Vec<CommitGraphRow> {
    let mut lanes: Vec<Option<(String, usize)>> = Vec::new();
    let mut next_color: usize = 0;
    let mut rows = Vec::with_capacity(commits.len());

    for commit in commits {
        let incoming: Vec<(usize, usize)> = lanes
            .iter()
            .enumerate()
            .filter_map(|(idx, slot)| slot.as_ref().map(|(_, color)| (idx, *color)))
            .collect();
        let incoming_len = lanes.len();

        let (lane, color) = match lanes
            .iter()
            .position(|slot| slot.as_ref().is_some_and(|(sha, _)| sha == &commit.sha))
        {
            Some(idx) => {
                let c = lanes[idx].as_ref().map_or(0, |(_, c)| *c);
                (idx, c)
            }
            None => {
                let c = next_color;
                next_color = next_color.wrapping_add(1);
                if let Some(free) = lanes.iter().position(Option::is_none) {
                    lanes[free] = Some((commit.sha.clone(), c));
                    (free, c)
                } else {
                    let idx = lanes.len();
                    lanes.push(Some((commit.sha.clone(), c)));
                    (idx, c)
                }
            }
        };

        let mut outgoing: Vec<(usize, usize, usize)> = Vec::new();
        for (idx, slot) in lanes.iter_mut().enumerate() {
            if let Some((sha, slot_color)) = slot
                && sha == &commit.sha
            {
                let c = *slot_color;
                *slot = None;
                if idx != lane {
                    outgoing.push((idx, lane, c));
                }
            }
        }

        if let Some(first_parent) = commit.parent_shas.first() {
            if let Some(existing_idx) = lanes
                .iter()
                .position(|slot| slot.as_ref().is_some_and(|(sha, _)| sha == first_parent))
            {
                outgoing.push((lane, existing_idx, color));
            } else {
                lanes[lane] = Some((first_parent.clone(), color));
                outgoing.push((lane, lane, color));
            }
        }

        for parent in commit.parent_shas.iter().skip(1) {
            if let Some(existing_idx) = lanes
                .iter()
                .position(|slot| slot.as_ref().is_some_and(|(sha, _)| sha == parent))
            {
                let existing_color = lanes[existing_idx].as_ref().map_or(color, |(_, c)| *c);
                outgoing.push((lane, existing_idx, existing_color));
            } else {
                let c = next_color;
                next_color = next_color.wrapping_add(1);
                let slot_idx = if let Some(free) = lanes.iter().position(Option::is_none) {
                    lanes[free] = Some((parent.clone(), c));
                    free
                } else {
                    let idx = lanes.len();
                    lanes.push(Some((parent.clone(), c)));
                    idx
                };
                outgoing.push((lane, slot_idx, c));
            }
        }

        let mut active_outgoing_from: HashSet<usize> = HashSet::new();
        for &(from, _, _) in &outgoing {
            active_outgoing_from.insert(from);
        }
        for &(inc_idx, inc_color) in &incoming {
            if inc_idx != lane && !active_outgoing_from.contains(&inc_idx) {
                outgoing.push((inc_idx, inc_idx, inc_color));
            }
        }

        let active_width = lanes
            .iter()
            .rposition(Option::is_some)
            .map_or(0, |last| last + 1);
        let width_lanes = incoming_len.max(active_width).max(lane + 1);

        while matches!(lanes.last(), Some(None)) {
            lanes.pop();
        }

        rows.push(CommitGraphRow {
            lane,
            color,
            width_lanes,
            incoming,
            outgoing,
            is_merge: commit.parent_shas.len() > 1,
        });
    }

    rows
}

/// Read changed files and total +/- stats for one or more selected commits.
pub fn read_commit_details(repo_path: &Path, commits: &[Commit]) -> Result<CommitDetails> {
    let Some(newest) = commits.first() else {
        return Ok(CommitDetails {
            commits: Vec::new(),
            files: Vec::new(),
            total_additions: 0,
            total_deletions: 0,
        });
    };

    // A single commit diffs against its parent (or the empty tree when it is a root commit);
    // `-m --first-parent` makes `diff-tree` report a merge commit's changes instead of nothing.
    // A multi-select diffs the whole range from the oldest commit's parent to the newest.
    let revs: Vec<String> = if commits.len() == 1 {
        vec![
            "--root".to_string(),
            "--diff-merges=first-parent".to_string(),
            newest.sha.clone(),
        ]
    } else {
        let base = commits
            .last()
            .and_then(|oldest| oldest.parent_shas.first())
            .cloned()
            .unwrap_or_else(|| EMPTY_TREE_SHA.to_string());
        vec![base, newest.sha.clone()]
    };

    let mut numstat_args: Vec<&str> = vec![
        "diff-tree",
        "--no-commit-id",
        "-r",
        "--numstat",
        "-M",
        "-C",
        "-z",
    ];
    numstat_args.extend(revs.iter().map(String::as_str));
    let numstat = git_exec::run_git(repo_path, &numstat_args, DEFAULT_TIMEOUT)?;

    let mut status_args: Vec<&str> = vec![
        "diff-tree",
        "--no-commit-id",
        "-r",
        "--name-status",
        "-M",
        "-C",
        "-z",
    ];
    status_args.extend(revs.iter().map(String::as_str));
    let status = git_exec::run_git(repo_path, &status_args, DEFAULT_TIMEOUT)?;

    let mut files: BTreeMap<String, FileChange> = BTreeMap::new();
    for (additions, deletions, old_path, path) in parse_numstat(&numstat.stdout) {
        match files.get_mut(&path) {
            Some(file) => {
                file.additions = file.additions.saturating_add(additions);
                file.deletions = file.deletions.saturating_add(deletions);
                if old_path.is_some() {
                    file.old_path = old_path;
                }
            }
            None => {
                files.insert(
                    path.clone(),
                    file_change(
                        path,
                        old_path,
                        FileStatusKind::Modified,
                        additions,
                        deletions,
                    ),
                );
            }
        }
    }
    for (status, old_path, path) in parse_name_status(&status.stdout) {
        match files.get_mut(&path) {
            Some(file) => {
                file.status = status;
                if old_path.is_some() {
                    file.old_path = old_path;
                }
            }
            None => {
                files.insert(path.clone(), file_change(path, old_path, status, 0, 0));
            }
        }
    }
    let files: Vec<FileChange> = files.into_values().collect();
    let total_additions = files
        .iter()
        .fold(0u32, |total, file| total.saturating_add(file.additions));
    let total_deletions = files
        .iter()
        .fold(0u32, |total, file| total.saturating_add(file.deletions));

    Ok(CommitDetails {
        commits: commits.to_vec(),
        files,
        total_additions,
        total_deletions,
    })
}

/// Compute Ahead and Behind commit lists comparing HEAD against `base_branch`.
pub fn compare_branch(repo_path: &Path, base_branch: &str, limit: usize) -> Result<BranchCompare> {
    git_exec::validate_ref_name(base_branch)?;
    let ahead_range = format!("{base_branch}..HEAD");
    let behind_range = format!("HEAD..{base_branch}");
    Ok(BranchCompare {
        base_branch: base_branch.to_string(),
        ahead: read_commits_inner(repo_path, Some(&ahead_range), 0, limit, None, false)?,
        behind: read_commits_inner(repo_path, Some(&behind_range), 0, limit, None, false)?,
    })
}

/// Parse `Co-authored-by: Name <email>` trailers out of a commit body.
pub fn parse_co_authors(body: &str) -> Vec<crate::git::model::CoAuthor> {
    let mut authors = Vec::new();
    for line in body.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if !key.trim().eq_ignore_ascii_case("co-authored-by") {
            continue;
        }
        let Some((name, email)) = value.trim().rsplit_once('<') else {
            continue;
        };
        let Some(email) = email.trim_end().strip_suffix('>') else {
            continue;
        };
        let (name, email) = (name.trim(), email.trim());
        if name.is_empty() || email.is_empty() {
            continue;
        }
        authors.push(crate::git::model::CoAuthor {
            name: name.to_string(),
            email: email.to_string(),
            username: github_username(email),
        });
    }
    authors
}

/// Format a Unix timestamp as relative ("2 hours ago") or absolute ("Dec 1, 2026 14:30").
pub fn format_timestamp(epoch_secs: i64, absolute: bool) -> String {
    // Timestamps outside jiff's supported range (corrupt commits) render empty.
    let Ok(timestamp) = jiff::Timestamp::from_second(epoch_secs) else {
        return String::new();
    };
    let zoned = timestamp.to_zoned(jiff::tz::TimeZone::system());
    if absolute {
        return zoned.strftime("%b %-d, %Y %H:%M").to_string();
    }

    let delta = jiff::Timestamp::now()
        .as_second()
        .saturating_sub(epoch_secs);
    if delta < MINUTE {
        "just now".to_string()
    } else if delta < HOUR {
        ago(delta / MINUTE, "minute")
    } else if delta < DAY {
        ago(delta / HOUR, "hour")
    } else if delta < 2 * DAY {
        "yesterday".to_string()
    } else if delta < WEEK {
        ago(delta / DAY, "day")
    } else if delta < 4 * WEEK {
        ago(delta / WEEK, "week")
    } else {
        zoned.strftime("%b %-d, %Y").to_string()
    }
}

/// SHAs reachable from HEAD but not from the current branch's upstream.
fn read_unpushed_shas(repo_path: &Path) -> Result<HashSet<String>> {
    let output =
        git_exec::run_git_allow_fail(repo_path, &["rev-list", "@{u}..HEAD"], DEFAULT_TIMEOUT)?;
    if output.exit_code != 0 {
        return Ok(HashSet::new());
    }
    Ok(output
        .stdout_str()
        .lines()
        .map(str::trim)
        .filter(|sha| !sha.is_empty())
        .map(str::to_string)
        .collect())
}

/// A repository is unborn when `HEAD` cannot be resolved to a commit yet still points
/// symbolically to a `refs/heads/...` branch ref (rather than a detached or dangling `HEAD`).
fn is_unborn_repository(repo_path: &Path) -> bool {
    let Ok(head) = git_exec::run_git_allow_fail(
        repo_path,
        &["rev-parse", "--verify", "--quiet", "HEAD"],
        DEFAULT_TIMEOUT,
    ) else {
        return false;
    };
    if head.exit_code == 0 || !head.stderr.trim().is_empty() {
        return false;
    }
    let Ok(sym) = git_exec::run_git_allow_fail(
        repo_path,
        &["symbolic-ref", "--quiet", "HEAD"],
        DEFAULT_TIMEOUT,
    ) else {
        return false;
    };
    sym.exit_code == 0
        && sym
            .stdout_str()
            .trim()
            .strip_prefix("refs/heads/")
            .is_some_and(|branch| !branch.is_empty())
}

/// A 4..=40 character hex string can name a commit by prefix.
fn is_short_sha(query: &str) -> bool {
    (4..=40).contains(&query.len()) && query.chars().all(|c| c.is_ascii_hexdigit())
}

/// Resolve a SHA prefix typed into search into the commit it names,
/// optionally requiring it to be included in `scope` (a revision or revision range).
fn lookup_sha_commit(
    repo_path: &Path,
    prefix: &str,
    scope: Option<&str>,
    unpushed: &HashSet<String>,
) -> Result<Vec<Commit>> {
    let format_arg = format!("--format={LOG_FORMAT}");
    let args = ["log", "-n", "1", &format_arg, prefix, "--"];
    let output = git_exec::run_git_allow_fail(repo_path, &args, DEFAULT_TIMEOUT)?;
    if output.exit_code != 0 {
        return Ok(Vec::new());
    }
    let commits = parse_commits(&output.stdout, unpushed);
    if let Some(target) = scope
        && let Some(commit) = commits.first()
    {
        let in_scope = if target.contains("..") {
            let list = git_exec::run_git_allow_fail(
                repo_path,
                &["rev-list", target, "--"],
                DEFAULT_TIMEOUT,
            )?;
            list.exit_code == 0
                && list
                    .stdout_str()
                    .lines()
                    .any(|line| line.trim() == commit.sha)
        } else {
            let ancestor = git_exec::run_git_allow_fail(
                repo_path,
                &["merge-base", "--is-ancestor", &commit.sha, target],
                DEFAULT_TIMEOUT,
            )?;
            ancestor.exit_code == 0
        };
        if !in_scope {
            return Ok(Vec::new());
        }
    }
    Ok(commits)
}

pub(crate) fn parse_commits(stdout: &[u8], unpushed: &HashSet<String>) -> Vec<Commit> {
    String::from_utf8_lossy(stdout)
        .split('\u{1e}')
        .filter_map(|record| parse_commit(record.trim_start_matches('\n'), unpushed))
        .collect()
}

fn parse_commit(record: &str, unpushed: &HashSet<String>) -> Option<Commit> {
    if record.is_empty() {
        return None;
    }
    let mut fields = record.splitn(12, '\u{1f}');
    let sha = fields.next()?.trim().to_string();
    if sha.is_empty() {
        return None;
    }
    let short_sha = fields.next()?.trim().to_string();
    let parent_shas: Vec<String> = fields
        .next()?
        .split_whitespace()
        .map(str::to_string)
        .collect();
    let author_name = fields.next()?.to_string();
    let author_email = fields.next()?.to_string();
    let author_timestamp = fields.next()?.trim().parse().unwrap_or_default();
    let committer_name = fields.next()?.to_string();
    let committer_email = fields.next()?.to_string();
    let committer_timestamp = fields.next()?.trim().parse().unwrap_or_default();
    let summary = fields.next()?.to_string();
    let body = fields.next()?.trim_end().to_string();
    let decorations = fields.next().unwrap_or_default();

    let mut tags = Vec::new();
    let mut refs = Vec::new();
    for item in decorations.split(", ") {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        if let Some(tag) = item.strip_prefix("tag: ") {
            if !tag.is_empty() {
                tags.push(tag.to_string());
            }
        } else {
            refs.push(item.to_string());
        }
    }
    let co_authors = parse_co_authors(&body);
    let is_unpushed = unpushed.contains(&sha);

    Some(Commit {
        sha,
        short_sha,
        parent_shas,
        summary,
        body,
        author_name,
        author_email,
        author_timestamp,
        committer_name,
        committer_email,
        committer_timestamp,
        co_authors,
        tags,
        refs,
        is_unpushed,
    })
}

/// Parse `diff-tree --numstat -z` records into (additions, deletions, old_path, path).
fn parse_numstat(bytes: &[u8]) -> Vec<(u32, u32, Option<String>, String)> {
    let mut entries = Vec::new();
    let mut fields = bytes.split(|byte| *byte == 0);
    while let Some(record) = fields.next() {
        if record.is_empty() {
            continue;
        }
        let record = String::from_utf8_lossy(record);
        let Some((additions, rest)) = record.split_once('\t') else {
            continue;
        };
        let Some((deletions, path)) = rest.split_once('\t') else {
            continue;
        };
        let additions = additions.parse().unwrap_or(0);
        let deletions = deletions.parse().unwrap_or(0);
        // Renames and copies use an empty path field followed by the old and new path.
        if path.is_empty() {
            let old_path = fields
                .next()
                .map(|old| String::from_utf8_lossy(old).into_owned());
            let Some(path) = fields.next() else {
                break;
            };
            let path = String::from_utf8_lossy(path).into_owned();
            entries.push((additions, deletions, old_path, path));
        } else {
            entries.push((additions, deletions, None, path.to_string()));
        }
    }
    entries
}

/// Parse `diff-tree --name-status -z` records into (status, old_path, path).
fn parse_name_status(bytes: &[u8]) -> Vec<(FileStatusKind, Option<String>, String)> {
    let mut entries = Vec::new();
    let mut fields = bytes.split(|byte| *byte == 0);
    while let Some(record) = fields.next() {
        if record.is_empty() {
            continue;
        }
        let status = String::from_utf8_lossy(record);
        let status = status.chars().next();
        let kind = match status {
            Some('A') => FileStatusKind::New,
            Some('D') => FileStatusKind::Deleted,
            Some('R') => FileStatusKind::Renamed,
            Some('C') => FileStatusKind::Copied,
            Some('U') => FileStatusKind::Conflicted,
            _ => FileStatusKind::Modified,
        };
        if matches!(status, Some('R' | 'C')) {
            let old_path = fields
                .next()
                .map(|old| String::from_utf8_lossy(old).into_owned());
            let Some(path) = fields.next() else {
                break;
            };
            let path = String::from_utf8_lossy(path).into_owned();
            entries.push((kind, old_path, path));
        } else {
            let Some(path) = fields.next() else {
                break;
            };
            let path = String::from_utf8_lossy(path).into_owned();
            entries.push((kind, None, path));
        }
    }
    entries
}

fn file_change(
    path: String,
    old_path: Option<String>,
    status: FileStatusKind,
    additions: u32,
    deletions: u32,
) -> FileChange {
    FileChange {
        path,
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

/// GitHub login embedded in a `users.noreply.github.com` co-author email.
fn github_username(email: &str) -> Option<String> {
    let local = email.strip_suffix("@users.noreply.github.com")?;
    let user = local.rsplit_once('+').map_or(local, |(_, user)| user);
    if user.is_empty() {
        return None;
    }
    Some(user.to_string())
}

/// "1 minute ago" / "3 minutes ago" for a whole count and unit name.
fn ago(count: i64, unit: &str) -> String {
    let suffix = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{suffix} ago")
}
