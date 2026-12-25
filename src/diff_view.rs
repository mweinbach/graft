//! Virtualized diff pane: file header + Diff Options popover (Unified/Split, Hide Whitespace,
//! Show Check Marks), GitHub Desktop's gutter (selection bar, old and new line numbers, a crisp
//! hairline) pinned while long lines scroll sideways, Rune syntax colours with word-level
//! highlights, Image Diff (2-Up, Swipe, Onion Skin, Difference), Binary/Submodule/Large-file
//! cards, and the Stash Diff Viewer.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;

use crate::git::{
    ConflictResolution, DiffLayoutMode, DiffLine, DiffLineKind, FileChange, FileDiffData,
    FileDiffKind, FileStatusKind, ImageBlob, ImageDiffMode, LineSelection, StashEntry,
};
use rune::{
    Color, Cursor, Cx, Drag, El, GrowthSpec, Icon, Key, KeyEvent, Phase, Pixels, PointerPress,
    ScrollSpec, Span, SurfaceFit, Transition, Tx, col, el, icon, row, text, text_input,
};
use rune_kit::syntax::SyntaxTheme;

use crate::icons;
use crate::state::{
    AppState, BgCommand, ContextMenuAction, ContextMenuItem, ContextMenuState, Dialog, DragState,
    Foldout, SidebarTab,
};
use crate::theme::{
    self, DIFF_LINE_HEIGHT, FILE_ROW_HEIGHT, FONT_DIFF, FONT_DIFF_NUM, FONT_MD, FONT_SM,
    FONT_SM_MEDIUM, FONT_SM_NUM, FONT_SM_SEMIBOLD, FONT_UI, FONT_UI_MEDIUM, FONT_UI_SEMIBOLD,
    FONT_XS, GitTheme, HOVER_IN, HOVER_OUT, MONO_ADVANCE, RADIUS, RADIUS_SM, SPACING,
    SPRING_POPOVER,
};

const FILE_HEADER_HEIGHT: f32 = 32.0;
/// Gutter columns: the interactive selection bar, then the old and new line numbers.
const SELECTION_W: f32 = 26.0;
const LINE_NUMBER_W: f32 = 42.0;
/// Fixed width for the expand-context button in non-interactive (History) mode.
const HISTORY_EXPAND_W: f32 = 40.0;
/// The +/- column right of the gutter hairline, and the breathing room after the longest line.
const SIGN_W: f32 = 18.0;
const CODE_PAD_R: f32 = 32.0;
const EXPAND_CONTEXT_LINES: u32 = 20;
const WHOLE_FILE_CONTEXT_LINES: u32 = 100_000;
const MAX_DIFF_CONTEXT_ENTRIES: usize = 128;
const DIFF_OPTIONS_W: f32 = 276.0;
const IMAGE_STAGE_HEIGHT: f32 = 360.0;
const MAX_IMAGE_DIMENSION: u32 = 8192;
const MAX_IMAGE_ALLOC_BYTES: u64 = 128 * 1024 * 1024;
const MAX_DIFFERENCE_RESIZE_PIXELS: u64 = 16_777_216;
const IMAGE_CACHE_MAX_BYTES: usize = 64 * 1024 * 1024;
const DIFFERENCE_CACHE_MAX_BYTES: usize = 32 * 1024 * 1024;
/// Flattened diffs kept across repaints, enough for the Changes and History panes.
const FLATTEN_CACHE_CAPACITY: usize = 8;
const DEFAULT_DIFF_VIEWPORT_W: f32 = 960.0;
const SEARCH_BAR_HEIGHT: f32 = 34.0;
const STASH_PICKER_HEIGHT: f32 = 32.0;

/// Render the Changes-tab right pane (either Stash diff, Multi-file selection, or active file diff).
pub fn changes_diff_pane(s: &AppState, t: &GitTheme, cx: &Cx<AppState>) -> El {
    let viewport_w = cx
        .layout_size("diff-body")
        .map(|sz| sz[0])
        .unwrap_or(DEFAULT_DIFF_VIEWPORT_W);
    if s.viewing_stash {
        return stash_diff_pane(s, t, viewport_w);
    }
    if s.selected_change_paths.len() > 1 {
        return multiple_files_pane(s, t);
    }
    let file = s
        .active_change_path
        .as_ref()
        .and_then(|path| s.status.files.iter().find(|f| &f.path == path));
    let diff = s
        .active_diff
        .as_ref()
        .filter(|diff| s.active_change_path.as_deref() == Some(diff.path.as_str()));
    render_file_diff_with_width(s, t, file, diff, true, viewport_w)
}

/// Render a diff viewer for a single file using the default viewport width.
#[allow(dead_code)]
pub fn render_file_diff(
    s: &AppState,
    t: &GitTheme,
    file: Option<&FileChange>,
    diff: Option<&FileDiffData>,
    interactive: bool,
) -> El {
    render_file_diff_with_width(s, t, file, diff, interactive, DEFAULT_DIFF_VIEWPORT_W)
}

/// Render a diff viewer for a single file with an explicit viewport width (interactive
/// partial-staging gutter when `interactive` is true).
pub fn render_file_diff_with_width(
    s: &AppState,
    t: &GitTheme,
    file: Option<&FileChange>,
    diff: Option<&FileDiffData>,
    interactive: bool,
    viewport_w: f32,
) -> El {
    let Some(path) = diff
        .map(|d| d.path.clone())
        .or_else(|| file.map(|f| f.path.clone()))
    else {
        return col().key("diff-none").w_full().h_full().fill(t.diff_bg);
    };
    let old_path = diff
        .and_then(|d| d.old_path.clone())
        .or_else(|| file.and_then(|f| f.old_path.clone()));
    let status = diff
        .map(|d| d.status)
        .or_else(|| file.map(|f| f.status))
        .unwrap_or(FileStatusKind::Modified);
    let additions = diff
        .map(|d| d.additions)
        .or_else(|| file.map(|f| f.additions))
        .unwrap_or(0);
    let deletions = diff
        .map(|d| d.deletions)
        .or_else(|| file.map(|f| f.deletions))
        .unwrap_or(0);
    let source = diff_source(s, interactive);
    let is_text_diff = diff
        .is_some_and(|d| matches!(&d.kind, FileDiffKind::Text { hunks, .. } if !hunks.is_empty()));
    let show_line_stats = diff.is_some_and(|d| {
        matches!(
            d.kind,
            FileDiffKind::Text { .. } | FileDiffKind::LargeText { .. }
        )
    }) || additions > 0
        || deletions > 0;

    let mut pane = col()
        .key(format!("file-diff-{path}"))
        .w_full()
        .h_full()
        .fill(t.diff_bg)
        .child(file_header(
            s,
            t,
            &path,
            old_path.as_deref(),
            status,
            additions,
            deletions,
            is_text_diff,
            show_line_stats,
        ));

    if status == FileStatusKind::Conflicted && source == DiffSource::Changes {
        pane = pane.child(conflict_banner(s, t, &path, file));
    }

    if s.diff_search_open
        && is_text_diff
        && let Some(text_diff) = diff
    {
        let flat = flattened_diff(
            text_diff,
            s.repo_generation,
            source,
            s.diff_revision,
            s.store.prefs.diff_mode,
        );
        let matches = compute_search_matches(
            &flat.rows,
            s.active_tab,
            &text_diff.path,
            s.diff_revision,
            s.diff_search.text.as_str(),
            s.diff_search_match_index,
        );
        pane = pane.child(diff_search_bar(s, t, &matches));
    }

    pane = pane.child(diff_body(s, t, diff, interactive, source, viewport_w));

    if s.diff_options_open {
        pane = pane.child(diff_options_popover(s, t, &path, diff, source));
    }
    pane
}

/// Scroll the diff viewport to the next or previous hunk header in the active text diff.
pub fn jump_hunk(s: &AppState, tx: &mut Tx, forward: bool) {
    let diff = match s.active_tab {
        SidebarTab::Changes => s.active_diff.as_ref(),
        SidebarTab::History => s.commit_file_diff.as_ref(),
    };
    let Some(diff) = diff else {
        return;
    };
    if !matches!(diff.kind, FileDiffKind::Text { .. }) {
        return;
    }
    let (rows, _) = flatten_rows(diff, s.store.prefs.diff_mode);
    let hunk_rows: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter_map(|(idx, row)| matches!(row, FlatDiffRow::HunkHeader { .. }).then_some(idx))
        .collect();
    if hunk_rows.is_empty() {
        return;
    }
    let count = hunk_rows.len();
    let prev = LAST_HUNK_JUMP_KEY.with(|key_cell| {
        let mut last_key = key_cell.borrow_mut();
        if last_key.0 != s.active_tab || last_key.1 != s.diff_revision || last_key.2 != diff.path {
            *last_key = (s.active_tab, s.diff_revision, diff.path.clone());
            LAST_HUNK_JUMP_INDEX.set(usize::MAX);
        } else if LAST_HUNK_JUMP_INDEX.get() >= count {
            LAST_HUNK_JUMP_INDEX.set(usize::MAX);
        }
        LAST_HUNK_JUMP_INDEX.get()
    });
    let target = if prev == usize::MAX {
        if forward { 0 } else { count - 1 }
    } else if forward {
        (prev + 1) % count
    } else {
        (prev + count - 1) % count
    };
    LAST_HUNK_JUMP_INDEX.set(target);
    let row_y = hunk_rows[target] as f32 * DIFF_LINE_HEIGHT;
    tx.scroll_to_y("diff-body", row_y);
}

/// Where a rendered diff came from, so the Diff Options actions reload the right thing.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum DiffSource {
    Changes,
    Stash,
    History,
}

fn diff_source(s: &AppState, interactive: bool) -> DiffSource {
    if !interactive && s.active_tab == SidebarTab::History {
        DiffSource::History
    } else if s.viewing_stash {
        DiffSource::Stash
    } else {
        DiffSource::Changes
    }
}

/// Reload the current diff with the current context/whitespace options.
fn reload_diff(s: &mut AppState, source: DiffSource, force_large: bool) {
    if s.fixture_mode {
        return;
    }
    let Some(repo_path) = s.active_repo_path() else {
        return;
    };
    match source {
        DiffSource::Stash => {
            let Some(stash) = viewed_stash(s) else { return };
            let Some(file) = stash_file(s, stash).cloned() else {
                return;
            };
            let stash_ref = stash.ref_name.clone();
            let hide_whitespace = s.store.prefs.hide_whitespace_changes;
            let seq = s.send_bg_tracked(BgCommand::LoadStashFileDiff {
                repo_path,
                stash_ref,
                file,
                hide_whitespace,
            });
            s.pending_stash_diff_seq.set(seq);
        }
        DiffSource::Changes => {
            let Some(path) = s.active_change_path.clone() else {
                return;
            };
            let Some(file) = s.status.files.iter().find(|f| f.path == path).cloned() else {
                return;
            };
            let hide_whitespace = s.store.prefs.hide_whitespace_changes;
            let context_lines = s.context_lines_for(&path);
            let force_large = force_large || s.force_large_paths.contains(&path);
            let seq = s.send_bg_tracked(BgCommand::LoadWorkingDiff {
                repo_path,
                file,
                hide_whitespace,
                context_lines,
                force_large,
            });
            s.pending_working_diff_seq.set(seq);
        }
        DiffSource::History => {
            let commit_shas = s.selected_commit_shas.clone();
            if commit_shas.is_empty() {
                return;
            }
            let Some(path) = s.active_commit_file.clone() else {
                return;
            };
            let Some(file) = s
                .commit_details
                .as_ref()
                .and_then(|details| details.files.iter().find(|f| f.path == path).cloned())
            else {
                return;
            };
            let hide_whitespace = s.store.prefs.hide_whitespace_history;
            let context_lines = s.context_lines_for(&path);
            let force_large = force_large || s.force_large_paths.contains(&path);
            let seq = s.send_bg_tracked(BgCommand::LoadCommitFileDiff {
                repo_path,
                commit_shas,
                file,
                hide_whitespace,
                context_lines,
                force_large,
            });
            s.pending_commit_diff_seq.set(seq);
        }
    }
}

pub fn viewed_stash(s: &AppState) -> Option<&StashEntry> {
    let last = s.status.stashes.len().checked_sub(1)?;
    s.status.stashes.get(s.active_stash_index.min(last))
}

fn stash_file<'a>(s: &AppState, stash: &'a StashEntry) -> Option<&'a FileChange> {
    let selected = s.active_stash_file.as_deref();
    stash
        .files
        .iter()
        .find(|file| Some(file.path.as_str()) == selected)
        .or_else(|| stash.files.first())
}

/// The muted directory and the bolder file name of a path, as GitHub Desktop's path labels draw it.
fn path_label(t: &GitTheme, path: &str, name_weight: f32) -> El {
    theme::path_text(path, t.text_secondary, t.text, name_weight).shrink()
}

fn disabled_icon_button(t: &GitTheme, key: &str, glyph: &'static Icon, size: f32) -> El {
    row()
        .key(key.to_string())
        .size(size, size)
        .center()
        .radius(RADIUS_SM)
        .opacity(0.5)
        .disabled(true)
        .child(icon(glyph, 16.0).color(t.text_muted))
}

