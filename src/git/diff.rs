//! Unified diff parser, word-level intra-line diffing, image diff loader,
//! and line/hunk-level partial patch generator for partial staging and discarding.

use std::fs;
use std::io::{Cursor, Read};
use std::ops::Range;
use std::path::Path;

use similar::{ChangeTag, TextDiff};

use crate::git::git_exec::{
    DEFAULT_TIMEOUT, arg_list, redact_text, run_git, run_git_allow_fail,
    run_git_allow_fail_bounded, run_git_with_stdin_env,
};
use crate::git::model::{
    DiffHunk, DiffLine, DiffLineKind, FileChange, FileDiffData, FileDiffKind, FileStatusKind,
    GitError, ImageBlob, LineSelection, Result, SubmoduleDiff,
};

/// Maximum text diff size before switching to `FileDiffKind::LargeText` unless forced.
pub const MAX_AUTO_DIFF_BYTES: u64 = 1_048_576;

/// Maximum image file/blob size loaded for image diffs.
const MAX_IMAGE_DIFF_BYTES: u64 = 16 * 1024 * 1024;

/// Context used by diffs whose public signature has no context argument (stashes).
const DEFAULT_CONTEXT_LINES: u32 = 3;

/// Load diff for a working-tree file (Changes tab).
pub fn read_working_tree_diff(
    repo_path: &Path,
    file: &FileChange,
    hide_whitespace: bool,
    context_lines: u32,
    force_large: bool,
) -> Result<FileDiffData> {
    if file.is_submodule {
        return read_working_tree_submodule_diff(repo_path, file);
    }
    if is_image_path(&file.path) {
        return Ok(read_working_tree_image_diff(repo_path, file));
    }
    if file.status == FileStatusKind::Untracked {
        return read_untracked_diff(repo_path, file, hide_whitespace, context_lines, force_large);
    }

    let max_bytes = (!force_large).then_some(MAX_AUTO_DIFF_BYTES as usize);
    let (raw_patch, truncated) = match (file.status, file.old_path.as_deref()) {
        // A renamed or copied file needs both names in the pathspec to produce its diff.
        (FileStatusKind::Renamed | FileStatusKind::Copied, Some(old_path)) => {
            read_working_tree_patch(
                repo_path,
                &[old_path, file.path.as_str()],
                true,
                hide_whitespace,
                context_lines,
                max_bytes,
            )?
        }
        _ => read_working_tree_patch(
            repo_path,
            &[file.path.as_str()],
            false,
            hide_whitespace,
            context_lines,
            max_bytes,
        )?,
    };
    if truncated {
        return Ok(large_text_diff(file, MAX_AUTO_DIFF_BYTES.saturating_add(1)));
    }
    let new_total_lines = (file.status != FileStatusKind::Deleted)
        .then(|| count_file_lines(&repo_path.join(&file.path)))
        .flatten();
    Ok(build_text_diff(
        file,
        raw_patch,
        force_large,
        new_total_lines,
    ))
}

/// Load diff for a single file in a commit (or across a range of commits) in History tab.
pub fn read_commit_file_diff(
    repo_path: &Path,
    commit_shas: &[String],
    file: &FileChange,
    hide_whitespace: bool,
    context_lines: u32,
    force_large: bool,
) -> Result<FileDiffData> {
    if commit_shas.is_empty() {
        return Ok(empty_diff(file));
    }
    if file.is_submodule {
        return read_commit_submodule_diff(
            repo_path,
            commit_shas,
            file,
            hide_whitespace,
            context_lines,
        );
    }
    if is_image_path(&file.path) {
        return Ok(read_commit_image_diff(repo_path, commit_shas, file));
    }

    let max_bytes = (!force_large).then_some(MAX_AUTO_DIFF_BYTES as usize);
    let (raw_patch, truncated) = read_commit_patch(
        repo_path,
        commit_shas,
        file,
        hide_whitespace,
        context_lines,
        max_bytes,
    )?;
    if truncated {
        return Ok(large_text_diff(file, MAX_AUTO_DIFF_BYTES.saturating_add(1)));
    }
    Ok(build_text_diff(file, raw_patch, force_large, None))
}

/// Load diff for a file inside a stash entry (e.g. `stash@{0}`).
pub fn read_stash_file_diff(
    repo_path: &Path,
    stash_ref: &str,
    file: &FileChange,
    hide_whitespace: bool,
) -> Result<FileDiffData> {
    if file.status == FileStatusKind::Untracked {
        return read_stash_untracked_diff(repo_path, stash_ref, file);
    }

    let mut args = vec![
        "diff".to_string(),
        "--no-color".to_string(),
        "--no-ext-diff".to_string(),
        format!("-U{DEFAULT_CONTEXT_LINES}"),
    ];
    if hide_whitespace {
        args.push("-w".to_string());
    }
    args.push(format!("{stash_ref}^1"));
    args.push(stash_ref.to_string());
    args.push("--".to_string());
    if let (FileStatusKind::Renamed | FileStatusKind::Copied, Some(old_path)) =
        (file.status, file.old_path.as_deref())
    {
        args.push(old_path.to_string());
    }
    args.push(file.path.clone());

    let (raw_patch, truncated) = run_git_patch(
        repo_path,
        &args_refs(&args),
        Some(MAX_AUTO_DIFF_BYTES as usize),
    )?;
    if truncated {
        return Ok(large_text_diff(file, MAX_AUTO_DIFF_BYTES.saturating_add(1)));
    }
    if raw_patch.is_empty()
        && let Ok(untracked) = read_stash_untracked_diff(repo_path, stash_ref, file)
        && !matches!(untracked.kind, FileDiffKind::Empty)
    {
        return Ok(untracked);
    }
    Ok(build_text_diff(file, raw_patch, false, None))
}