#[allow(clippy::too_many_arguments)]
fn file_header(
    s: &AppState,
    t: &GitTheme,
    path: &str,
    old_path: Option<&str>,
    status: FileStatusKind,
    additions: u32,
    deletions: u32,
    is_text_diff: bool,
    show_line_stats: bool,
) -> El {
    let copy_path = path.to_string();
    let can_open_editor =
        s.selected_repo().is_some_and(|r| !r.missing) && status != FileStatusKind::Deleted;
    let mut title = row()
        .grow(1.0)
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .child(status_badge(t, status));
    if let Some(old) = old_path {
        title = title
            .child(path_label(t, old, 530.0))
            .child(text("→").font(FONT_UI).color(t.text_muted));
    }
    title = title.child(path_label(t, path, 600.0));

    let find_btn = if is_text_diff {
        theme::icon_button(
            t,
            "diff-find-toggle",
            &icons::SEARCH,
            24.0,
            s.diff_search_open,
            |s: &mut AppState| {
                s.diff_search_open = !s.diff_search_open;
                s.diff_search_match_index = 0;
            },
        )
    } else {
        disabled_icon_button(t, "diff-find-toggle", &icons::SEARCH, 24.0)
    }
    .label("Find in diff");

    let open_editor_btn = if can_open_editor {
        let open_path = path.to_string();
        theme::icon_button(
            t,
            "diff-open-editor",
            &icons::CODE,
            24.0,
            false,
            move |s: &mut AppState| {
                if s.selected_repo().is_none_or(|r| r.missing) || status == FileStatusKind::Deleted
                {
                    return;
                }
                if let Some(repo_path) = s.active_repo_path() {
                    s.open_path_in_editor(&repo_path.join(&open_path));
                }
            },
        )
    } else {
        disabled_icon_button(t, "diff-open-editor", &icons::CODE, 24.0)
    }
    .label("Open file in editor");

    let mut header = row()
        .key("diff-file-header")
        .w_full()
        .h(FILE_HEADER_HEIGHT)
        .pl(SPACING)
        .pr(6.0)
        .gap(8.0)
        .center_y()
        .fill(t.diff_bg)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border)
        .child(title);
    if show_line_stats {
        header = header.child(
            row()
                .gap(6.0)
                .center_y()
                .child(
                    text(format!("+{additions}"))
                        .font(FONT_SM_NUM)
                        .color(t.diff_add_text),
                )
                .child(
                    text(format!("-{deletions}"))
                        .font(FONT_SM_NUM)
                        .color(t.diff_del_text),
                ),
        );
    }
    header
        .child(mode_toggle(t, "diff-header-mode", s.store.prefs.diff_mode))
        .child(
            theme::icon_button(
                t,
                "diff-copy-path",
                &icons::COPY,
                24.0,
                false,
                move |s: &mut AppState| {
                    s.copy_text(&copy_path, "Copied file path");
                },
            )
            .label("Copy file path"),
        )
        .child(find_btn)
        .child(open_editor_btn)
        .child(
            theme::icon_button(
                t,
                "diff-options-gear",
                &icons::GEAR,
                24.0,
                s.diff_options_open,
                |s: &mut AppState| s.diff_options_open = !s.diff_options_open,
            )
            .label("Diff display options"),
        )
}

fn conflict_banner(s: &AppState, t: &GitTheme, path: &str, file: Option<&FileChange>) -> El {
    let repo_present = s.selected_repo().is_some_and(|r| !r.missing);
    let can_resolve = repo_present && s.progress.is_none();
    let has_markers = file.is_some_and(|f| f.conflict_markers > 0);
    let resolve_btn = |key: &str, label: &str, mode: ConflictResolution, enabled: bool| {
        let mut btn = row()
            .key(key.to_string())
            .h(22.0)
            .px(8.0)
            .center()
            .radius(RADIUS_SM)
            .fill(t.raised_bg)
            .border(1.0, t.warning_border)
            .shrink_by(0.0);
        if enabled {
            let p = path.to_string();
            btn = btn
                .hover_fill(t.warning.alpha(if t.dark { 0.16 } else { 0.12 }))
                .hover_motion(HOVER_IN, HOVER_OUT)
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut AppState| {
                    if s.selected_repo().is_none_or(|r| r.missing) || s.progress.is_some() {
                        return;
                    }
                    if mode == ConflictResolution::Both
                        && !s
                            .status
                            .files
                            .iter()
                            .any(|f| f.path == p && f.conflict_markers > 0)
                    {
                        return;
                    }
                    s.execute_context_action(ContextMenuAction::ResolveConflictWith {
                        path: p.clone(),
                        mode,
                    });
                });
        } else {
            btn = btn.opacity(0.5).disabled(true);
        }
        btn.child(text(label.to_string()).font(FONT_SM_MEDIUM).color(t.text))
    };
    let mut open_btn = row()
        .key("conflict-open-editor")
        .h(22.0)
        .px(8.0)
        .center()
        .radius(RADIUS_SM)
        .fill(t.raised_bg)
        .border(1.0, t.warning_border)
        .shrink_by(0.0);
    if repo_present {
        let open_path = path.to_string();
        open_btn = open_btn
            .hover_fill(t.hover_overlay)
            .hover_motion(HOVER_IN, HOVER_OUT)
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut AppState| {
                if s.selected_repo().is_some_and(|r| !r.missing)
                    && let Some(repo_path) = s.active_repo_path()
                {
                    s.open_path_in_editor(&repo_path.join(&open_path));
                }
            });
    } else {
        open_btn = open_btn.opacity(0.5).disabled(true);
    }
    let open_btn = open_btn.child(text("Open in Editor").font(FONT_SM_MEDIUM).color(t.text));

    row()
        .key("diff-conflict-banner")
        .w_full()
        .min_h(34.0)
        .px(12.0)
        .py(4.0)
        .gap(6.0)
        .center_y()
        .flex_wrap()
        .fill(t.warning_bg)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.warning_border)
        .child(
            row()
                .grow(1.0)
                .min_w(0.0)
                .gap(6.0)
                .center_y()
                .child(icon(&icons::ALERT, 14.0).color(t.warning).shrink_by(0.0))
                .child(
                    text("This file has merge conflicts")
                        .font(FONT_SM_SEMIBOLD)
                        .color(t.text)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                ),
        )
        .child(resolve_btn(
            "conflict-use-ours",
            "Use Ours",
            ConflictResolution::Ours,
            can_resolve,
        ))
        .child(resolve_btn(
            "conflict-use-theirs",
            "Use Theirs",
            ConflictResolution::Theirs,
            can_resolve,
        ))
        .child(resolve_btn(
            "conflict-use-both",
            "Use Both",
            ConflictResolution::Both,
            can_resolve && has_markers,
        ))
        .child(resolve_btn(
            "conflict-mark-resolved",
            "Mark Resolved",
            ConflictResolution::MarkResolved,
            can_resolve,
        ))
        .child(open_btn)
}

struct DiffSearchMatches {
    total: usize,
    active: usize,
    row_offsets: Rc<Vec<usize>>,
}

fn find_ci_ranges(haystack: &str, needle: &str) -> Vec<Range<usize>> {
    if needle.is_empty() || haystack.is_empty() {
        return Vec::new();
    }
    let mut ranges = Vec::new();
    if haystack.is_ascii() && needle.is_ascii() {
        let h = haystack.as_bytes();
        let n = needle.as_bytes();
        if n.len() > h.len() {
            return ranges;
        }
        let mut i = 0;
        while i + n.len() <= h.len() {
            if h[i..i + n.len()].eq_ignore_ascii_case(n) {
                ranges.push(i..i + n.len());
                i += n.len();
            } else {
                i += 1;
            }
        }
        return ranges;
    }
    let needle_chars: Vec<char> = needle.chars().flat_map(char::to_lowercase).collect();
    if needle_chars.is_empty() {
        return ranges;
    }
    let mut lower_chars: Vec<(usize, usize, char)> = Vec::new();
    for (orig_start, ch) in haystack.char_indices() {
        let orig_end = orig_start + ch.len_utf8();
        for lc in ch.to_lowercase() {
            lower_chars.push((orig_start, orig_end, lc));
        }
    }
    let mut i = 0;
    while i + needle_chars.len() <= lower_chars.len() {
        let start = lower_chars[i].0;
        let at_char_start = i == 0 || lower_chars[i - 1].0 != start;
        if at_char_start
            && lower_chars[i..i + needle_chars.len()]
                .iter()
                .zip(needle_chars.iter())
                .all(|((_, _, a), b)| a == b)
        {
            let end = lower_chars[i + needle_chars.len() - 1].1;
            let range = start..end;
            if start < end
                && haystack.is_char_boundary(start)
                && haystack.is_char_boundary(end)
                && ranges.last() != Some(&range)
            {
                ranges.push(range);
            }
            i += needle_chars.len();
        } else {
            i += 1;
        }
    }
    ranges
}

/// Returns `0` while `raw_index` is still the stale value from before the latest query, file, or
/// tab change, since `text_input::on_edit` only hands back `&mut TextEdit` and cannot reset it
/// directly.
fn effective_search_index(
    tab: SidebarTab,
    path: &str,
    diff_revision: u64,
    query: &str,
    raw_index: usize,
) -> usize {
    LAST_SEARCH_STATE.with_borrow_mut(|(last_key, stale_raw)| {
        if last_key.0 != tab
            || last_key.1 != path
            || last_key.2 != diff_revision
            || last_key.3 != query
        {
            last_key.0 = tab;
            last_key.1.clear();
            last_key.1.push_str(path);
            last_key.2 = diff_revision;
            last_key.3.clear();
            last_key.3.push_str(query);
            *stale_raw = Some(raw_index);
            0
        } else if *stale_raw == Some(raw_index) {
            0
        } else {
            *stale_raw = None;
            raw_index
        }
    })
}

fn collect_search_matches(rows: &[FlatDiffRow], query: &str) -> (Vec<usize>, Vec<usize>) {
    let mut match_rows = Vec::new();
    let mut row_offsets = Vec::with_capacity(rows.len());
    if !query.is_empty() {
        for (idx, row) in rows.iter().enumerate() {
            row_offsets.push(match_rows.len());
            match row {
                FlatDiffRow::HunkHeader { .. } => {}
                FlatDiffRow::UnifiedLine(line) => {
                    let count = find_ci_ranges(&line.text, query).len();
                    for _ in 0..count {
                        match_rows.push(idx);
                    }
                }
                FlatDiffRow::SplitPair(old, new) => {
                    let old_count = old
                        .as_ref()
                        .map_or(0, |line| find_ci_ranges(&line.text, query).len());
                    let new_count = new
                        .as_ref()
                        .map_or(0, |line| find_ci_ranges(&line.text, query).len());
                    for _ in 0..(old_count + new_count) {
                        match_rows.push(idx);
                    }
                }
            }
        }
    } else {
        row_offsets.resize(rows.len(), 0);
    }
    (match_rows, row_offsets)
}

fn compute_search_matches(
    rows: &[FlatDiffRow],
    tab: SidebarTab,
    path: &str,
    diff_revision: u64,
    query: &str,
    raw_active: usize,
) -> DiffSearchMatches {
    let (match_rows, row_offsets) = collect_search_matches(rows, query);
    let total = match_rows.len();
    let effective = effective_search_index(tab, path, diff_revision, query, raw_active);
    let active = if total > 0 { effective % total } else { 0 };
    DiffSearchMatches {
        total,
        active,
        row_offsets: Rc::new(row_offsets),
    }
}

fn active_search_diff(s: &AppState) -> Option<(DiffSource, &FileDiffData)> {
    match s.active_tab {
        SidebarTab::Changes if s.viewing_stash => {
            let expected = viewed_stash(s)
                .filter(|st| st.files_loaded)
                .and_then(|st| stash_file(s, st));
            let diff = s
                .active_diff
                .as_ref()
                .filter(|d| expected.is_some_and(|f| f.path == d.path))?;
            Some((DiffSource::Stash, diff))
        }
        SidebarTab::Changes => {
            let diff = s
                .active_diff
                .as_ref()
                .filter(|d| s.active_change_path.as_deref() == Some(d.path.as_str()))?;
            Some((DiffSource::Changes, diff))
        }
        SidebarTab::History => Some((DiffSource::History, s.commit_file_diff.as_ref()?)),
    }
}

fn active_search_match_rows(s: &AppState) -> Vec<usize> {
    if s.diff_search.text.is_empty() {
        return Vec::new();
    }
    let Some((source, diff)) = active_search_diff(s) else {
        return Vec::new();
    };
    let flat = flattened_diff(
        diff,
        s.repo_generation,
        source,
        s.diff_revision,
        s.store.prefs.diff_mode,
    );
    collect_search_matches(&flat.rows, s.diff_search.text.as_str()).0
}

fn step_search_match(s: &mut AppState, tx: &mut Tx, match_rows: &[usize], forward: bool) {
    let total = match_rows.len();
    if total == 0 {
        return;
    }
    let Some((_, diff)) = active_search_diff(s) else {
        return;
    };
    let tab = s.active_tab;
    let path = diff.path.as_str();
    let diff_revision = s.diff_revision;
    let query = s.diff_search.text.as_str();
    let cur =
        effective_search_index(tab, path, diff_revision, query, s.diff_search_match_index) % total;
    let next = if forward {
        (cur + 1) % total
    } else {
        (cur + total - 1) % total
    };
    LAST_SEARCH_STATE.with_borrow_mut(|(last_key, stale_raw)| {
        last_key.0 = tab;
        last_key.1.clear();
        last_key.1.push_str(path);
        last_key.2 = diff_revision;
        last_key.3.clear();
        last_key.3.push_str(query);
        *stale_raw = None;
    });
    s.diff_search_match_index = next;
    let target_y = (match_rows[next] as f32 * DIFF_LINE_HEIGHT - 120.0).max(0.0);
    tx.scroll_to_y("diff-body", target_y);
}