/// Parse raw unified diff output into structured hunks with word-level intra-line highlights.
pub fn parse_unified_diff(
    raw_patch: &str,
    path: &str,
    old_path: Option<String>,
    status: crate::git::model::FileStatusKind,
) -> FileDiffData {
    parse_unified_diff_with_eof(raw_patch, path, old_path, status, None)
}

/// Parse raw unified diff output, using `new_total_lines` when known to compute `can_expand_down`
/// on the final hunk.
pub fn parse_unified_diff_with_eof(
    raw_patch: &str,
    path: &str,
    old_path: Option<String>,
    status: crate::git::model::FileStatusKind,
    new_total_lines: Option<u32>,
) -> FileDiffData {
    let lines: Vec<&str> = raw_patch.split('\n').collect();
    let mut hunks: Vec<DiffHunk> = Vec::new();
    let mut additions = 0u32;
    let mut deletions = 0u32;
    let mut is_binary = false;
    let mut old_missing_newline = false;
    let mut new_missing_newline = false;
    let mut flat_index = 0usize;
    let mut index = 0usize;

    while index < lines.len() {
        let line = lines[index];
        if line.starts_with("Binary files ") && line.ends_with(" differ") {
            is_binary = true;
            index += 1;
            continue;
        }
        if line.starts_with("GIT binary patch") {
            is_binary = true;
            index += 1;
            continue;
        }

        let Some(header) = parse_hunk_header(line) else {
            index += 1;
            continue;
        };

        let mut hunk = DiffHunk {
            header: line.to_string(),
            section_heading: header.section_heading,
            old_start: header.old_start,
            old_count: header.old_count,
            new_start: header.new_start,
            new_count: header.new_count,
            lines: Vec::new(),
            can_expand_up: false,
            can_expand_down: false,
        };
        let mut old_line = header.old_start;
        let mut new_line = header.new_start;
        let mut consumed_old = 0u32;
        let mut consumed_new = 0u32;
        index += 1;

        while index < lines.len() {
            if consumed_old >= hunk.old_count && consumed_new >= hunk.new_count {
                if lines[index].starts_with('\\') {
                    mark_no_newline(
                        &mut hunk,
                        &mut old_missing_newline,
                        &mut new_missing_newline,
                    );
                    index += 1;
                }
                break;
            }

            let raw = lines[index];
            if raw.is_empty() {
                break;
            }

            match raw.as_bytes()[0] {
                b' ' => {
                    hunk.lines.push(DiffLine {
                        kind: DiffLineKind::Context,
                        old_line: Some(old_line),
                        new_line: Some(new_line),
                        text: raw[1..].to_string(),
                        no_newline: false,
                        word_highlights: Vec::new(),
                        flat_index,
                    });
                    old_line = old_line.saturating_add(1);
                    new_line = new_line.saturating_add(1);
                    consumed_old = consumed_old.saturating_add(1);
                    consumed_new = consumed_new.saturating_add(1);
                }
                b'+' => {
                    hunk.lines.push(DiffLine {
                        kind: DiffLineKind::Added,
                        old_line: None,
                        new_line: Some(new_line),
                        text: raw[1..].to_string(),
                        no_newline: false,
                        word_highlights: Vec::new(),
                        flat_index,
                    });
                    new_line = new_line.saturating_add(1);
                    consumed_new = consumed_new.saturating_add(1);
                    additions = additions.saturating_add(1);
                }
                b'-' => {
                    hunk.lines.push(DiffLine {
                        kind: DiffLineKind::Removed,
                        old_line: Some(old_line),
                        new_line: None,
                        text: raw[1..].to_string(),
                        no_newline: false,
                        word_highlights: Vec::new(),
                        flat_index,
                    });
                    old_line = old_line.saturating_add(1);
                    consumed_old = consumed_old.saturating_add(1);
                    deletions = deletions.saturating_add(1);
                }
                b'\\' => {
                    mark_no_newline(
                        &mut hunk,
                        &mut old_missing_newline,
                        &mut new_missing_newline,
                    );
                    index += 1;
                    continue;
                }
                _ => break,
            }

            flat_index += 1;
            index += 1;
        }

        hunks.push(hunk);
    }

    for hunk_index in 0..hunks.len() {
        let can_expand_up = if hunk_index == 0 {
            hunks[0].old_start > 1 || hunks[0].new_start > 1
        } else {
            let previous = &hunks[hunk_index - 1];
            hunks[hunk_index].old_start > previous.old_start.saturating_add(previous.old_count)
                || hunks[hunk_index].new_start
                    > previous.new_start.saturating_add(previous.new_count)
        };
        let can_expand_down = if hunk_index + 1 < hunks.len() {
            let next = &hunks[hunk_index + 1];
            next.old_start
                > hunks[hunk_index]
                    .old_start
                    .saturating_add(hunks[hunk_index].old_count)
                || next.new_start
                    > hunks[hunk_index]
                        .new_start
                        .saturating_add(hunks[hunk_index].new_count)
        } else {
            match new_total_lines {
                Some(total) => {
                    let hunk = &hunks[hunk_index];
                    let hunk_end = hunk
                        .new_start
                        .saturating_add(hunk.new_count.saturating_sub(1));
                    hunk_end < total
                }
                None => false,
            }
        };
        hunks[hunk_index].can_expand_up = can_expand_up;
        hunks[hunk_index].can_expand_down = can_expand_down;
    }

    apply_word_highlights(&mut hunks);

    let mut max_line_number = 0u32;
    let mut total_lines = 0usize;
    for hunk in &hunks {
        total_lines += hunk.lines.len();
        for line in &hunk.lines {
            if let Some(number) = line.old_line {
                max_line_number = max_line_number.max(number);
            }
            if let Some(number) = line.new_line {
                max_line_number = max_line_number.max(number);
            }
        }
    }

    let has_hunks = !hunks.is_empty();
    let kind = if is_binary {
        FileDiffKind::Binary {
            old_size: None,
            new_size: None,
        }
    } else if !has_hunks {
        FileDiffKind::Empty
    } else {
        FileDiffKind::Text {
            hunks,
            max_line_number,
            is_eof_newline_changed: old_missing_newline != new_missing_newline,
            total_lines,
        }
    };

    FileDiffData {
        path: path.to_string(),
        old_path,
        status,
        additions,
        deletions,
        kind,
        raw_patch: raw_patch.to_string(),
    }
}