fn search_nav_button(
    t: &GitTheme,
    key: &str,
    glyph: &'static Icon,
    label: &str,
    enabled: bool,
    on_press: impl Fn(&mut AppState, &mut Tx) + 'static,
) -> El {
    let mut btn = row()
        .key(key.to_string())
        .label(label.to_string())
        .size(24.0, 24.0)
        .center()
        .radius(RADIUS_SM)
        .shrink_by(0.0)
        .child(icon(glyph, 14.0).color(if enabled {
            t.text_secondary
        } else {
            t.text_muted
        }));
    if enabled {
        btn = btn
            .cursor(Cursor::Pointer)
            .hover_fill(t.hover_overlay)
            .hover_motion(HOVER_IN, HOVER_OUT)
            .press_scale(0.96)
            .on_press(on_press);
    } else {
        btn = btn.opacity(0.5);
    }
    btn
}

fn diff_search_bar(s: &AppState, t: &GitTheme, matches: &DiffSearchMatches) -> El {
    let query = s.diff_search.text.as_str();
    let count_label = if query.is_empty() {
        String::new()
    } else if matches.total == 0 {
        "No matches".to_string()
    } else {
        format!("{} of {}", matches.active + 1, matches.total)
    };
    let has_matches = matches.total > 0;

    let input = row()
        .max_w(220.0)
        .grow(1.0)
        .shrink()
        .min_w(80.0)
        .h(24.0)
        .px(8.0)
        .center_y()
        .radius(RADIUS_SM)
        .fill(t.raised_bg)
        .border(1.0, t.border)
        .focus_within_ring(1.0, -1.0, t.focus)
        .clip_rounded(RADIUS_SM)
        .child(
            text_input(&s.diff_search, FONT_UI)
                .key("diff-search-input")
                .label("Find in diff")
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .single_line()
                .no_focus_ring()
                .color(t.text)
                .placeholder("Find in diff…", t.text_muted)
                .caret(t.text, t.accent.alpha(0.35))
                .on_edit(|s: &mut AppState| &mut s.diff_search)
                .on_key_preview(|s: &mut AppState, key: &KeyEvent, tx: &mut Tx| {
                    if key.key == Key::Enter
                        && key.mods.shift
                        && !key.mods.cmd
                        && !key.mods.ctrl
                        && !key.mods.alt
                    {
                        let rows = active_search_match_rows(s);
                        step_search_match(s, tx, &rows, false);
                        return true;
                    }
                    false
                })
                .on_submit(|s: &mut AppState, tx: &mut Tx| {
                    let rows = active_search_match_rows(s);
                    step_search_match(s, tx, &rows, true);
                }),
        );

    row()
        .key("diff-search-bar")
        .w_full()
        .h(SEARCH_BAR_HEIGHT)
        .px(12.0)
        .gap(8.0)
        .center_y()
        .fill(t.box_alt_bg)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border)
        .child(input)
        .child(
            text(count_label)
                .font(FONT_SM_NUM)
                .color(if matches.total == 0 && !query.is_empty() {
                    t.warning
                } else {
                    t.text_secondary
                })
                .shrink_by(0.0),
        )
        .child(search_nav_button(
            t,
            "diff-search-prev",
            &icons::CHEVRON_UP,
            "Previous match",
            has_matches,
            |s: &mut AppState, tx: &mut Tx| {
                let rows = active_search_match_rows(s);
                step_search_match(s, tx, &rows, false);
            },
        ))
        .child(search_nav_button(
            t,
            "diff-search-next",
            &icons::CHEVRON_DOWN,
            "Next match",
            has_matches,
            |s: &mut AppState, tx: &mut Tx| {
                let rows = active_search_match_rows(s);
                step_search_match(s, tx, &rows, true);
            },
        ))
        .child(el().grow(1.0))
        .child(
            theme::icon_button(
                t,
                "diff-search-close",
                &icons::X,
                24.0,
                false,
                |s: &mut AppState| {
                    s.diff_search_open = false;
                    s.diff_search_match_index = 0;
                },
            )
            .label("Close find bar"),
        )
}

fn status_badge(t: &GitTheme, status: FileStatusKind) -> El {
    let color = t.status_color(status);
    row()
        .size(16.0, 16.0)
        .radius(RADIUS_SM)
        .center()
        .fill(color.alpha(0.14))
        .border(1.0, color.alpha(0.28))
        .child(text(status.short_label()).font(FONT_XS).color(color))
}

fn mode_toggle(t: &GitTheme, key: &str, current: DiffLayoutMode) -> El {
    let segment = |suffix: &str, label: &str, target: DiffLayoutMode| {
        theme::segment(t, format!("{key}-{suffix}"), label, current == target).on_press(
            move |s: &mut AppState| {
                if s.store.prefs.diff_mode != target {
                    s.store.prefs.diff_mode = target;
                    s.save_prefs();
                }
            },
        )
    };
    theme::segmented_track(t, key)
        .child(segment("unified", "Unified", DiffLayoutMode::Unified))
        .child(segment("split", "Split", DiffLayoutMode::Split))
}

fn set_diff_context_lines(s: &mut AppState, path: String, lines: u32) {
    if !s.diff_context_by_file.contains_key(&path)
        && s.diff_context_by_file.len() >= MAX_DIFF_CONTEXT_ENTRIES
    {
        s.diff_context_by_file.clear();
    }
    s.diff_context_by_file.insert(path, lines);
}

/// GitHub Desktop's Diff Options popover, hung right under the gear (its right edge on the
/// gear's) and dismissed by a press anywhere outside it, Escape, or its own close button.
fn diff_options_popover(
    s: &AppState,
    t: &GitTheme,
    path: &str,
    diff: Option<&FileDiffData>,
    source: DiffSource,
) -> El {
    let hide_whitespace = match source {
        DiffSource::History => s.store.prefs.hide_whitespace_history,
        _ => s.store.prefs.hide_whitespace_changes,
    };
    let section = |label: &str| -> El {
        text(label.to_string())
            .font(FONT_SM_SEMIBOLD)
            .color(t.text_secondary)
    };
    let mut body = col()
        .w_full()
        .padding(12.0)
        .gap(8.0)
        .child(section("Diff display"))
        .child(row().child(mode_toggle(t, "diff-options-mode", s.store.prefs.diff_mode)))
        .child(section("Whitespace").mt(4.0))
        .child(option_checkbox(
            t,
            "diff-options-whitespace",
            "Hide whitespace changes",
            hide_whitespace,
            move |s: &mut AppState, _tx: &mut Tx| {
                match source {
                    DiffSource::History => {
                        s.store.prefs.hide_whitespace_history =
                            !s.store.prefs.hide_whitespace_history
                    }
                    _ => {
                        s.store.prefs.hide_whitespace_changes =
                            !s.store.prefs.hide_whitespace_changes
                    }
                }
                s.save_prefs();
                reload_diff(s, source, false);
            },
        ));
    if source == DiffSource::Changes && hide_whitespace {
        body = body.child(
            text("Line selection disabled while hiding whitespace")
                .font(FONT_SM)
                .color(t.text_secondary),
        );
    }
    if source == DiffSource::Changes {
        body = body.child(option_checkbox(
            t,
            "diff-options-checkmarks",
            "Show check marks in the gutter",
            s.store.prefs.show_diff_checkmarks,
            |s: &mut AppState, _tx: &mut Tx| {
                s.store.prefs.show_diff_checkmarks = !s.store.prefs.show_diff_checkmarks;
                s.save_prefs();
            },
        ));
    }
    if source != DiffSource::Stash
        && diff.is_some_and(|d| {
            matches!(
                d.kind,
                FileDiffKind::Text { .. } | FileDiffKind::LargeText { .. }
            )
        })
    {
        let expand_path = path.to_string();
        body = body.child(
            theme::secondary_button(
                t,
                "diff-options-expand-file",
                "Expand whole file",
                true,
                move |s: &mut AppState, _tx: &mut Tx| {
                    set_diff_context_lines(s, expand_path.clone(), WHOLE_FILE_CONTEXT_LINES);
                    s.force_large_paths.insert(expand_path.clone());
                    s.diff_options_open = false;
                    reload_diff(s, source, true);
                },
            )
            .w_full()
            .mt(4.0),
        );
        if s.diff_context_by_file.contains_key(path) {
            let reset_path = path.to_string();
            body = body.child(
                theme::secondary_button(
                    t,
                    "diff-options-reset-context",
                    "Reset context",
                    true,
                    move |s: &mut AppState, _tx: &mut Tx| {
                        s.diff_context_by_file.remove(&reset_path);
                        s.diff_options_open = false;
                        reload_diff(s, source, false);
                    },
                )
                .w_full(),
            );
        }
    }
    let history_path = path.to_string();
    body = body.child(
        theme::secondary_button(
            t,
            "diff-options-file-history",
            "View File History…",
            true,
            move |s: &mut AppState, _tx: &mut Tx| {
                s.diff_options_open = false;
                s.execute_context_action(ContextMenuAction::ViewFileHistory(history_path.clone()));
            },
        )
        .w_full(),
    );

    let head = row()
        .w_full()
        .h(36.0)
        .pl(12.0)
        .pr(6.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border)
        .child(
            text("Diff Options")
                .font(FONT_UI_SEMIBOLD)
                .color(t.text)
                .grow(1.0),
        )
        .child(
            theme::icon_button(
                t,
                "diff-options-close",
                &icons::X,
                22.0,
                false,
                |s: &mut AppState| s.diff_options_open = false,
            )
            .label("Close Diff Options"),
        );

    let is_top_modal = s.context_menu.as_ref().is_none_or(|m| m.items.is_empty())
        && s.dialog == Dialog::None
        && s.foldout == Foldout::None;
    let mut card = col()
        .key("diff-options")
        .role("dialog")
        .label("Diff Options")
        .pin(None, Some(FILE_HEADER_HEIGHT + 4.0), Some(6.0), None)
        .w(DIFF_OPTIONS_W)
        .fill(t.raised_bg)
        .radius(RADIUS)
        .clip_rounded(RADIUS)
        .motion(SPRING_POPOVER)
        .transition(crate::theme::crisp_transition(
            Transition::offset(0.0, -4.0).combined(Transition::opacity()),
        ))
        .transition_motion(SPRING_POPOVER, SPRING_POPOVER)
        .child(head)
        .child(body);
    if is_top_modal {
        card = card.modal(true, |s: &mut AppState| s.diff_options_open = false);
    }
    theme::floating(t, card)
}

fn option_checkbox(
    t: &GitTheme,
    key: &str,
    label: &str,
    checked: bool,
    on_toggle: impl Fn(&mut AppState, &mut Tx) + Clone + 'static,
) -> El {
    let row_toggle = on_toggle.clone();
    row()
        .key(format!("{key}-row"))
        .w_full()
        .h(22.0)
        .gap(8.0)
        .center_y()
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut AppState, tx: &mut Tx| row_toggle(s, tx))
        .child(theme::checkbox(t, key, checked, false, on_toggle))
        .child(
            text(label.to_string())
                .font(FONT_UI)
                .color(t.text)
                .truncate(),
        )
}

fn diff_body(
    s: &AppState,
    t: &GitTheme,
    diff: Option<&FileDiffData>,
    interactive: bool,
    source: DiffSource,
    viewport_w: f32,
) -> El {
    let Some(diff) = diff else {
        return col()
            .key("diff-body")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .fill(t.diff_bg);
    };
    match &diff.kind {
        FileDiffKind::Text { hunks, .. } if !hunks.is_empty() => {
            text_diff_body(s, t, diff, interactive, source, viewport_w)
        }
        FileDiffKind::Text { .. } | FileDiffKind::Empty => {
            notice_card(t, &icons::FILE, "Empty file", None)
        }
        FileDiffKind::Image { previous, current } => {
            image_diff_body(s, t, previous.as_ref(), current.as_ref())
        }
        FileDiffKind::Binary { old_size, new_size } => binary_card(t, *old_size, *new_size),
        FileDiffKind::Submodule(submodule) => submodule_card(t, submodule),
        FileDiffKind::LargeText { byte_len } => large_text_card(t, &diff.path, *byte_len, source),
    }
}

fn notice_card(t: &GitTheme, glyph: &'static Icon, title: &str, detail: Option<String>) -> El {
    let mut card = col()
        .key("diff-notice")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .center()
        .gap(6.0)
        .fill(t.diff_bg)
        .child(icon(glyph, 32.0).color(t.text_muted))
        .child(text(title.to_string()).font(FONT_UI_MEDIUM).color(t.text));
    if let Some(detail) = detail {
        card = card.child(text(detail).font(FONT_SM_NUM).color(t.text_secondary));
    }
    card
}

fn binary_card(t: &GitTheme, old_size: Option<u64>, new_size: Option<u64>) -> El {
    let detail = match (old_size, new_size) {
        (Some(old), Some(new)) => Some(format!("{} → {}", format_bytes(old), format_bytes(new))),
        (Some(old), None) => Some(format_bytes(old)),
        (None, Some(new)) => Some(format_bytes(new)),
        (None, None) => None,
    };
    notice_card(t, &icons::FILE, "Binary file", detail)
}