/// Build a valid unified patch containing ONLY the selected lines from `diff`.
/// When `invert` is false, produces a forward patch for `git apply --cached`.
/// When `invert` is true, produces a reverse patch for discarding selected lines.
pub fn build_partial_patch(
    diff: &FileDiffData,
    selection: &LineSelection,
    invert: bool,
) -> Option<String> {
    let FileDiffKind::Text { hunks, .. } = &diff.kind else {
        return None;
    };
    if diff
        .raw_patch
        .lines()
        .filter(|line| line.starts_with("diff --git "))
        .take(2)
        .count()
        > 1
    {
        return None;
    }

    let old_name = diff.old_path.as_deref().unwrap_or(&diff.path);
    let new_name = &diff.path;

    // Renamed and copied files are patched under their new path, both when
    // staging against the prepared index entry and when discarding in the working tree.
    let from_name = if matches!(
        diff.status,
        FileStatusKind::Renamed | FileStatusKind::Copied
    ) {
        new_name
    } else {
        old_name
    };

    let a_path = format_patch_path("a", from_name);
    let b_path = format_patch_path("b", new_name);
    let is_restoring_deleted = invert && diff.status == FileStatusKind::Deleted;
    let is_new_file = (!invert
        && matches!(diff.status, FileStatusKind::New | FileStatusKind::Untracked))
        || is_restoring_deleted;
    let is_full_delete = !invert && diff.status == FileStatusKind::Deleted && selection.is_all();

    let mut patch = format!("diff --git {a_path} {b_path}\n");
    if is_new_file {
        let mode = if is_restoring_deleted {
            deleted_file_mode(&diff.raw_patch)
        } else {
            new_file_mode(&diff.raw_patch)
        };
        patch.push_str(&format!("new file mode {mode}\n"));
        patch.push_str("--- /dev/null\n");
        patch.push_str(&format!("+++ {b_path}\n"));
    } else if is_full_delete {
        patch.push_str(&format!(
            "deleted file mode {}\n",
            deleted_file_mode(&diff.raw_patch)
        ));
        patch.push_str(&format!("--- {a_path}\n"));
        patch.push_str("+++ /dev/null\n");
    } else {
        patch.push_str(&format!("--- {a_path}\n"));
        patch.push_str(&format!("+++ {b_path}\n"));
    }

    // Net line change of the hunks emitted so far, used to keep the post-image
    // line numbers of later hunks consistent.
    let mut line_offset = 0i64;
    let mut wrote_hunk = false;

    for hunk in hunks {
        // Collected first so a trailing-newline marker can be placed after the last
        // emitted line of each side, never in the middle of the hunk body.
        let mut body_lines: Vec<PatchLine> = Vec::new();
        let mut old_count = 0u32;
        let mut new_count = 0u32;
        let mut has_change = false;

        for line in &hunk.lines {
            let selected = selection.is_line_selected(line.flat_index);
            let (prefix, on_old, on_new) = match line.kind {
                DiffLineKind::Context => (' ', true, true),
                DiffLineKind::Added => {
                    if invert {
                        if selected {
                            ('-', true, false)
                        } else {
                            (' ', true, true)
                        }
                    } else if selected {
                        ('+', false, true)
                    } else {
                        continue;
                    }
                }
                DiffLineKind::Removed => {
                    if invert {
                        if selected {
                            ('+', false, true)
                        } else {
                            continue;
                        }
                    } else if selected {
                        ('-', true, false)
                    } else {
                        (' ', true, true)
                    }
                }
                DiffLineKind::HunkHeader => continue,
            };

            if prefix == '+' || prefix == '-' {
                has_change = true;
            }
            body_lines.push(PatchLine {
                prefix,
                text: &line.text,
                on_old,
                on_new,
                no_newline: line.no_newline,
            });
            if on_old {
                old_count += 1;
            }
            if on_new {
                new_count += 1;
            }
        }

        if !has_change {
            continue;
        }

        let preimage_start = if invert {
            hunk.new_start
        } else {
            hunk.old_start
        } as i64;
        let mut postimage_start = preimage_start + line_offset;
        if old_count == 0 {
            postimage_start += 1;
        } else if new_count == 0 {
            postimage_start -= 1;
        }
        let postimage_start = if is_full_delete && new_count == 0 {
            0
        } else {
            postimage_start.max(0) as u32
        };

        patch.push_str(&format!(
            "@@ -{preimage_start},{old_count} +{postimage_start},{new_count} @@\n"
        ));
        let last_old = body_lines.iter().rposition(|line| line.on_old);
        let last_new = body_lines.iter().rposition(|line| line.on_new);
        for (index, line) in body_lines.iter().enumerate() {
            if line.no_newline
                && line.prefix == ' '
                && last_old == Some(index)
                && last_new != Some(index)
            {
                // Preserve the old-side missing trailing newline when a demoted context
                // line is followed by added lines on the new side.
                patch.push('-');
                patch.push_str(line.text);
                patch.push_str("\n\\ No newline at end of file\n+");
                patch.push_str(line.text);
                patch.push('\n');
                continue;
            }
            patch.push(line.prefix);
            patch.push_str(line.text);
            patch.push('\n');
            if line.no_newline
                && (!line.on_old || last_old == Some(index))
                && (!line.on_new || last_new == Some(index))
            {
                patch.push_str("\\ No newline at end of file\n");
            }
        }

        line_offset += new_count as i64 - old_count as i64;
        wrote_hunk = true;
    }

    if !wrote_hunk {
        return None;
    }
    Some(patch)
}

/// Expand context by reloading the file diff with larger unified context (or whole file).
pub fn expand_diff_context(
    repo_path: &Path,
    file: &FileChange,
    commit_shas: Option<&[String]>,
    hide_whitespace: bool,
    new_context_lines: u32,
) -> Result<FileDiffData> {
    match commit_shas {
        Some(commit_shas) => read_commit_file_diff(
            repo_path,
            commit_shas,
            file,
            hide_whitespace,
            new_context_lines,
            true,
        ),
        None => read_working_tree_diff(repo_path, file, hide_whitespace, new_context_lines, true),
    }
}

fn read_untracked_diff(
    repo_path: &Path,
    file: &FileChange,
    hide_whitespace: bool,
    context_lines: u32,
    force_large: bool,
) -> Result<FileDiffData> {
    let full_path = repo_path.join(&file.path);
    let metadata = match fs::symlink_metadata(&full_path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(empty_diff(file)),
        Err(err) => return Err(err.into()),
    };
    if metadata.is_file() {
        let handle = match fs::File::open(&full_path) {
            Ok(handle) => handle,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(empty_diff(file)),
            Err(err) => return Err(err.into()),
        };
        let mut sample = Vec::new();
        handle.take(8192).read_to_end(&mut sample)?;
        if is_binary_bytes(&sample) {
            return Ok(FileDiffData {
                path: file.path.clone(),
                old_path: file.old_path.clone(),
                status: file.status,
                additions: 0,
                deletions: 0,
                kind: FileDiffKind::Binary {
                    old_size: None,
                    new_size: Some(metadata.len()),
                },
                raw_patch: String::new(),
            });
        }
        if !force_large && metadata.len() > MAX_AUTO_DIFF_BYTES {
            return Ok(large_text_diff(file, metadata.len()));
        }
    } else if !metadata.file_type().is_symlink() {
        return Ok(empty_diff(file));
    }

    // `git diff --no-index` exits 1 when the files differ, like `diff` does.
    let mut args = vec![
        "diff".to_string(),
        "--no-color".to_string(),
        "--no-ext-diff".to_string(),
        "--no-index".to_string(),
        format!("--unified={context_lines}"),
    ];
    if hide_whitespace {
        args.push("-w".to_string());
    }
    args.push("--".to_string());
    args.push("/dev/null".to_string());
    args.push(file.path.clone());

    let refs = args_refs(&args);
    let (output, truncated) = if force_large {
        (
            run_git_allow_fail(repo_path, &refs, DEFAULT_TIMEOUT)?,
            false,
        )
    } else {
        run_git_allow_fail_bounded(
            repo_path,
            &refs,
            DEFAULT_TIMEOUT,
            MAX_AUTO_DIFF_BYTES as usize,
        )?
    };
    if truncated {
        return Ok(large_text_diff(file, MAX_AUTO_DIFF_BYTES.saturating_add(1)));
    }
    if output.exit_code != 0 && output.exit_code != 1 {
        return Err(GitError::CommandFailed {
            args: arg_list(&refs),
            code: output.exit_code,
            stderr: redact_text(&output.stderr).into_owned(),
        });
    }
    Ok(build_text_diff(file, output.stdout, force_large, None))
}

fn run_git_patch(
    repo_path: &Path,
    args: &[&str],
    max_stdout_bytes: Option<usize>,
) -> Result<(Vec<u8>, bool)> {
    let Some(limit) = max_stdout_bytes else {
        let output = run_git(repo_path, args, DEFAULT_TIMEOUT)?;
        return Ok((output.stdout, false));
    };
    let (output, truncated) = run_git_allow_fail_bounded(repo_path, args, DEFAULT_TIMEOUT, limit)?;
    if truncated {
        return Ok((output.stdout, true));
    }
    if output.exit_code != 0 {
        return Err(GitError::CommandFailed {
            args: arg_list(args),
            code: output.exit_code,
            stderr: redact_text(&output.stderr).into_owned(),
        });
    }
    Ok((output.stdout, false))
}

fn read_working_tree_patch(
    repo_path: &Path,
    paths: &[&str],
    detect_renames: bool,
    hide_whitespace: bool,
    context_lines: u32,
    max_stdout_bytes: Option<usize>,
) -> Result<(Vec<u8>, bool)> {
    let args = working_tree_diff_args(
        paths,
        Some("HEAD"),
        false,
        detect_renames,
        hide_whitespace,
        context_lines,
    );
    match run_git_patch(repo_path, &args_refs(&args), max_stdout_bytes) {
        Ok(result) => Ok(result),
        Err(err) => {
            let head = ["rev-parse", "--verify", "--quiet", "HEAD"];
            if run_git(repo_path, &head, DEFAULT_TIMEOUT).is_ok() {
                return Err(err);
            }

            // Unborn HEAD: fall back to the staged diff, then the unstaged one.
            let cached_args = working_tree_diff_args(
                paths,
                None,
                true,
                detect_renames,
                hide_whitespace,
                context_lines,
            );
            let (cached, truncated) =
                run_git_patch(repo_path, &args_refs(&cached_args), max_stdout_bytes)?;
            if truncated || !cached.is_empty() {
                return Ok((cached, truncated));
            }

            let unstaged_args = working_tree_diff_args(
                paths,
                None,
                false,
                detect_renames,
                hide_whitespace,
                context_lines,
            );
            run_git_patch(repo_path, &args_refs(&unstaged_args), max_stdout_bytes)
        }
    }
}