fn submodule_card(t: &GitTheme, submodule: &crate::git::SubmoduleDiff) -> El {
    let detail = match (&submodule.old_oid, &submodule.new_oid) {
        (Some(old), Some(new)) => Some(format!("{} → {}", short_oid(old), short_oid(new))),
        (Some(old), None) => Some(short_oid(old).to_string()),
        (None, Some(new)) => Some(short_oid(new).to_string()),
        (None, None) => None,
    };
    let mut card = notice_card(t, &icons::REPO, "Submodule", detail);
    let mut flags = Vec::new();
    if submodule.has_modified_changes {
        flags.push("modified content");
    }
    if submodule.has_untracked_changes {
        flags.push("untracked content");
    }
    if !flags.is_empty() {
        card = card.child(text(flags.join(", ")).font(FONT_SM).color(t.text_secondary));
    }
    card
}

fn large_text_card(t: &GitTheme, path: &str, byte_len: u64, source: DiffSource) -> El {
    let mut card = notice_card(t, &icons::FILE, "Large file", Some(format_bytes(byte_len)));
    if source != DiffSource::Stash {
        let path = path.to_string();
        card = card.child(theme::secondary_button(
            t,
            "diff-show-large",
            "Show Diff",
            true,
            move |s: &mut AppState, _tx: &mut Tx| {
                s.force_large_paths.insert(path.clone());
                reload_diff(s, source, true);
            },
        ));
    }
    card
}

fn short_oid(oid: &str) -> &str {
    oid.get(..7).unwrap_or(oid)
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    let bytes = bytes as f64;
    if bytes < KB {
        format!("{bytes:.0} B")
    } else if bytes < MB {
        format!("{:.1} KB", bytes / KB)
    } else {
        format!("{:.1} MB", bytes / MB)
    }
}

fn multiple_files_pane(s: &AppState, t: &GitTheme) -> El {
    let files: Vec<&FileChange> = s
        .status
        .files
        .iter()
        .filter(|f| s.selected_change_paths.contains(f.path.as_str()))
        .collect();
    let additions: u32 = files.iter().map(|f| f.additions).sum();
    let deletions: u32 = files.iter().map(|f| f.deletions).sum();
    col()
        .key("multiple-files")
        .w_full()
        .h_full()
        .center()
        .gap(8.0)
        .fill(t.bg)
        .child(icon(&icons::FILE, 32.0).color(t.text_muted))
        .child(text("Multiple Files Selected").font(FONT_MD).color(t.text))
        .child(
            row()
                .gap(10.0)
                .center()
                .child(
                    text(format!("{} files", files.len()))
                        .font(FONT_UI)
                        .color(t.text_secondary),
                )
                .child(
                    text(format!("+{additions}"))
                        .font(FONT_SM_NUM)
                        .color(t.diff_add_text),
                )
                .child(
                    text(format!("-{deletions}"))
                        .font(FONT_SM_NUM)
                        .color(t.diff_del_text),
                ),
        )
}

fn stash_diff_pane(s: &AppState, t: &GitTheme, viewport_w: f32) -> El {
    let Some(stash) = viewed_stash(s) else {
        return col().key("stash-empty").w_full().h_full().fill(t.diff_bg);
    };
    let file = stash_file(s, stash);
    let mut pane = col()
        .key("stash-diff-pane")
        .w_full()
        .h_full()
        .fill(t.diff_bg)
        .child(stash_header(s, t, stash));
    if s.status.stashes.len() > 1 {
        pane = pane.child(stash_picker_strip(s, t));
    }
    let right_pane = if !stash.files_loaded {
        notice_card(t, &icons::ARCHIVE, "Loading stash files…", None)
            .grow(1.0)
            .min_w(0.0)
            .h_full()
    } else {
        let diff = s
            .active_diff
            .as_ref()
            .filter(|d| file.is_some_and(|f| f.path == d.path));
        render_file_diff_with_width(s, t, file, diff, false, viewport_w)
            .grow(1.0)
            .min_w(0.0)
            .h_full()
    };
    pane.child(
        row()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .child(stash_file_list(s, t, stash))
            .child(right_pane),
    )
}

fn stash_picker_strip(s: &AppState, t: &GitTheme) -> El {
    let active_idx = s
        .active_stash_index
        .min(s.status.stashes.len().saturating_sub(1));
    let pills = s.status.stashes.iter().enumerate().map(|(i, entry)| {
        let active = i == active_idx;
        let needs_load = !entry.files_loaded;
        let stash_ref = entry.ref_name.clone();
        row()
            .key(format!("stash-pill-{i}"))
            .h(22.0)
            .px(8.0)
            .center()
            .radius(RADIUS_SM)
            .shrink_by(0.0)
            .fill(if active {
                t.box_selected_bg
            } else {
                t.raised_bg
            })
            .border(1.0, if active { t.accent } else { t.border })
            .hover_fill(if active {
                t.box_selected_bg
            } else {
                t.box_hover_bg
            })
            .hover_motion(HOVER_IN, HOVER_OUT)
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut AppState| {
                s.active_stash_index = i;
                s.active_stash_file = None;
                s.active_diff = None;
                s.diff_revision = s.diff_revision.wrapping_add(1);
                s.diff_search_match_index = 0;
                if s.fixture_mode {
                    if let Some(first) = s.status.stashes.get(i).and_then(|st| st.files.first()) {
                        s.active_stash_file = Some(first.path.clone());
                    }
                    return;
                }
                let Some(repo_path) = s.active_repo_path() else {
                    return;
                };
                if needs_load {
                    s.send_bg(BgCommand::LoadStashFiles {
                        repo_path,
                        stash_ref: stash_ref.clone(),
                    });
                } else if let Some(file) = s
                    .status
                    .stashes
                    .get(i)
                    .and_then(|st| st.files.first())
                    .cloned()
                {
                    s.active_stash_file = Some(file.path.clone());
                    let seq = s.send_bg_tracked(BgCommand::LoadStashFileDiff {
                        repo_path,
                        stash_ref: stash_ref.clone(),
                        file,
                        hide_whitespace: s.store.prefs.hide_whitespace_changes,
                    });
                    s.pending_stash_diff_seq.set(seq);
                }
            })
            .child(
                text(format!("stash@{{{}}}: {}", entry.index, entry.branch_name))
                    .font(if active { FONT_SM_SEMIBOLD } else { FONT_SM })
                    .color(if active { t.text } else { t.text_secondary })
                    .nowrap(),
            )
    });

    row()
        .key("stash-picker-strip")
        .w_full()
        .h(STASH_PICKER_HEIGHT)
        .fill(t.box_alt_bg)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border)
        .scroll_xy()
        .child(row().h_full().px(12.0).gap(6.0).center_y().children(pills))
}

fn stash_actions_enabled(s: &AppState) -> bool {
    !s.stash_in_flight && s.progress.is_none() && s.selected_repo().is_some_and(|r| !r.missing)
}

fn stash_header(s: &AppState, t: &GitTheme, stash: &StashEntry) -> El {
    let index = stash.index;
    let branch = stash.branch_name.clone();
    let enabled = stash_actions_enabled(s);
    row()
        .key("stash-header")
        .w_full()
        .h(50.0)
        .px(SPACING)
        .gap(SPACING)
        .center_y()
        .fill(t.box_alt_bg)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border)
        .child(icon(&icons::ARCHIVE, 16.0).color(t.text_secondary))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .child(
                    text(format!("Stashed changes on {}", stash.branch_name))
                        .font(FONT_UI_SEMIBOLD)
                        .color(t.text)
                        .truncate(),
                )
                .child(
                    text(stash.message.as_str())
                        .font(FONT_SM)
                        .color(t.text_secondary)
                        .truncate(),
                ),
        )
        .child(theme::danger_button(
            t,
            "stash-discard",
            "Discard",
            enabled,
            move |s: &mut AppState, _tx: &mut Tx| {
                if !stash_actions_enabled(s) {
                    return;
                }
                if s.store.prefs.confirm_stash_overwrite {
                    s.dialog = Dialog::ConfirmDiscardStash {
                        index,
                        branch: branch.clone(),
                    };
                } else if let Some(repo_path) = s.active_repo_path()
                    && s.try_send_bg(BgCommand::DropStash { repo_path, index })
                        .is_some()
                {
                    s.stash_in_flight = true;
                }
            },
        ))
        .child(theme::secondary_button(
            t,
            "stash-apply",
            "Apply",
            enabled,
            move |s: &mut AppState, _tx: &mut Tx| {
                if !stash_actions_enabled(s) {
                    return;
                }
                if let Some(repo_path) = s.active_repo_path()
                    && s.try_send_bg(BgCommand::RestoreStash {
                        repo_path,
                        index,
                        drop_after: false,
                    })
                    .is_some()
                {
                    s.stash_in_flight = true;
                }
            },
        ))
        .child(theme::primary_button(
            t,
            "stash-restore",
            "Restore",
            enabled,
            move |s: &mut AppState, _tx: &mut Tx| {
                if !stash_actions_enabled(s) {
                    return;
                }
                if let Some(repo_path) = s.active_repo_path()
                    && s.try_send_bg(BgCommand::RestoreStash {
                        repo_path,
                        index,
                        drop_after: true,
                    })
                    .is_some()
                {
                    s.stash_in_flight = true;
                }
            },
        ))
}

fn stash_file_list(s: &AppState, t: &GitTheme, stash: &StashEntry) -> El {
    let active_path = stash_file(s, stash).map(|f| f.path.as_str());
    col()
        .key("stash-files")
        .w(s.commit_files_width)
        .h_full()
        .fill(t.bg)
        .border_sides([0.0, 1.0, 0.0, 0.0], t.border)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(
            col().w_full().children(
                stash
                    .files
                    .iter()
                    .map(|file| stash_file_row(t, file, active_path == Some(file.path.as_str()))),
            ),
        )
}