fn read_commit_patch(
    repo_path: &Path,
    commit_shas: &[String],
    file: &FileChange,
    hide_whitespace: bool,
    context_lines: u32,
    max_stdout_bytes: Option<usize>,
) -> Result<(Vec<u8>, bool)> {
    // History lists commits newest first, so the range starts at the oldest parent.
    let newest = &commit_shas[0];
    let oldest = &commit_shas[commit_shas.len() - 1];
    let paths = commit_diff_paths(file);

    if commit_shas.len() == 1 {
        return read_single_commit_patch(
            repo_path,
            newest,
            &paths,
            hide_whitespace,
            context_lines,
            max_stdout_bytes,
        );
    }

    let range = format!("{oldest}^..{newest}");
    let args = commit_diff_args(&range, &paths, hide_whitespace, context_lines);
    match run_git_patch(repo_path, &args_refs(&args), max_stdout_bytes) {
        Ok(result) => Ok(result),
        Err(err) => {
            // The oldest commit of the range may be the root commit, which has no parent.
            let parent = format!("{oldest}^");
            let parent_args = ["rev-parse", "--verify", "--quiet", parent.as_str()];
            if run_git(repo_path, &parent_args, DEFAULT_TIMEOUT).is_ok() {
                return Err(err);
            }

            let empty_tree = empty_tree_oid(repo_path)?;
            let range = format!("{empty_tree}..{newest}");
            let args = commit_diff_args(&range, &paths, hide_whitespace, context_lines);
            run_git_patch(repo_path, &args_refs(&args), max_stdout_bytes)
        }
    }
}

/// A renamed or copied file lives under both names, so git needs both pathspecs
/// to produce its diff.
fn commit_diff_paths(file: &FileChange) -> Vec<&str> {
    match (file.status, file.old_path.as_deref()) {
        (FileStatusKind::Renamed | FileStatusKind::Copied, Some(old_path)) => {
            vec![old_path, file.path.as_str()]
        }
        _ => vec![file.path.as_str()],
    }
}

fn read_single_commit_patch(
    repo_path: &Path,
    sha: &str,
    paths: &[&str],
    hide_whitespace: bool,
    context_lines: u32,
    max_stdout_bytes: Option<usize>,
) -> Result<(Vec<u8>, bool)> {
    // -m --first-parent makes a merge commit diff against its first parent.
    let mut args = vec![
        "show".to_string(),
        "--no-color".to_string(),
        "--no-ext-diff".to_string(),
        "--format=".to_string(),
        format!("--unified={context_lines}"),
        "-m".to_string(),
        "--first-parent".to_string(),
    ];
    if hide_whitespace {
        args.push("-w".to_string());
    }
    args.push(sha.to_string());
    args.push("--".to_string());
    args.extend(paths.iter().map(|path| (*path).to_string()));

    run_git_patch(repo_path, &args_refs(&args), max_stdout_bytes)
}

fn working_tree_diff_args(
    paths: &[&str],
    rev: Option<&str>,
    cached: bool,
    detect_renames: bool,
    hide_whitespace: bool,
    context_lines: u32,
) -> Vec<String> {
    let mut args = vec![
        "diff".to_string(),
        "--no-color".to_string(),
        "--no-ext-diff".to_string(),
    ];
    if let Some(rev) = rev {
        args.push(rev.to_string());
    }
    if cached {
        args.push("--cached".to_string());
    }
    args.push(format!("--unified={context_lines}"));
    if hide_whitespace {
        args.push("-w".to_string());
    }
    if detect_renames {
        args.push("-M".to_string());
        args.push("-C".to_string());
    }
    args.push("--".to_string());
    args.extend(paths.iter().map(|path| (*path).to_string()));
    args
}

fn commit_diff_args(
    rev: &str,
    paths: &[&str],
    hide_whitespace: bool,
    context_lines: u32,
) -> Vec<String> {
    let mut args = vec![
        "diff".to_string(),
        "--no-color".to_string(),
        "--no-ext-diff".to_string(),
        rev.to_string(),
        format!("--unified={context_lines}"),
    ];
    if hide_whitespace {
        args.push("-w".to_string());
    }
    args.push("--".to_string());
    args.extend(paths.iter().map(|path| (*path).to_string()));
    args
}

fn args_refs(args: &[String]) -> Vec<&str> {
    args.iter().map(String::as_str).collect()
}

fn empty_tree_oid(repo_path: &Path) -> Result<String> {
    let output = run_git_with_stdin_env(
        repo_path,
        &["hash-object", "-t", "tree", "--stdin"],
        Some(b"".as_slice()),
        &[],
        DEFAULT_TIMEOUT,
    )?;
    let oid = output.stdout_str().trim().to_string();
    if oid.is_empty() {
        return Err(GitError::InvalidInput(
            "could not resolve the empty tree".to_string(),
        ));
    }
    Ok(oid)
}

fn build_text_diff(
    file: &FileChange,
    raw_patch: Vec<u8>,
    force_large: bool,
    new_total_lines: Option<u32>,
) -> FileDiffData {
    let byte_len = raw_patch.len() as u64;
    if !force_large && byte_len > MAX_AUTO_DIFF_BYTES {
        return large_text_diff(file, byte_len);
    }

    let raw_patch = String::from_utf8_lossy(&raw_patch).into_owned();
    parse_unified_diff_with_eof(
        &raw_patch,
        &file.path,
        file.old_path.clone(),
        file.status,
        new_total_lines,
    )
}