fn stash_file_row(t: &GitTheme, file: &FileChange, selected: bool) -> El {
    let path = file.path.clone();
    let mut row_el = row()
        .key(format!("stash-file-{}", file.path))
        .w_full()
        .h(FILE_ROW_HEIGHT)
        .px(SPACING)
        .gap(6.0)
        .center_y()
        .fill(if selected {
            t.box_selected_bg
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(if selected {
            t.box_selected_bg
        } else {
            t.box_hover_bg
        })
        .hover_motion(HOVER_IN, HOVER_OUT)
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut AppState| {
            s.active_stash_file = Some(path.clone());
            if !s.fixture_mode {
                s.active_diff = None;
            }
            s.diff_revision = s.diff_revision.wrapping_add(1);
            s.diff_search_match_index = 0;
            reload_diff(s, DiffSource::Stash, false);
        })
        .child(path_label(t, &file.path, 530.0).grow(1.0));
    if file.additions > 0 {
        row_el = row_el.child(
            text(format!("+{}", file.additions))
                .font(FONT_SM_NUM)
                .color(t.diff_add_text),
        );
    }
    if file.deletions > 0 {
        row_el = row_el.child(
            text(format!("-{}", file.deletions))
                .font(FONT_SM_NUM)
                .color(t.diff_del_text),
        );
    }
    row_el.child(icon(t.status_icon(file.status), 14.0).color(t.status_color(file.status)))
}

#[derive(Clone)]
struct DiffRow {
    flat: usize,
    kind: DiffLineKind,
    old_line: Option<u32>,
    new_line: Option<u32>,
    text: String,
    words: Vec<Range<usize>>,
}

impl From<&DiffLine> for DiffRow {
    fn from(line: &DiffLine) -> Self {
        Self {
            flat: line.flat_index,
            kind: line.kind,
            old_line: line.old_line,
            new_line: line.new_line,
            text: line.text.clone(),
            words: line.word_highlights.clone(),
        }
    }
}

enum FlatDiffRow {
    HunkHeader {
        hunk: usize,
        header: String,
        can_expand: bool,
    },
    UnifiedLine(DiffRow),
    SplitPair(Option<DiffRow>, Option<DiffRow>),
}

impl FlatDiffRow {
    fn key(&self) -> String {
        match self {
            Self::HunkHeader { hunk, .. } => format!("h{hunk}"),
            Self::UnifiedLine(line) => format!("u{}", line.flat),
            Self::SplitPair(old, new) => {
                let anchor = old.as_ref().or(new.as_ref()).map_or(0, |line| line.flat);
                format!("s{anchor}")
            }
        }
    }
}

/// Display columns of one line using 4-column tab stops.
fn line_columns(text: &str) -> usize {
    let mut col = 0;
    for c in text.chars() {
        if c == '\t' {
            col += 4 - (col % 4);
        } else {
            col += 1;
        }
    }
    col
}

fn flatten_rows(diff: &FileDiffData, mode: DiffLayoutMode) -> (Vec<FlatDiffRow>, usize) {
    let FileDiffKind::Text { hunks, .. } = &diff.kind else {
        return (Vec::new(), 0);
    };
    let mut rows = Vec::new();
    let mut max_columns = 0;
    for (index, hunk) in hunks.iter().enumerate() {
        rows.push(FlatDiffRow::HunkHeader {
            hunk: index,
            header: hunk.header.clone(),
            can_expand: hunk.can_expand_up || hunk.can_expand_down,
        });
        for line in &hunk.lines {
            max_columns = max_columns.max(line_columns(&line.text));
        }
        match mode {
            DiffLayoutMode::Unified => {
                for line in &hunk.lines {
                    if line.kind != DiffLineKind::HunkHeader {
                        rows.push(FlatDiffRow::UnifiedLine(DiffRow::from(line)));
                    }
                }
            }
            DiffLayoutMode::Split => push_split_rows(&mut rows, &hunk.lines),
        }
    }
    (rows, max_columns)
}

/// The flattened rows of one diff layout, with the row key of each precomputed: a repaint for
/// a keystroke elsewhere (the commit summary, say) reuses them instead of flattening the diff
/// and naming every row again.
struct FlattenedDiff {
    stamp: DiffStamp,
    rows: Rc<Vec<FlatDiffRow>>,
    keys: Rc<Vec<String>>,
    max_columns: usize,
}

/// Stable value-based cache stamp for a rendered text diff (no raw pointers).
#[derive(Clone, PartialEq, Eq, Hash)]
struct DiffStamp {
    repo_generation: u64,
    source: DiffSource,
    revision: u64,
    path: String,
    old_path: Option<String>,
    status: FileStatusKind,
    hunk_count: usize,
    total_lines: usize,
    content_digest: u64,
    is_split: bool,
}

impl DiffStamp {
    fn of(
        diff: &FileDiffData,
        repo_generation: u64,
        source: DiffSource,
        revision: u64,
        mode: DiffLayoutMode,
    ) -> Self {
        let mut hasher = DefaultHasher::new();
        diff.raw_patch.len().hash(&mut hasher);
        let (hunk_count, total_lines) = match &diff.kind {
            FileDiffKind::Text {
                hunks, total_lines, ..
            } => {
                hunks.len().hash(&mut hasher);
                for hunk in hunks {
                    hunk.header.len().hash(&mut hasher);
                    hunk.header.hash(&mut hasher);
                    hunk.can_expand_up.hash(&mut hasher);
                    hunk.can_expand_down.hash(&mut hasher);
                    hunk.lines.len().hash(&mut hasher);
                    for line in [hunk.lines.first(), hunk.lines.last()]
                        .into_iter()
                        .flatten()
                    {
                        line.kind.hash(&mut hasher);
                        line.flat_index.hash(&mut hasher);
                        line.text.len().hash(&mut hasher);
                        line.text.hash(&mut hasher);
                    }
                }
                (hunks.len(), *total_lines)
            }
            _ => (0, 0),
        };
        Self {
            repo_generation,
            source,
            revision,
            path: diff.path.clone(),
            old_path: diff.old_path.clone(),
            status: diff.status,
            hunk_count,
            total_lines,
            content_digest: hasher.finish(),
            is_split: mode == DiffLayoutMode::Split,
        }
    }
}

type SearchStateKey = (SidebarTab, String, u64, String);
type DragSelectSnapshot = (u64, u64, String, LineSelection);

thread_local! {
    static FLATTENED_DIFFS: RefCell<Vec<Rc<FlattenedDiff>>> = const { RefCell::new(Vec::new()) };
    static LAST_HUNK_JUMP_INDEX: Cell<usize> = const { Cell::new(usize::MAX) };
    static LAST_HUNK_JUMP_KEY: RefCell<(SidebarTab, u64, String)> =
        const { RefCell::new((SidebarTab::Changes, 0, String::new())) };
    static LAST_SEARCH_STATE: RefCell<(SearchStateKey, Option<usize>)> =
        const { RefCell::new(((SidebarTab::Changes, String::new(), 0, String::new()), None)) };
    static DRAG_SELECT_SNAPSHOT: RefCell<Option<DragSelectSnapshot>> =
        const { RefCell::new(None) };
}

fn flattened_diff(
    diff: &FileDiffData,
    repo_generation: u64,
    source: DiffSource,
    revision: u64,
    mode: DiffLayoutMode,
) -> Rc<FlattenedDiff> {
    let stamp = DiffStamp::of(diff, repo_generation, source, revision, mode);
    let cached =
        FLATTENED_DIFFS.with_borrow(|cache| cache.iter().find(|flat| flat.stamp == stamp).cloned());
    if let Some(flat) = cached {
        return flat;
    }
    let (rows, max_columns) = flatten_rows(diff, mode);
    let keys = rows.iter().map(FlatDiffRow::key).collect();
    let flat = Rc::new(FlattenedDiff {
        stamp,
        rows: Rc::new(rows),
        keys: Rc::new(keys),
        max_columns,
    });
    FLATTENED_DIFFS.with_borrow_mut(|cache| {
        if cache.len() >= FLATTEN_CACHE_CAPACITY {
            cache.remove(0);
        }
        cache.push(Rc::clone(&flat));
    });
    flat
}

fn push_split_rows(rows: &mut Vec<FlatDiffRow>, lines: &[DiffLine]) {
    let mut index = 0;
    while index < lines.len() {
        match lines[index].kind {
            DiffLineKind::Context => {
                let line = DiffRow::from(&lines[index]);
                rows.push(FlatDiffRow::SplitPair(Some(line.clone()), Some(line)));
                index += 1;
            }
            DiffLineKind::Removed => {
                let start = index;
                while index < lines.len() && lines[index].kind == DiffLineKind::Removed {
                    index += 1;
                }
                let removed = &lines[start..index];
                let added_start = index;
                while index < lines.len() && lines[index].kind == DiffLineKind::Added {
                    index += 1;
                }
                let added = &lines[added_start..index];
                for offset in 0..removed.len().max(added.len()) {
                    rows.push(FlatDiffRow::SplitPair(
                        removed.get(offset).map(DiffRow::from),
                        added.get(offset).map(DiffRow::from),
                    ));
                }
            }
            DiffLineKind::Added => {
                let start = index;
                while index < lines.len() && lines[index].kind == DiffLineKind::Added {
                    index += 1;
                }
                for line in &lines[start..index] {
                    rows.push(FlatDiffRow::SplitPair(None, Some(DiffRow::from(line))));
                }
            }
            DiffLineKind::HunkHeader => index += 1,
        }
    }
}

#[derive(Clone)]
struct DiffSelection {
    path: Rc<str>,
    all: Rc<Vec<usize>>,
    unified: Rc<Vec<Option<usize>>>,
    old: Rc<Vec<Option<usize>>>,
    new: Rc<Vec<Option<usize>>>,
}

fn build_selection(
    diff: &FileDiffData,
    mode: DiffLayoutMode,
    rows: &[FlatDiffRow],
) -> DiffSelection {
    let (unified, old, new) = match mode {
        DiffLayoutMode::Unified => (
            rows.iter()
                .map(|row| match row {
                    FlatDiffRow::UnifiedLine(line) => Some(line.flat),
                    _ => None,
                })
                .collect(),
            Vec::new(),
            Vec::new(),
        ),
        DiffLayoutMode::Split => (
            Vec::new(),
            rows.iter()
                .map(|row| match row {
                    FlatDiffRow::SplitPair(old, _) => old.as_ref().map(|line| line.flat),
                    _ => None,
                })
                .collect(),
            rows.iter()
                .map(|row| match row {
                    FlatDiffRow::SplitPair(_, new) => new.as_ref().map(|line| line.flat),
                    _ => None,
                })
                .collect(),
        ),
    };
    DiffSelection {
        path: Rc::from(diff.path.as_str()),
        all: Rc::new(diff.diffable_line_indices()),
        unified: Rc::new(unified),
        old: Rc::new(old),
        new: Rc::new(new),
    }
}

/// Column geometry for one diff, fixed per render so rows never reflow while they scroll.
#[derive(Clone, Copy)]
struct DiffMetrics {
    mode: DiffLayoutMode,
    interactive: bool,
    /// Width of the pinned gutter (before its 1px hairline) in unified mode, or of one side's
    /// gutter in split mode.
    gutter_w: f32,
    /// Width of one split half in split mode (0.0 in unified mode).
    half_w: f32,
    /// Full row content width: gutter + sign + longest line in unified mode, or
    /// `half_w * 2.0 + 1.0` in split mode so both sides stay visible side-by-side.
    min_w: f32,
}

impl DiffMetrics {
    fn new(max_columns: usize, mode: DiffLayoutMode, interactive: bool, viewport_w: f32) -> Self {
        let selection_w = if interactive { SELECTION_W } else { 0.0 };
        let numbers = match mode {
            DiffLayoutMode::Unified => 2.0,
            DiffLayoutMode::Split => 1.0,
        };
        let gutter_w = selection_w + numbers * LINE_NUMBER_W;
        match mode {
            DiffLayoutMode::Unified => {
                let columns = max_columns as f32;
                let min_w = gutter_w + 1.0 + SIGN_W + columns * MONO_ADVANCE + CODE_PAD_R;
                Self {
                    mode,
                    interactive,
                    gutter_w,
                    half_w: 0.0,
                    min_w,
                }
            }
            DiffLayoutMode::Split => {
                let half_w = ((viewport_w - 1.0) * 0.5).max(280.0);
                let min_w = half_w * 2.0 + 1.0;
                Self {
                    mode,
                    interactive,
                    gutter_w,
                    half_w,
                    min_w,
                }
            }
        }
    }

    fn content_w(&self) -> f32 {
        self.min_w
    }
}

/// Per-row context shared by every row builder.
#[derive(Clone, Copy)]
struct RowCx<'a> {
    t: &'a GitTheme,
    m: DiffMetrics,
    path: &'a Rc<str>,
    source: DiffSource,
    selection: Option<&'a DiffSelection>,
    language: Option<&'static str>,
    syntax: SyntaxTheme,
    search_query: &'a str,
    active_match: usize,
}

fn text_diff_body(
    s: &AppState,
    t: &GitTheme,
    diff: &FileDiffData,
    interactive: bool,
    source: DiffSource,
    viewport_w: f32,
) -> El {
    let mode = s.store.prefs.diff_mode;
    let hide_whitespace = match source {
        DiffSource::History => s.store.prefs.hide_whitespace_history,
        _ => s.store.prefs.hide_whitespace_changes,
    };
    // Hiding whitespace disables partial staging, as GitHub Desktop does.
    let selectable = interactive && !hide_whitespace;
    let search_query = if s.diff_search_open {
        s.diff_search.text.clone()
    } else {
        String::new()
    };
    let flat = flattened_diff(diff, s.repo_generation, source, s.diff_revision, mode);
    let count = flat.rows.len();
    let selection = selectable.then(|| build_selection(diff, mode, &flat.rows));
    let search_matches = compute_search_matches(
        &flat.rows,
        s.active_tab,
        &diff.path,
        s.diff_revision,
        &search_query,
        s.diff_search_match_index,
    );
    let row_offsets = Rc::clone(&search_matches.row_offsets);
    let active_match = search_matches.active;
    let language = rune_kit::syntax::lang_for_path(&diff.path);
    let syntax = t.syntax();
    let metrics = DiffMetrics::new(flat.max_columns, mode, selectable, viewport_w);
    let theme = *t;
    let split_width = if mode == DiffLayoutMode::Split {
        viewport_w.round().max(0.0) as u32
    } else {
        0
    };
    let can_discard = selectable && can_discard_hunk(s);
    let version = (
        (
            diff.path.as_str(),
            s.diff_revision,
            mode == DiffLayoutMode::Split,
            selectable,
            hide_whitespace,
            search_query.as_str(),
        ),
        (
            active_match,
            source,
            t.dark,
            split_width,
            s.store.prefs.show_diff_checkmarks,
            if selectable { s.status_revision } else { 0 },
            can_discard,
            &flat.stamp,
        ),
    );
    let key_diff = Rc::clone(&flat);
    let build_diff = Rc::clone(&flat);
    let row_path: Rc<str> = Rc::from(diff.path.as_str());
    let query_rc: Rc<str> = Rc::from(search_query.as_str());

    // One viewport scrolls both ways: rows stay a fixed 20px (so drag-selection maps straight
    // to rows). Unified mode scrolls long lines sideways under the pinned gutter; Split mode
    // sizes both halves to 50/50 of the viewport and clips overflow cleanly.
    col()
        .key("diff-body")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .fill(t.diff_bg)
        .scroll_xy()
        .child(
            // The viewport's own content keeps Rune's "at least as wide as the viewport" rule;
            // the rows inside it floor at the longest line so short diffs still span the pane.
            col().key("diff-rows-frame").w_full().child(
                col()
                    .key("diff-rows")
                    .w_full()
                    .min_w(metrics.content_w())
                    .growth(GrowthSpec::default())
                    .virtual_rows_version(version)
                    .virtual_rows(
                        count,
                        DIFF_LINE_HEIGHT,
                        move |_s: &AppState, index: usize| Cow::Owned(key_diff.keys[index].clone()),
                        move |s: &AppState, index: usize| {
                            let cx = RowCx {
                                t: &theme,
                                m: metrics,
                                path: &row_path,
                                source,
                                selection: selection.as_ref(),
                                language,
                                syntax,
                                search_query: &query_rc,
                                active_match,
                            };
                            let match_base = row_offsets.get(index).copied().unwrap_or(0);
                            render_diff_row(s, cx, &build_diff.rows[index], index, match_base)
                        },
                    ),
            ),
        )
}

fn render_diff_row(
    s: &AppState,
    cx: RowCx,
    row: &FlatDiffRow,
    index: usize,
    match_base: usize,
) -> El {
    match row {
        FlatDiffRow::HunkHeader {
            hunk,
            header,
            can_expand,
        } => hunk_row(s, cx, *hunk, header, *can_expand),
        FlatDiffRow::UnifiedLine(line) => unified_row(s, cx, index, line, match_base),
        FlatDiffRow::SplitPair(old, new) => {
            split_row(s, cx, index, old.as_ref(), new.as_ref(), match_base)
        }
    }
}

/// The gutter strip of one row: an opaque fill (so code scrolling sideways passes under it),
/// pinned to the viewport's left edge, closed by a crisp 1px hairline.
fn gutter(t: &GitTheme, width: f32, fill: Color, pinned: bool) -> El {
    let strip = row()
        .w(width + 1.0)
        .h_full()
        .fill(fill)
        .border_sides([0.0, 1.0, 0.0, 0.0], t.diff_border);
    if pinned {
        strip.sticky_left(0.0)
    } else {
        strip
    }
}

fn gutter_bg(t: &GitTheme, kind: Option<DiffLineKind>) -> Color {
    match kind {
        Some(DiffLineKind::Added) => t.diff_add_gutter_bg,
        Some(DiffLineKind::Removed) => t.diff_del_gutter_bg,
        Some(DiffLineKind::HunkHeader) => t.diff_hunk_gutter_bg,
        Some(DiffLineKind::Context) => t.diff_gutter_bg,
        None => t.diff_empty_bg,
    }
}

fn line_bg(t: &GitTheme, kind: DiffLineKind) -> Color {
    match kind {
        DiffLineKind::Added => t.diff_add_bg,
        DiffLineKind::Removed => t.diff_del_bg,
        DiffLineKind::HunkHeader => t.diff_hunk_bg,
        DiffLineKind::Context => t.diff_bg,
    }
}

fn line_is_diffable(kind: DiffLineKind) -> bool {
    matches!(kind, DiffLineKind::Added | DiffLineKind::Removed)
}

fn can_discard_hunk(s: &AppState) -> bool {
    !s.viewing_stash && s.progress.is_none() && s.selected_repo().is_some_and(|r| !r.missing)
}

fn hunk_action_button(
    t: &GitTheme,
    key: String,
    label: &str,
    danger: bool,
    enabled: bool,
    on_press: impl Fn(&mut AppState) + 'static,
) -> El {
    let text_color = if danger { t.danger } else { t.text_secondary };
    let hover_bg = if danger { t.danger_bg } else { t.hover_overlay };
    let mut btn = row()
        .key(key)
        .h(16.0)
        .px(6.0)
        .center()
        .radius(RADIUS_SM)
        .shrink_by(0.0)
        .fill(t.raised_bg.alpha(0.6))
        .border(1.0, if danger { t.danger_border } else { t.border });
    if enabled {
        btn = btn
            .hover_fill(hover_bg)
            .hover_motion(HOVER_IN, HOVER_OUT)
            .cursor(Cursor::Pointer)
            .on_press(on_press);
    } else {
        btn = btn.opacity(0.5).disabled(true);
    }
    btn.child(text(label.to_string()).font(FONT_XS).color(text_color))
}