fn large_text_diff(file: &FileChange, byte_len: u64) -> FileDiffData {
    FileDiffData {
        path: file.path.clone(),
        old_path: file.old_path.clone(),
        status: file.status,
        additions: file.additions,
        deletions: file.deletions,
        kind: FileDiffKind::LargeText { byte_len },
        raw_patch: String::new(),
    }
}

fn empty_diff(file: &FileChange) -> FileDiffData {
    FileDiffData {
        path: file.path.clone(),
        old_path: file.old_path.clone(),
        status: file.status,
        additions: 0,
        deletions: 0,
        kind: FileDiffKind::Empty,
        raw_patch: String::new(),
    }
}

fn is_image_path(path: &str) -> bool {
    image_mime(path).is_some()
}

fn image_mime(path: &str) -> Option<&'static str> {
    let extension = Path::new(path).extension()?.to_str()?.to_ascii_lowercase();
    match extension.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

fn is_binary_bytes(bytes: &[u8]) -> bool {
    bytes[..bytes.len().min(8192)].contains(&0)
}

fn image_blob(bytes: Vec<u8>, mime: &str) -> ImageBlob {
    let byte_len = bytes.len() as u64;
    let (width, height) = image::ImageReader::new(Cursor::new(bytes.as_slice()))
        .with_guessed_format()
        .ok()
        .and_then(|reader| reader.into_dimensions().ok())
        .unwrap_or((0, 0));
    ImageBlob {
        byte_len,
        bytes,
        width,
        height,
        mime: mime.to_string(),
    }
}

fn read_image_file(path: &Path) -> Option<Vec<u8>> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_IMAGE_DIFF_BYTES {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_IMAGE_DIFF_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_IMAGE_DIFF_BYTES {
        return None;
    }
    Some(bytes)
}

fn image_diff(
    file: &FileChange,
    previous: Option<Vec<u8>>,
    current: Option<Vec<u8>>,
) -> FileDiffData {
    let mime = image_mime(&file.path).unwrap_or("application/octet-stream");
    let previous = previous.map(|bytes| image_blob(bytes, mime));
    let current = current.map(|bytes| image_blob(bytes, mime));
    if previous.is_none() && current.is_none() {
        return empty_diff(file);
    }

    FileDiffData {
        path: file.path.clone(),
        old_path: file.old_path.clone(),
        status: file.status,
        additions: 0,
        deletions: 0,
        kind: FileDiffKind::Image { previous, current },
        raw_patch: String::new(),
    }
}

fn read_working_tree_image_diff(repo_path: &Path, file: &FileChange) -> FileDiffData {
    let old_path = file.old_path.as_deref().unwrap_or(&file.path);
    let previous = if matches!(file.status, FileStatusKind::New | FileStatusKind::Untracked) {
        None
    } else {
        git_show_bytes(
            repo_path,
            &format!("HEAD:{old_path}"),
            MAX_IMAGE_DIFF_BYTES as usize,
        )
    };
    let current = if file.status == FileStatusKind::Deleted {
        None
    } else {
        read_image_file(&repo_path.join(&file.path))
    };
    image_diff(file, previous, current)
}

fn read_commit_image_diff(
    repo_path: &Path,
    commit_shas: &[String],
    file: &FileChange,
) -> FileDiffData {
    let old_path = file.old_path.as_deref().unwrap_or(&file.path);
    let newest = &commit_shas[0];
    let oldest = &commit_shas[commit_shas.len() - 1];
    let max_bytes = MAX_IMAGE_DIFF_BYTES as usize;
    let previous = git_show_bytes(repo_path, &format!("{oldest}^:{old_path}"), max_bytes);
    let current = git_show_bytes(repo_path, &format!("{newest}:{}", file.path), max_bytes);
    image_diff(file, previous, current)
}

fn read_working_tree_submodule_diff(repo_path: &Path, file: &FileChange) -> Result<FileDiffData> {
    let (raw_patch, _) = read_working_tree_patch(
        repo_path,
        &[file.path.as_str()],
        false,
        false,
        DEFAULT_CONTEXT_LINES,
        None,
    )?;
    let patch = String::from_utf8_lossy(&raw_patch).into_owned();
    let (mut old_oid, mut new_oid) = parse_subproject_oids(&patch);

    if old_oid.is_none() && !matches!(file.status, FileStatusKind::New | FileStatusKind::Untracked)
    {
        old_oid = tree_entry_oid(repo_path, "HEAD", &file.path);
    }
    if new_oid.is_none() && file.status != FileStatusKind::Deleted {
        new_oid = submodule_head_oid(repo_path, &file.path)
            .or_else(|| tree_entry_oid(repo_path, "HEAD", &file.path));
    }

    Ok(submodule_diff_data(
        repo_path, file, old_oid, new_oid, patch,
    ))
}

fn read_commit_submodule_diff(
    repo_path: &Path,
    commit_shas: &[String],
    file: &FileChange,
    hide_whitespace: bool,
    context_lines: u32,
) -> Result<FileDiffData> {
    let (raw_patch, _) = read_commit_patch(
        repo_path,
        commit_shas,
        file,
        hide_whitespace,
        context_lines,
        None,
    )?;
    let patch = String::from_utf8_lossy(&raw_patch).into_owned();
    let (old_oid, new_oid) = parse_subproject_oids(&patch);
    Ok(submodule_diff_data(
        repo_path, file, old_oid, new_oid, patch,
    ))
}

fn submodule_diff_data(
    repo_path: &Path,
    file: &FileChange,
    old_oid: Option<String>,
    new_oid: Option<String>,
    raw_patch: String,
) -> FileDiffData {
    let full_path = repo_path.join(&file.path);
    let (has_modified_changes, has_untracked_changes) = submodule_dirty_state(&full_path);

    FileDiffData {
        path: file.path.clone(),
        old_path: file.old_path.clone(),
        status: file.status,
        additions: 0,
        deletions: 0,
        kind: FileDiffKind::Submodule(SubmoduleDiff {
            full_path,
            old_oid,
            new_oid,
            has_modified_changes,
            has_untracked_changes,
        }),
        raw_patch,
    }
}