fn hunk_row(s: &AppState, cx: RowCx, hunk: usize, header: &str, can_expand: bool) -> El {
    let t = cx.t;
    let source = cx.source;
    let mut strip = gutter(
        t,
        cx.m.gutter_w,
        t.diff_hunk_gutter_bg,
        cx.m.mode == DiffLayoutMode::Unified,
    );
    if let Some(selection) = cx.selection {
        let indices = hunk_indices(s, &selection.path, hunk);
        let all = !indices.is_empty()
            && indices
                .iter()
                .all(|flat| selection_has(s, &selection.path, *flat));
        let some = !all
            && indices
                .iter()
                .any(|flat| selection_has(s, &selection.path, *flat));
        let mut cell = hunk_selection_cell(t, all, some).label(format!("Stage hunk {}", hunk + 1));
        if !s.viewing_stash {
            let toggle = selection.clone();
            cell = cell
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut AppState| toggle_hunk(s, &toggle, hunk));
        } else {
            cell = cell.opacity(0.5).disabled(true);
        }
        strip = strip.child(cell);
    }

    if !cx.m.interactive {
        strip = strip.center();
    }
    if source != DiffSource::Stash {
        let expand_w = if cx.m.interactive {
            cx.m.gutter_w - SELECTION_W
        } else {
            HISTORY_EXPAND_W
        };
        let mut expand = row()
            .key(format!("hunk-expand-{hunk}"))
            .label("Expand context lines")
            .w(expand_w)
            .h_full()
            .center()
            .hover_motion(HOVER_IN, HOVER_OUT)
            .child(icon(&icons::UNFOLD, 12.0).color(t.diff_hunk_text));
        if can_expand {
            let expand_path = cx.path.to_string();
            expand = expand
                .cursor(Cursor::Pointer)
                .hover_fill(t.hover_overlay)
                .on_press(move |s: &mut AppState| {
                    let next = s
                        .context_lines_for(&expand_path)
                        .saturating_add(EXPAND_CONTEXT_LINES);
                    set_diff_context_lines(s, expand_path.clone(), next);
                    reload_diff(s, source, false);
                });
        } else {
            expand = expand.opacity(0.4);
        }
        strip = strip.child(expand);
    }

    let mut header_text = row().grow(1.0).min_w(0.0).h_full().center_y().child(
        text(header.to_string())
            .font(FONT_DIFF)
            .color(t.diff_hunk_text)
            .nowrap()
            .truncate(),
    );
    if let Some(selection) = cx.selection
        && !s.viewing_stash
    {
        let toggle = selection.clone();
        header_text = header_text
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut AppState| toggle_hunk(s, &toggle, hunk));
    }

    let label = row()
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .pl(SIGN_W)
        .pr(10.0)
        .gap(6.0)
        .center_y()
        .child(header_text);

    let copy_path = Rc::clone(cx.path);
    let mut actions = row()
        .h_full()
        .pl(8.0)
        .pr(10.0)
        .gap(6.0)
        .center_y()
        .shrink_by(0.0)
        .fill(t.diff_hunk_bg)
        .sticky_right(0.0)
        .child(hunk_action_button(
            t,
            format!("hunk-copy-{hunk}"),
            "Copy",
            false,
            true,
            move |s: &mut AppState| {
                let diff = match source {
                    DiffSource::History => s.commit_file_diff.as_ref(),
                    _ => s.active_diff.as_ref(),
                };
                let Some(diff) = diff else { return };
                if diff.path.as_str() != &*copy_path {
                    return;
                }
                let FileDiffKind::Text { hunks, .. } = &diff.kind else {
                    return;
                };
                let Some(h) = hunks.get(hunk) else { return };
                let body = h
                    .lines
                    .iter()
                    .filter(|l| l.kind != DiffLineKind::HunkHeader)
                    .map(|l| {
                        let prefix = match l.kind {
                            DiffLineKind::Added => "+",
                            DiffLineKind::Removed => "-",
                            DiffLineKind::Context => " ",
                            DiffLineKind::HunkHeader => "",
                        };
                        format!("{prefix}{}", l.text)
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let content = if h.header.is_empty() {
                    body
                } else if body.is_empty() {
                    h.header.clone()
                } else {
                    format!("{}\n{body}", h.header)
                };
                s.copy_text(content, "Copied hunk");
            },
        ));

    if cx.selection.is_some() {
        let discard_path = cx.path.to_string();
        actions = actions.child(hunk_action_button(
            t,
            format!("hunk-discard-{hunk}"),
            "Discard",
            true,
            can_discard_hunk(s),
            move |s: &mut AppState| {
                if !can_discard_hunk(s) {
                    return;
                }
                let indices = hunk_indices(s, &discard_path, hunk);
                if indices.is_empty() {
                    return;
                }
                let line_count = indices.len();
                let all = s
                    .active_diff
                    .as_ref()
                    .filter(|d| d.path == discard_path)
                    .map(|d| d.diffable_line_indices())
                    .unwrap_or_default();
                let selection = LineSelection::normalize(indices.into_iter().collect(), &all);
                let Some(file) = s
                    .status
                    .files
                    .iter()
                    .find(|f| f.path == discard_path)
                    .cloned()
                else {
                    return;
                };
                if s.store.prefs.confirm_discard_changes {
                    s.pending_discard_selection = Some((file, selection));
                    s.dialog = Dialog::DiscardSelectedLines {
                        path: discard_path.clone(),
                        line_count,
                    };
                } else if let Some(repo_path) = s.active_repo_path() {
                    s.send_bg(BgCommand::DiscardSelectedLines {
                        repo_path,
                        file,
                        selection,
                    });
                }
            },
        ));
    }

    let mut row_el = match cx.m.mode {
        DiffLayoutMode::Unified => row().w_full().min_w(cx.m.content_w()),
        DiffLayoutMode::Split => row().w(cx.m.content_w()).shrink_by(0.0),
    }
    .h(DIFF_LINE_HEIGHT)
    .fill(t.diff_hunk_bg)
    .child(strip)
    .child(label)
    .child(actions);
    if cx.selection.is_some() {
        let path = Rc::clone(cx.path);
        row_el = row_el.on_secondary_press(
            move |s: &mut AppState, press: PointerPress, _tx: &mut Tx| {
                open_line_menu(s, press, &path, None, false);
            },
        );
    }
    row_el
}

/// The hunk's tri-state toggle, centred in the selection column.
fn hunk_selection_cell(t: &GitTheme, all: bool, some: bool) -> El {
    let active = all || some;
    let mut mark = el()
        .size(12.0, 12.0)
        .radius(3.0)
        .center()
        .fill(if active { t.accent } else { t.raised_bg })
        .border(1.0, if active { t.accent } else { t.border_contrast });
    if all {
        mark = mark.child(icon(&icons::CHECK, 9.0).color(t.text_on_accent));
    } else if some {
        mark = mark.child(el().w(6.0).h(2.0).radius(1.0).fill(t.text_on_accent));
    }
    row().w(SELECTION_W).h_full().center().child(mark)
}

fn unified_row(s: &AppState, cx: RowCx, index: usize, line: &DiffRow, match_base: usize) -> El {
    let t = cx.t;
    let mut strip = gutter(t, cx.m.gutter_w, gutter_bg(t, Some(line.kind)), true);
    if let Some(selection) = cx.selection {
        strip = strip.child(if line_is_diffable(line.kind) {
            line_selection_cell(
                s,
                t,
                selection,
                Rc::clone(&selection.unified),
                index,
                line.flat,
            )
        } else {
            el().w(SELECTION_W).h_full()
        });
    }
    strip = strip
        .child(number_cell(t, line.old_line, line.kind))
        .child(number_cell(t, line.new_line, line.kind));
    let mut row_el = row()
        .w_full()
        .min_w(cx.m.min_w)
        .h(DIFF_LINE_HEIGHT)
        .fill(line_bg(t, line.kind))
        .child(strip)
        .child(sign_cell(t, line.kind))
        .child(code_cell(
            cx,
            &line.text,
            &line.words,
            line.kind,
            match_base,
            false,
        ));
    if cx.selection.is_some() {
        let path = Rc::clone(cx.path);
        let line_text = line.text.clone();
        let diffable = line_is_diffable(line.kind);
        row_el = row_el.on_secondary_press(
            move |s: &mut AppState, press: PointerPress, _tx: &mut Tx| {
                open_line_menu(s, press, &path, Some(&line_text), diffable);
            },
        );
    }
    row_el
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SplitSide {
    Old,
    New,
}

fn split_row(
    s: &AppState,
    cx: RowCx,
    index: usize,
    old: Option<&DiffRow>,
    new: Option<&DiffRow>,
    match_base: usize,
) -> El {
    let old_matches = if cx.search_query.is_empty() {
        0
    } else {
        old.map_or(0, |line| find_ci_ranges(&line.text, cx.search_query).len())
    };
    row()
        .w(cx.m.content_w())
        .shrink_by(0.0)
        .h(DIFF_LINE_HEIGHT)
        .child(
            split_half(s, cx, index, old, SplitSide::Old, match_base)
                .w(cx.m.half_w)
                .shrink_by(0.0)
                .h_full()
                .clip_rounded(0.0),
        )
        .child(el().w(1.0).h_full().shrink_by(0.0).fill(cx.t.border))
        .child(
            split_half(s, cx, index, new, SplitSide::New, match_base + old_matches)
                .w(cx.m.half_w)
                .shrink_by(0.0)
                .h_full()
                .clip_rounded(0.0),
        )
}

fn split_half(
    s: &AppState,
    cx: RowCx,
    index: usize,
    line: Option<&DiffRow>,
    side: SplitSide,
    match_base: usize,
) -> El {
    let t = cx.t;
    // A changed line shows on its own side only; the other side stays an empty band.
    let kind = line.map(|line| match (side, line.kind) {
        (SplitSide::Old, DiffLineKind::Added) | (SplitSide::New, DiffLineKind::Removed) => {
            DiffLineKind::Context
        }
        (_, kind) => kind,
    });
    let background = kind.map_or(t.diff_empty_bg, |kind| line_bg(t, kind));
    let mut strip = gutter(t, cx.m.gutter_w, gutter_bg(t, kind), false);
    if let Some(selection) = cx.selection {
        strip = strip.child(match line {
            Some(line) if line_is_diffable(line.kind) => {
                let map = match side {
                    SplitSide::Old => Rc::clone(&selection.old),
                    SplitSide::New => Rc::clone(&selection.new),
                };
                line_selection_cell(s, t, selection, map, index, line.flat)
            }
            _ => el().w(SELECTION_W).h_full(),
        });
    }
    let number = line.and_then(|line| match side {
        SplitSide::Old => line.old_line,
        SplitSide::New => line.new_line,
    });
    strip = strip.child(number_cell(
        t,
        number,
        kind.unwrap_or(DiffLineKind::Context),
    ));
    let half = row()
        .fill(background)
        .child(strip)
        .child(sign_cell(t, kind.unwrap_or(DiffLineKind::Context)));
    let mut half = match line {
        Some(line) => half.child(code_cell(
            cx,
            &line.text,
            &line.words,
            line.kind,
            match_base,
            true,
        )),
        None => half.child(row().grow(1.0).min_w(0.0).h_full()),
    };
    if cx.selection.is_some() {
        let path = Rc::clone(cx.path);
        let line_text = line.map(|l| l.text.clone());
        let diffable = line.is_some_and(|l| line_is_diffable(l.kind));
        half =
            half.on_secondary_press(move |s: &mut AppState, press: PointerPress, _tx: &mut Tx| {
                open_line_menu(s, press, &path, line_text.as_deref(), diffable);
            });
    }
    half
}

fn number_cell(t: &GitTheme, number: Option<u32>, kind: DiffLineKind) -> El {
    let label = number.map(|number| number.to_string()).unwrap_or_default();
    let color = match kind {
        DiffLineKind::Added => t.diff_line_num.mix(t.diff_add_text, 0.45),
        DiffLineKind::Removed => t.diff_line_num.mix(t.diff_del_text, 0.45),
        _ => t.diff_line_num,
    };
    row()
        .w(LINE_NUMBER_W)
        .h_full()
        .center_y()
        .justify_end()
        .pr(8.0)
        .child(text(label).font(FONT_DIFF_NUM).color(color))
}

fn sign_cell(t: &GitTheme, kind: DiffLineKind) -> El {
    let (sign, color) = match kind {
        DiffLineKind::Added => ("+", t.diff_add_text),
        DiffLineKind::Removed => ("-", t.diff_del_text),
        _ => ("", t.text_muted),
    };
    row()
        .w(SIGN_W)
        .h_full()
        .center()
        .child(text(sign).font(FONT_DIFF).color(color))
}

fn code_cell(
    cx: RowCx,
    content: &str,
    words: &[Range<usize>],
    kind: DiffLineKind,
    match_base: usize,
    clip_split: bool,
) -> El {
    let t = cx.t;
    let found = rune_kit::syntax::Highlighter::builtin().highlight(cx.language, content);
    let mut spans = cx.syntax.spans(&found, 0);
    if let Some(background) = word_background(t, kind) {
        for range in words {
            if range.start < range.end
                && range.end <= content.len()
                && content.is_char_boundary(range.start)
                && content.is_char_boundary(range.end)
            {
                spans.push(Span::new(range.start, range.end).bg(background, 0.0));
            }
        }
    }
    if !cx.search_query.is_empty() {
        let inactive_bg = t.warning.alpha(if t.dark { 0.28 } else { 0.30 });
        let active_bg = t.warning.alpha(if t.dark { 0.62 } else { 0.68 });
        for (k, range) in find_ci_ranges(content, cx.search_query)
            .into_iter()
            .enumerate()
        {
            let bg = if match_base + k == cx.active_match {
                active_bg
            } else {
                inactive_bg
            };
            spans.push(Span::new(range.start, range.end).bg(bg, 0.0));
        }
    }
    let code_text = text(content.to_string())
        .font(FONT_DIFF)
        .color(t.text)
        .spans(spans)
        .span_radius(3.0)
        .nowrap()
        .selectable(true);
    let mut cell = row().grow(1.0).h_full().center_y();
    if clip_split {
        cell = cell.min_w(0.0).pr(8.0).clip_rounded(0.0);
    } else {
        cell = cell.pr(CODE_PAD_R);
    }
    cell.child(code_text)
}

fn word_background(t: &GitTheme, kind: DiffLineKind) -> Option<Color> {
    match kind {
        DiffLineKind::Added => Some(t.diff_add_word_bg),
        DiffLineKind::Removed => Some(t.diff_del_word_bg),
        _ => None,
    }
}

fn selection_has(s: &AppState, path: &str, flat: usize) -> bool {
    s.status
        .files
        .iter()
        .find(|file| file.path == path)
        .is_some_and(|file| file.selection.is_line_selected(flat))
}

fn hunk_indices(s: &AppState, expected_path: &str, hunk: usize) -> Vec<usize> {
    let Some(diff) = s.active_diff.as_ref() else {
        return Vec::new();
    };
    if diff.path != expected_path {
        return Vec::new();
    }
    let FileDiffKind::Text { hunks, .. } = &diff.kind else {
        return Vec::new();
    };
    let Some(hunk) = hunks.get(hunk) else {
        return Vec::new();
    };
    hunk.lines
        .iter()
        .filter(|line| line_is_diffable(line.kind))
        .map(|line| line.flat_index)
        .collect()
}

fn toggle_hunk(s: &mut AppState, selection: &DiffSelection, hunk: usize) {
    if s.viewing_stash {
        return;
    }
    let indices = hunk_indices(s, &selection.path, hunk);
    if indices.is_empty() {
        return;
    }
    let select = !indices
        .iter()
        .all(|flat| selection_has(s, &selection.path, *flat));
    if let Some(file) = s
        .status
        .files
        .iter_mut()
        .find(|file| file.path.as_str() == &*selection.path)
    {
        file.selection.set_range(&indices, select, &selection.all);
        s.status_revision = s.status_revision.wrapping_add(1);
    }
}

/// Right-clicking a diff row offers line copy, path copy, and discarding selected lines.
fn open_line_menu(
    s: &mut AppState,
    press: PointerPress,
    path: &str,
    line_text: Option<&str>,
    is_diffable: bool,
) {
    let has_selection = s
        .status
        .files
        .iter()
        .find(|f| f.path == path)
        .is_some_and(|f| !f.selection.is_none());
    let mut items = Vec::new();
    if let Some(line_text) = line_text {
        items.push(ContextMenuItem::Action {
            label: "Copy Line".to_string(),
            shortcut: None,
            danger: false,
            enabled: true,
            action: ContextMenuAction::CopyText(line_text.to_string(), "Copied line".to_string()),
        });
    }
    items.push(ContextMenuItem::Action {
        label: "Copy Relative Path".to_string(),
        shortcut: None,
        danger: false,
        enabled: true,
        action: ContextMenuAction::CopyRelativePath(path.to_string()),
    });
    items.push(ContextMenuItem::Separator);
    items.push(ContextMenuItem::Action {
        label: "Discard Selected Lines".to_string(),
        shortcut: None,
        danger: true,
        enabled: is_diffable && has_selection,
        action: ContextMenuAction::DiscardSelectedLines,
    });
    s.context_menu = Some(ContextMenuState {
        x: press.x,
        y: press.y,
        items,
    });
}

/// The 26px selection column of a changed line: a 3px bar on its left edge (accent when the
/// line is in the commit, muted when it is not) and, with check marks on, a centred check in
/// the 23px beside it, clear of the bar and line numbers.
fn line_selection_cell(
    s: &AppState,
    t: &GitTheme,
    selection: &DiffSelection,
    map: Rc<Vec<Option<usize>>>,
    index: usize,
    flat: usize,
) -> El {
    let selected = selection_has(s, &selection.path, flat);
    let show_marks = s.store.prefs.show_diff_checkmarks;
    let path = Rc::clone(&selection.path);
    let all = Rc::clone(&selection.all);
    let mut content = row()
        .w_full()
        .h_full()
        .child(el().w(3.0).h_full().fill(if selected {
            t.diff_selected_bar
        } else {
            t.diff_unselected_bar
        }));
    if show_marks && selected {
        content = content.child(
            row()
                .grow(1.0)
                .h_full()
                .center()
                .child(icon(&icons::CHECK, 10.0).color(t.diff_selected_bar)),
        );
    }
    el().w(SELECTION_W)
        .h_full()
        .cursor(Cursor::Pointer)
        .hover_fill(t.hover_overlay)
        .hover_motion(HOVER_IN, HOVER_OUT)
        .on_drag(move |s: &mut AppState, drag: &mut Drag, tx: &mut Tx| {
            drag_select_line(s, drag, tx, &path, &all, &map, index, flat);
        })
        .child(content)
}

#[allow(clippy::too_many_arguments)]
fn drag_select_line(
    s: &mut AppState,
    drag: &Drag,
    tx: &mut Tx,
    path: &str,
    all: &[usize],
    map: &[Option<usize>],
    index: usize,
    flat: usize,
) {
    let Some(file_index) = s.status.files.iter().position(|file| file.path == path) else {
        if matches!(drag.phase, Phase::Up) {
            DRAG_SELECT_SNAPSHOT.with_borrow_mut(|slot| *slot = None);
            if matches!(s.drag, DragState::DiffGutterSelect { .. }) {
                s.drag = DragState::None;
            }
        }
        return;
    };
    match drag.phase {
        Phase::Down => {
            let snapshot = s.status.files[file_index].selection.clone();
            let selected = snapshot.is_line_selected(flat);
            DRAG_SELECT_SNAPSHOT.with_borrow_mut(|slot| {
                *slot = Some((
                    s.repo_generation,
                    s.diff_revision,
                    path.to_string(),
                    snapshot,
                ));
            });
            s.status.files[file_index]
                .selection
                .set_range(&[flat], !selected, all);
            s.status_revision = s.status_revision.wrapping_add(1);
            s.drag = DragState::DiffGutterSelect {
                anchor_flat: flat,
                select_value: !selected,
            };
        }
        Phase::Move => {
            let DragState::DiffGutterSelect {
                anchor_flat,
                select_value,
            } = s.drag
            else {
                return;
            };
            let stale = DRAG_SELECT_SNAPSHOT.with_borrow_mut(|slot| match slot.as_ref() {
                Some((snap_gen, snap_rev, snap_path, _))
                    if *snap_gen == s.repo_generation
                        && *snap_rev == s.diff_revision
                        && snap_path == path =>
                {
                    false
                }
                _ => {
                    *slot = None;
                    true
                }
            });
            if stale {
                s.drag = DragState::None;
                return;
            }
            if map.is_empty() {
                return;
            }
            let delta = (drag.y / DIFF_LINE_HEIGHT).floor() as isize;
            let mut target_row = index
                .saturating_add_signed(delta)
                .min(map.len().saturating_sub(1));
            let target = loop {
                if let Some(flat) = map.get(target_row).copied().flatten() {
                    break Some(flat);
                }
                if target_row == index {
                    break None;
                }
                if target_row > index {
                    target_row -= 1;
                } else {
                    target_row += 1;
                }
            };
            let Some(target) = target else {
                return;
            };
            let (low, high) = if anchor_flat <= target {
                (anchor_flat, target)
            } else {
                (target, anchor_flat)
            };
            let range: Vec<usize> = all
                .iter()
                .copied()
                .filter(|flat| (low..=high).contains(flat))
                .collect();
            let prev = s.status.files[file_index].selection.clone();
            DRAG_SELECT_SNAPSHOT.with_borrow(|slot| {
                if let Some((snap_gen, snap_rev, snap_path, snapshot)) = slot.as_ref()
                    && *snap_gen == s.repo_generation
                    && *snap_rev == s.diff_revision
                    && snap_path == path
                {
                    s.status.files[file_index].selection = snapshot.clone();
                }
            });
            s.status.files[file_index]
                .selection
                .set_range(&range, select_value, all);
            if s.status.files[file_index].selection != prev {
                s.status_revision = s.status_revision.wrapping_add(1);
                tx.instant();
            }
        }
        Phase::Up => {
            let snapshot = DRAG_SELECT_SNAPSHOT.with_borrow_mut(Option::take);
            let was_gutter_drag = matches!(s.drag, DragState::DiffGutterSelect { .. });
            if drag.cancelled() {
                if was_gutter_drag
                    && let Some((snap_gen, snap_rev, snap_path, snapshot)) = snapshot
                    && snap_gen == s.repo_generation
                    && snap_rev == s.diff_revision
                    && snap_path == path
                {
                    s.status.files[file_index].selection = snapshot;
                    s.status_revision = s.status_revision.wrapping_add(1);
                }
                if was_gutter_drag {
                    s.drag = DragState::None;
                }
                return;
            }
            if was_gutter_drag {
                s.drag = DragState::None;
            }
        }
    }
}

fn image_diff_body(
    s: &AppState,
    t: &GitTheme,
    previous: Option<&ImageBlob>,
    current: Option<&ImageBlob>,
) -> El {
    let mode = s.image_diff_mode;
    let decode_individual =
        mode != ImageDiffMode::Difference || previous.is_none() || current.is_none();
    let previous_pixels = if decode_individual {
        previous.and_then(decoded_pixels)
    } else {
        None
    };
    let current_pixels = if decode_individual {
        current.and_then(decoded_pixels)
    } else {
        None
    };
    let mut body = col()
        .key("image-diff")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .padding(12.0)
        .gap(10.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(image_mode_toggle(t, mode));
    body = body.child(match mode {
        ImageDiffMode::TwoUp => two_up_stage(t, previous_pixels.as_ref(), current_pixels.as_ref()),
        ImageDiffMode::Swipe => {
            swipe_stage(t, s, previous_pixels.as_ref(), current_pixels.as_ref())
        }
        ImageDiffMode::OnionSkin => {
            onion_stage(t, s, previous_pixels.as_ref(), current_pixels.as_ref())
        }
        ImageDiffMode::Difference => difference_stage(
            t,
            previous,
            current,
            previous_pixels.as_ref(),
            current_pixels.as_ref(),
        ),
    });
    match mode {
        ImageDiffMode::Swipe => {
            body = body.child(image_slider(
                t,
                "image-swipe-slider",
                s.image_swipe_fraction,
                |s: &mut AppState, value| s.image_swipe_fraction = value,
            ));
        }
        ImageDiffMode::OnionSkin => {
            body = body.child(image_slider(
                t,
                "image-onion-slider",
                s.image_onion_opacity,
                |s: &mut AppState, value| s.image_onion_opacity = value,
            ));
        }
        _ => {}
    }
    body.child(image_facts_row(t, previous, current))
}

fn image_mode_toggle(t: &GitTheme, current: ImageDiffMode) -> El {
    let segment = |suffix: &str, label: &str, target: ImageDiffMode| {
        theme::segment(t, format!("image-mode-{suffix}"), label, current == target).on_press(
            move |s: &mut AppState| {
                if s.image_diff_mode != target {
                    s.image_diff_mode = target;
                }
            },
        )
    };
    theme::segmented_track(t, "image-mode")
        .child(segment("two-up", "2-Up", ImageDiffMode::TwoUp))
        .child(segment("swipe", "Swipe", ImageDiffMode::Swipe))
        .child(segment(
            "onion-skin",
            "Onion Skin",
            ImageDiffMode::OnionSkin,
        ))
        .child(segment(
            "difference",
            "Difference",
            ImageDiffMode::Difference,
        ))
}

fn two_up_stage(t: &GitTheme, previous: Option<&Pixels>, current: Option<&Pixels>) -> El {
    row()
        .w_full()
        .h(IMAGE_STAGE_HEIGHT)
        .gap(10.0)
        .child(image_frame(t, previous).grow(1.0).min_w(0.0))
        .child(image_frame(t, current).grow(1.0).min_w(0.0))
}

fn image_frame(t: &GitTheme, pixels: Option<&Pixels>) -> El {
    let mut frame = el()
        .h_full()
        .fill(t.diff_empty_bg)
        .border(1.0, t.border)
        .clip_rounded(0.0);
    if let Some(pixels) = pixels {
        frame = frame.child(
            el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .pixels_fit(pixels, SurfaceFit::Fit),
        );
    }
    frame
}

fn swipe_stage(
    t: &GitTheme,
    s: &AppState,
    previous: Option<&Pixels>,
    current: Option<&Pixels>,
) -> El {
    let fraction = s.image_swipe_fraction.clamp(0.0, 1.0);
    let mut stage = el()
        .key("image-swipe-stage")
        .w_full()
        .h(IMAGE_STAGE_HEIGHT)
        .fill(t.diff_empty_bg)
        .border(1.0, t.border)
        .clip_rounded(0.0)
        .cursor(Cursor::ResizeEw)
        .on_drag(|s: &mut AppState, drag: &mut Drag, tx: &mut Tx| {
            if drag.w > 0.0 {
                s.image_swipe_fraction = (drag.x / drag.w).clamp(0.0, 1.0);
                tx.instant();
            }
        });
    // The After image fills the stage; the Before image is stacked over its left part and cut
    // off at the divider, so dragging the slider wipes between the two at the same scale.
    if let Some(pixels) = current {
        stage = stage.child(
            el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .pixels_fit(pixels, SurfaceFit::Fit),
        );
    }
    if fraction > 0.001 {
        let mut revealed = if fraction >= 1.0 {
            el().w_full()
        } else {
            el().w_frac(fraction)
        }
        .h_full()
        .clip_rounded(0.0);
        if let Some(pixels) = previous {
            let img = el()
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .pixels_fit(pixels, SurfaceFit::Fit);
            let inner = if fraction >= 1.0 {
                el().w_full().h_full().child(img)
            } else {
                // The clip is a fraction of the stage; the inverse keeps the image inside it at the
                // stage's full width, so both sides letterbox their image identically.
                el().w_frac(1.0 / fraction).h_full().child(img)
            };
            revealed = revealed.child(inner);
        }
        stage = stage.child(
            revealed.child(
                el().pin(None, Some(0.0), Some(0.0), Some(0.0))
                    .w(2.0)
                    .fill(t.border_contrast),
            ),
        );
    }
    stage
}

fn onion_stage(
    t: &GitTheme,
    s: &AppState,
    previous: Option<&Pixels>,
    current: Option<&Pixels>,
) -> El {
    let opacity = s.image_onion_opacity.clamp(0.0, 1.0);
    let mut stage = el()
        .key("image-onion-stage")
        .w_full()
        .h(IMAGE_STAGE_HEIGHT)
        .fill(t.diff_empty_bg)
        .border(1.0, t.border)
        .clip_rounded(0.0);
    if let Some(pixels) = previous {
        stage = stage.child(
            el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .pixels_fit(pixels, SurfaceFit::Fit),
        );
    }
    if let Some(pixels) = current {
        stage = stage.child(
            el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .pixels_fit(pixels, SurfaceFit::Fit)
                .opacity(opacity),
        );
    }
    stage
}

fn difference_stage(
    t: &GitTheme,
    previous: Option<&ImageBlob>,
    current: Option<&ImageBlob>,
    previous_pixels: Option<&Pixels>,
    current_pixels: Option<&Pixels>,
) -> El {
    let mut stage = el()
        .key("image-difference-stage")
        .w_full()
        .h(IMAGE_STAGE_HEIGHT)
        .fill(t.diff_empty_bg)
        .border(1.0, t.border)
        .clip_rounded(0.0);
    match (previous, current) {
        (Some(previous), Some(current)) => {
            if let Some(pixels) = difference_pixels(previous, current) {
                stage = stage.child(
                    el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                        .pixels_fit(&pixels, SurfaceFit::Fit),
                );
            } else {
                stage = stage.center().child(
                    text("Could not decode images to compute difference.")
                        .font(FONT_SM)
                        .color(t.text_muted),
                );
            }
        }
        (None, Some(_)) => {
            if let Some(pixels) = current_pixels {
                stage = stage.child(
                    el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                        .pixels_fit(pixels, SurfaceFit::Fit),
                );
            }
        }
        (Some(_), None) => {
            if let Some(pixels) = previous_pixels {
                stage = stage.child(
                    el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                        .pixels_fit(pixels, SurfaceFit::Fit),
                );
            }
        }
        (None, None) => {}
    }
    stage
}

fn image_slider(
    t: &GitTheme,
    key: &str,
    value: f32,
    on_change: impl Fn(&mut AppState, f32) + 'static,
) -> El {
    let value = value.clamp(0.0, 1.0);
    el().key(key)
        .w_full()
        .h(20.0)
        .cursor(Cursor::ResizeEw)
        .on_drag(move |s: &mut AppState, drag: &mut Drag, tx: &mut Tx| {
            if drag.w > 0.0 {
                on_change(s, (drag.x / drag.w).clamp(0.0, 1.0));
                tx.instant();
            }
        })
        .child(
            row()
                .w_full()
                .h(20.0)
                .items_center()
                .child(row().grow(value).min_w(0.0).h(2.0).fill(t.accent))
                .child(el().w(2.0).h(12.0).shrink_by(0.0).fill(t.accent))
                .child(
                    row()
                        .grow(1.0 - value)
                        .min_w(0.0)
                        .h(2.0)
                        .fill(t.border_contrast),
                ),
        )
}

fn image_facts_row(t: &GitTheme, previous: Option<&ImageBlob>, current: Option<&ImageBlob>) -> El {
    let mut row_el = row().w_full().gap(8.0).center_y();
    match (previous, current) {
        (Some(previous), Some(current)) => {
            row_el = row_el
                .child(
                    text(image_facts(previous))
                        .font(FONT_SM_NUM)
                        .color(t.text_secondary),
                )
                .child(text("→").font(FONT_SM).color(t.text_muted))
                .child(
                    text(image_facts(current))
                        .font(FONT_SM_NUM)
                        .color(t.text_secondary),
                );
        }
        (Some(blob), None) | (None, Some(blob)) => {
            row_el = row_el.child(
                text(image_facts(blob))
                    .font(FONT_SM_NUM)
                    .color(t.text_secondary),
            );
        }
        (None, None) => {}
    }
    row_el
}

fn image_facts(blob: &ImageBlob) -> String {
    format!(
        "{} × {} · {}",
        blob.width,
        blob.height,
        format_bytes(blob.byte_len)
    )
}

type ImageCacheKey = (u64, usize);
type DifferenceCacheKey = (ImageCacheKey, ImageCacheKey);

struct PixelCacheEntry<K> {
    key: K,
    pixels: Option<Pixels>,
    bytes: usize,
}

struct PixelFifoCache<K> {
    entries: VecDeque<PixelCacheEntry<K>>,
    max_entries: usize,
    total_bytes: usize,
    max_bytes: usize,
}

impl<K: Eq> PixelFifoCache<K> {
    const fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            max_entries,
            total_bytes: 0,
            max_bytes,
        }
    }

    fn get(&self, key: &K) -> Option<Option<Pixels>> {
        self.entries
            .iter()
            .find_map(|entry| (&entry.key == key).then(|| entry.pixels.clone()))
    }

    fn insert(&mut self, key: K, pixels: Option<Pixels>, new_bytes: usize) {
        if self.entries.iter().any(|entry| entry.key == key) {
            return;
        }
        let bytes = if pixels.is_some() { new_bytes } else { 0 };
        if self.max_entries == 0 {
            return;
        }
        while (self.entries.len() >= self.max_entries
            || self.total_bytes.saturating_add(bytes) > self.max_bytes)
            && let Some(evicted) = self.entries.pop_front()
        {
            self.total_bytes = self.total_bytes.saturating_sub(evicted.bytes);
        }
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.entries
            .push_back(PixelCacheEntry { key, pixels, bytes });
    }
}

thread_local! {
    static IMAGE_CACHE: RefCell<PixelFifoCache<ImageCacheKey>> =
        const { RefCell::new(PixelFifoCache::new(8, IMAGE_CACHE_MAX_BYTES)) };
    static DIFFERENCE_CACHE: RefCell<PixelFifoCache<DifferenceCacheKey>> =
        const { RefCell::new(PixelFifoCache::new(4, DIFFERENCE_CACHE_MAX_BYTES)) };
}

fn content_hash(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn image_cache_key(bytes: &[u8]) -> ImageCacheKey {
    (content_hash(bytes), bytes.len())
}

fn decode_rgba_limited(bytes: &[u8]) -> Option<image::RgbaImage> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_IMAGE_DIMENSION);
    limits.max_alloc = Some(MAX_IMAGE_ALLOC_BYTES);
    reader.limits(limits);
    reader.decode().ok().map(image::DynamicImage::into_rgba8)
}