fn parse_subproject_oids(patch: &str) -> (Option<String>, Option<String>) {
    let mut old_oid = None;
    let mut new_oid = None;
    for line in patch.lines() {
        if let Some(oid) = line.strip_prefix("-Subproject commit ") {
            old_oid = Some(clean_subproject_oid(oid));
        } else if let Some(oid) = line.strip_prefix("+Subproject commit ") {
            new_oid = Some(clean_subproject_oid(oid));
        }
    }
    (old_oid, new_oid)
}

fn clean_subproject_oid(value: &str) -> String {
    value.trim().trim_end_matches("-dirty").to_string()
}

fn submodule_head_oid(repo_path: &Path, rel_path: &str) -> Option<String> {
    let full_path = repo_path.join(rel_path);
    if full_path.join(".git").symlink_metadata().is_err() {
        return None;
    }
    let output = run_git_allow_fail(&full_path, &["rev-parse", "HEAD"], DEFAULT_TIMEOUT).ok()?;
    if output.exit_code != 0 {
        return None;
    }
    let oid = output.stdout_str().trim().to_string();
    (!oid.is_empty()).then_some(oid)
}

fn tree_entry_oid(repo_path: &Path, rev: &str, rel_path: &str) -> Option<String> {
    let output = run_git_allow_fail(
        repo_path,
        &["ls-tree", rev, "--", rel_path],
        DEFAULT_TIMEOUT,
    )
    .ok()?;
    if output.exit_code != 0 {
        return None;
    }
    let stdout = output.stdout_str();
    let mut fields = stdout.split_whitespace();
    let _mode = fields.next()?;
    if fields.next()? != "commit" {
        return None;
    }
    fields.next().map(str::to_string)
}

fn submodule_dirty_state(full_path: &Path) -> (bool, bool) {
    if full_path.join(".git").symlink_metadata().is_err() {
        return (false, false);
    }
    let Ok(output) = run_git_allow_fail(full_path, &["status", "--porcelain"], DEFAULT_TIMEOUT)
    else {
        return (false, false);
    };
    if output.exit_code != 0 {
        return (false, false);
    }

    let mut has_modified_changes = false;
    let mut has_untracked_changes = false;
    for line in output.stdout_str().lines() {
        if line.starts_with("??") {
            has_untracked_changes = true;
        } else if !line.is_empty() {
            has_modified_changes = true;
        }
    }
    (has_modified_changes, has_untracked_changes)
}

const MAX_LINE_COUNT_BYTES: u64 = 2 * 1024 * 1024;

fn count_file_lines(path: &Path) -> Option<u32> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_LINE_COUNT_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    count_bytes_lines(&bytes)
}

fn count_bytes_lines(bytes: &[u8]) -> Option<u32> {
    if bytes.len() as u64 > MAX_LINE_COUNT_BYTES {
        return None;
    }
    if bytes.is_empty() {
        return Some(0);
    }
    let newlines = bytes.iter().filter(|&&b| b == b'\n').count();
    let lines = if bytes.ends_with(b"\n") {
        newlines
    } else {
        newlines + 1
    };
    u32::try_from(lines).ok()
}

fn read_stash_untracked_diff(
    repo_path: &Path,
    stash_ref: &str,
    file: &FileChange,
) -> Result<FileDiffData> {
    let spec = format!("{stash_ref}^3:{}", file.path);
    let (output, truncated) = run_git_allow_fail_bounded(
        repo_path,
        &["show", &spec],
        DEFAULT_TIMEOUT,
        MAX_AUTO_DIFF_BYTES as usize,
    )?;
    if truncated {
        return Ok(large_text_diff(file, MAX_AUTO_DIFF_BYTES.saturating_add(1)));
    }
    if output.exit_code != 0 {
        return Ok(empty_diff(file));
    }
    let bytes = output.stdout;
    if is_binary_bytes(&bytes) {
        return Ok(FileDiffData {
            path: file.path.clone(),
            old_path: file.old_path.clone(),
            status: file.status,
            additions: 0,
            deletions: 0,
            kind: FileDiffKind::Binary {
                old_size: None,
                new_size: Some(bytes.len() as u64),
            },
            raw_patch: String::new(),
        });
    }
    let content = String::from_utf8_lossy(&bytes);
    let patch = build_all_added_patch(&file.path, &content);
    let total_lines = count_bytes_lines(&bytes);
    Ok(build_text_diff(
        file,
        patch.into_bytes(),
        false,
        total_lines,
    ))
}

fn build_all_added_patch(path: &str, content: &str) -> String {
    let a_path = format_patch_path("a", path);
    let b_path = format_patch_path("b", path);
    if content.is_empty() {
        return format!(
            "diff --git {a_path} {b_path}\nnew file mode 100644\n--- /dev/null\n+++ {b_path}\n"
        );
    }
    let has_trailing_newline = content.ends_with('\n');
    let body = content.strip_suffix('\n').unwrap_or(content);
    let lines: Vec<&str> = body.split('\n').collect();
    let mut patch = format!(
        "diff --git {a_path} {b_path}\nnew file mode 100644\n--- /dev/null\n+++ {b_path}\n@@ -0,0 +1,{} @@\n",
        lines.len(),
    );
    for line in &lines {
        patch.push('+');
        patch.push_str(line);
        patch.push('\n');
    }
    if !has_trailing_newline {
        patch.push_str("\\ No newline at end of file\n");
    }
    patch
}

/// Format an `a/<path>` or `b/<path>` header path, quoting when it contains
/// whitespace, quotes, backslashes, control characters, or non-ASCII characters.
fn format_patch_path(prefix: &str, path: &str) -> String {
    let needs_quoting = path
        .chars()
        .any(|c| !c.is_ascii() || c.is_ascii_control() || matches!(c, ' ' | '\t' | '"' | '\\'));
    if !needs_quoting {
        return format!("{prefix}/{path}");
    }
    let mut out = String::with_capacity(prefix.len() + path.len() + 4);
    out.push('"');
    out.push_str(prefix);
    out.push('/');
    for ch in path.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x07' => out.push_str("\\a"),
            '\x08' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\x0b' => out.push_str("\\v"),
            '\x0c' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            c if c.is_ascii_control() => out.push_str(&format!("\\{:03o}", c as u8)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn new_file_mode(raw_patch: &str) -> &str {
    patch_file_mode(raw_patch, "new file mode ")
}

fn deleted_file_mode(raw_patch: &str) -> &str {
    patch_file_mode(raw_patch, "deleted file mode ")
}

fn patch_file_mode<'a>(raw_patch: &'a str, prefix: &str) -> &'a str {
    raw_patch
        .lines()
        .find_map(|line| line.strip_prefix(prefix))
        .map(str::trim)
        .filter(|mode| !mode.is_empty())
        .unwrap_or("100644")
}

fn mark_no_newline(hunk: &mut DiffHunk, old_missing: &mut bool, new_missing: &mut bool) {
    let Some(last) = hunk.lines.last_mut() else {
        return;
    };
    last.no_newline = true;
    match last.kind {
        DiffLineKind::Removed => *old_missing = true,
        DiffLineKind::Added => *new_missing = true,
        DiffLineKind::Context => {
            *old_missing = true;
            *new_missing = true;
        }
        DiffLineKind::HunkHeader => {}
    }
}

/// One body line of a generated partial patch.
struct PatchLine<'a> {
    prefix: char,
    text: &'a str,
    on_old: bool,
    on_new: bool,
    no_newline: bool,
}

struct ParsedHunkHeader {
    old_start: u32,
    old_count: u32,
    new_start: u32,
    new_count: u32,
    section_heading: String,
}

fn parse_hunk_header(line: &str) -> Option<ParsedHunkHeader> {
    let rest = line.strip_prefix("@@ ")?;
    let end = rest.find(" @@")?;
    let mut ranges = rest[..end].split(' ');
    let (old_start, old_count) = parse_hunk_range(ranges.next()?, '-')?;
    let (new_start, new_count) = parse_hunk_range(ranges.next()?, '+')?;

    Some(ParsedHunkHeader {
        old_start,
        old_count,
        new_start,
        new_count,
        section_heading: rest[end + 3..].trim().to_string(),
    })
}

fn parse_hunk_range(text: &str, sign: char) -> Option<(u32, u32)> {
    let text = text.strip_prefix(sign)?;
    match text.split_once(',') {
        Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
        None => Some((text.parse().ok()?, 1)),
    }
}

fn apply_word_highlights(hunks: &mut [DiffHunk]) {
    for hunk in hunks {
        let mut index = 0;
        while index < hunk.lines.len() {
            if hunk.lines[index].kind != DiffLineKind::Removed {
                index += 1;
                continue;
            }

            let removed_start = index;
            while index < hunk.lines.len() && hunk.lines[index].kind == DiffLineKind::Removed {
                index += 1;
            }
            let removed_end = index;
            let added_start = index;
            while index < hunk.lines.len() && hunk.lines[index].kind == DiffLineKind::Added {
                index += 1;
            }
            let added_end = index;

            if added_start == added_end {
                continue;
            }

            let (before, after) = hunk.lines.split_at_mut(added_start);
            let removed = &mut before[removed_start..removed_end];
            let added = &mut after[..added_end - added_start];
            for (removed_line, added_line) in removed.iter_mut().zip(added.iter_mut()) {
                let (removed_ranges, added_ranges) =
                    word_highlights(&removed_line.text, &added_line.text);
                removed_line.word_highlights = removed_ranges;
                added_line.word_highlights = added_ranges;
            }
        }
    }
}

fn word_highlights(old_text: &str, new_text: &str) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    if old_text.len().saturating_add(new_text.len()) > 16 * 1024 {
        return (Vec::new(), Vec::new());
    }
    let diff = TextDiff::from_words(old_text, new_text);
    let mut old_ranges = Vec::new();
    let mut new_ranges = Vec::new();
    let mut old_offset = 0usize;
    let mut new_offset = 0usize;

    for change in diff.iter_all_changes() {
        let len = change.value().len();
        match change.tag() {
            ChangeTag::Equal => {
                old_offset += len;
                new_offset += len;
            }
            ChangeTag::Delete => {
                push_highlight(&mut old_ranges, old_offset..old_offset + len);
                old_offset += len;
            }
            ChangeTag::Insert => {
                push_highlight(&mut new_ranges, new_offset..new_offset + len);
                new_offset += len;
            }
        }
    }

    (old_ranges, new_ranges)
}

fn push_highlight(ranges: &mut Vec<Range<usize>>, range: Range<usize>) {
    if range.is_empty() {
        return;
    }
    if let Some(last) = ranges.last_mut()
        && range.start <= last.end
    {
        last.end = last.end.max(range.end);
        return;
    }
    ranges.push(range);
}

fn git_show_bytes(repo_path: &Path, spec: &str, max_bytes: usize) -> Option<Vec<u8>> {
    let (output, truncated) =
        run_git_allow_fail_bounded(repo_path, &["show", spec], DEFAULT_TIMEOUT, max_bytes).ok()?;
    if truncated || output.exit_code != 0 {
        return None;
    }
    Some(output.stdout)
}