fn decoded_pixels(blob: &ImageBlob) -> Option<Pixels> {
    let key = image_cache_key(&blob.bytes);
    if let Some(cached) = IMAGE_CACHE.with_borrow(|cache| cache.get(&key)) {
        return cached;
    }
    let Some(image) = decode_rgba_limited(&blob.bytes) else {
        IMAGE_CACHE.with_borrow_mut(|cache| cache.insert(key, None, 0));
        return None;
    };
    let (width, height) = image.dimensions();
    let byte_len = image.as_raw().len();
    let pixels = Pixels::new();
    pixels.set(width, height, image.into_raw());
    IMAGE_CACHE.with_borrow_mut(|cache| cache.insert(key, Some(pixels.clone()), byte_len));
    Some(pixels)
}

fn difference_pixels(previous: &ImageBlob, current: &ImageBlob) -> Option<Pixels> {
    let key = (
        image_cache_key(&previous.bytes),
        image_cache_key(&current.bytes),
    );
    if let Some(cached) = DIFFERENCE_CACHE.with_borrow(|cache| cache.get(&key)) {
        return cached;
    }
    let Some(previous) = decode_rgba_limited(&previous.bytes) else {
        DIFFERENCE_CACHE.with_borrow_mut(|cache| cache.insert(key, None, 0));
        return None;
    };
    let Some(current) = decode_rgba_limited(&current.bytes) else {
        DIFFERENCE_CACHE.with_borrow_mut(|cache| cache.insert(key, None, 0));
        return None;
    };
    let previous = if previous.dimensions() == current.dimensions() {
        previous
    } else {
        if u64::from(current.width()) * u64::from(current.height()) > MAX_DIFFERENCE_RESIZE_PIXELS {
            DIFFERENCE_CACHE.with_borrow_mut(|cache| cache.insert(key, None, 0));
            return None;
        }
        image::imageops::resize(
            &previous,
            current.width(),
            current.height(),
            image::imageops::FilterType::Triangle,
        )
    };
    let byte_len = current.as_raw().len();
    let mut rgba = Vec::with_capacity(byte_len);
    for (before, after) in previous.pixels().zip(current.pixels()) {
        let dr = before[0].abs_diff(after[0]);
        let dg = before[1].abs_diff(after[1]);
        let db = before[2].abs_diff(after[2]);
        let da = before[3].abs_diff(after[3]);
        let value = dr.max(dg).max(db).max(da);
        rgba.extend_from_slice(&[value, value, value, 255]);
    }
    let pixels = Pixels::new();
    pixels.set(current.width(), current.height(), rgba);
    DIFFERENCE_CACHE.with_borrow_mut(|cache| cache.insert(key, Some(pixels.clone()), byte_len));
    Some(pixels)
}
